use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use console::style;
use indicatif::{ProgressBar, ProgressStyle};
use upgradenh_core::baseline::pipeline::{
    BaselineRepoIndex, CaptureOptions, capture_baseline_bundle, compute_sync_plan,
    update_baseline_repo_index,
};
use upgradenh_core::launcher::{
    detect_gtnh_version, detect_java_variant, resolve_minecraft_subdir,
};
use upgradenh_core::parsers::options_txt;
use upgradenh_core::release::{
    default_mmc_zip_urls, fetch_gtnh_versions_catalog, snapshot_local_zip,
};
use upgradenh_core::{
    BackupsPolicy, CancelToken, CoreEvent, JavaVariant, MergeDisposition, PlanOptions,
    PrismCaptureStatus, ResolutionChoice, TargetSource, UpgradePlan, build_upgrade_plan,
    check_required_baselines, discover_instances, execute_upgrade_plan,
    finalize_prism_baseline_capture, poll_prism_baseline_status, prepare_prism_baseline_instance,
};

#[derive(Parser)]
#[command(
    name = "upgradenh-cli",
    version,
    about = "Cross-platform GTNH instance upgrade tool with smart 4-way settings migration"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum VariantArg {
    Java8,
    #[value(name = "java17-25")]
    Java17To25,
}

impl From<VariantArg> for JavaVariant {
    fn from(v: VariantArg) -> Self {
        match v {
            VariantArg::Java8 => JavaVariant::Java8,
            VariantArg::Java17To25 => JavaVariant::Java17To25,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Discover local Prism Launcher & MultiMC instances on this machine
    Instances,

    /// Fetch available GTNH versions from downloads.gtnewhorizons.com
    Versions {
        #[arg(long, default_value_t = 15)]
        limit: usize,
    },

    /// Analyze an instance upgrade, display worlds & 4-way setting diffs, and optionally export plan.json
    Plan {
        /// Path or discovered name of the source GTNH instance
        #[arg(long)]
        from: String,
        /// Local target GTNH .zip archive or pre-created instance directory
        #[arg(long)]
        to: Option<PathBuf>,
        /// Remote target GTNH version (e.g., 2.8.0) from downloads.gtnewhorizons.com
        #[arg(long)]
        to_version: Option<String>,
        #[arg(long, value_enum, default_value = "java17-25")]
        variant: VariantArg,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        output_dir: Option<PathBuf>,
        #[arg(long)]
        old_baseline: Option<PathBuf>,
        #[arg(long)]
        old_zip: Option<PathBuf>,
        #[arg(long)]
        new_baseline: Option<PathBuf>,
        /// Exclude specific single-player world save folder(s) from migration
        #[arg(long = "exclude-save")]
        exclude_saves: Vec<String>,
        /// Also migrate historical backups/ directory (skipped by default because old instance is preserved)
        #[arg(long)]
        include_backups: bool,
        /// Write serializable UpgradePlan JSON to file
        #[arg(long)]
        export_plan: Option<PathBuf>,
    },

    /// Interactively (or automatically with --yes) plan and execute a GTNH upgrade into a new instance
    Upgrade {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: Option<PathBuf>,
        #[arg(long)]
        to_version: Option<String>,
        #[arg(long, value_enum, default_value = "java17-25")]
        variant: VariantArg,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        output_dir: Option<PathBuf>,
        #[arg(long)]
        old_baseline: Option<PathBuf>,
        #[arg(long)]
        old_zip: Option<PathBuf>,
        #[arg(long)]
        new_baseline: Option<PathBuf>,
        #[arg(long = "exclude-save")]
        exclude_saves: Vec<String>,
        #[arg(long)]
        include_backups: bool,
        /// Skip interactive prompts and accept default resolutions
        #[arg(short, long)]
        yes: bool,
    },

    /// Execute a previously exported (and optionally hand-edited) UpgradePlan JSON file
    Apply {
        #[arg(long)]
        plan: PathBuf,
    },

    /// Companion `upgradenh-baselines` CI pipeline subcommands (sync-plan, capture, update-index)
    Baseline {
        #[command(subcommand)]
        action: BaselineCommands,
    },
}

#[derive(Subcommand)]
enum BaselineCommands {
    /// Compute missing/outdated `(version, variant)` GitHub Actions matrix JSON against index.json
    SyncPlan {
        #[arg(long)]
        index: PathBuf,
        #[arg(long, default_value_t = 6)]
        max_jobs: usize,
        #[arg(long)]
        target_version: Option<String>,
        #[arg(long)]
        force_resync: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// Headlessly boot a GTNH client zip under Xvfb, watch FML logs, sanitize noise, and pack `.bundle.zst`
    Capture {
        #[arg(long)]
        version: String,
        #[arg(long, value_enum)]
        variant: VariantArg,
        #[arg(long)]
        zip_url: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        meta_out: Option<PathBuf>,
        #[arg(long, default_value_t = 480)]
        timeout_secs: u64,
        /// Optional custom launch command tokens (overrides default `xvfb-run ... prismlauncher --launch`)
        #[arg(long, num_args = 1..)]
        launch_cmd: Option<Vec<String>>,
    },

    /// Atomically update `index.json` from `.bundle.zst` files or `.meta.json` sidecars (`GIT_LFS_SKIP_SMUDGE=1` safe)
    UpdateIndex {
        #[arg(long)]
        baselines_dir: PathBuf,
        #[arg(long)]
        index: PathBuf,
        #[arg(long)]
        cdn_base: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Instances => cmd_instances(),
        Commands::Versions { limit } => cmd_versions(limit),
        Commands::Plan {
            from,
            to,
            to_version,
            variant,
            name,
            output_dir,
            old_baseline,
            old_zip,
            new_baseline,
            exclude_saves,
            include_backups,
            export_plan,
        } => {
            let plan = run_planner(
                &from,
                to,
                to_version,
                variant.into(),
                name,
                output_dir,
                old_baseline,
                old_zip,
                new_baseline,
                exclude_saves,
                include_backups,
            )?;
            print_plan_summary(&plan);
            if let Some(out_path) = export_plan {
                fs::write(&out_path, serde_json::to_string_pretty(&plan)?)?;
                println!(
                    "\n{} Exported UpgradePlan to {}",
                    style("✓").green().bold(),
                    style(out_path.display()).cyan()
                );
            }
            Ok(())
        }
        Commands::Upgrade {
            from,
            to,
            to_version,
            variant,
            name,
            output_dir,
            old_baseline,
            old_zip,
            new_baseline,
            exclude_saves,
            include_backups,
            yes,
        } => {
            let mut plan = run_planner(
                &from,
                to,
                to_version,
                variant.into(),
                name,
                output_dir,
                old_baseline,
                old_zip,
                new_baseline,
                exclude_saves,
                include_backups,
            )?;
            print_plan_summary(&plan);
            if !yes {
                interactive_refine_plan(&mut plan)?;
            }
            run_executor(&plan)
        }
        Commands::Apply { plan: plan_path } => {
            let raw = fs::read_to_string(&plan_path)
                .with_context(|| format!("Failed to read plan file {}", plan_path.display()))?;
            let plan: UpgradePlan = serde_json::from_str(&raw)?;
            print_plan_summary(&plan);
            run_executor(&plan)
        }
        Commands::Baseline { action } => cmd_baseline(action),
    }
}

fn cmd_instances() -> Result<()> {
    let instances = discover_instances();
    if instances.is_empty() {
        println!("No Prism Launcher or MultiMC instances discovered in standard OS directories.");
        return Ok(());
    }
    println!(
        "{} ({} found):",
        style("Discovered Instances").bold(),
        instances.len()
    );
    for inst in instances {
        let ver = inst.gtnh_version.as_deref().unwrap_or("unknown");
        let snap = if inst.has_local_baseline {
            style("[local baseline]").green().to_string()
        } else {
            String::new()
        };
        println!(
            "  • {}  (GTNH {}, {})  {} {}",
            style(&inst.name).cyan().bold(),
            style(ver).yellow(),
            inst.java_variant.display_name(),
            style(inst.root_dir.display()).dim(),
            snap
        );
    }
    Ok(())
}

fn cmd_versions(limit: usize) -> Result<()> {
    let releases = fetch_gtnh_versions_catalog()?;
    println!("{}", style("Available Upstream GTNH Releases:").bold());
    for entry in releases.into_iter().take(limit) {
        println!(
            "  • {:<16} {:<16} {}",
            style(&entry.version).cyan().bold(),
            entry.channel,
            style(entry.release_date.unwrap_or_default()).dim()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_planner(
    from: &str,
    to: Option<PathBuf>,
    to_version: Option<String>,
    variant: JavaVariant,
    name: Option<String>,
    output_dir: Option<PathBuf>,
    old_baseline: Option<PathBuf>,
    old_zip: Option<PathBuf>,
    new_baseline: Option<PathBuf>,
    excluded_saves: Vec<String>,
    include_backups: bool,
) -> Result<UpgradePlan> {
    let source_path = resolve_source_arg(from)?;
    let target = resolve_target_arg(to, to_version, variant)?;
    let plan_opts = PlanOptions {
        new_instance_name: name,
        output_parent_dir: output_dir,
        old_baseline_bundle_path: old_baseline,
        old_release_zip_path: old_zip,
        new_baseline_bundle_path: new_baseline,
        excluded_saves,
        backups_policy: Some(if include_backups {
            BackupsPolicy::ReflinkOrCopy
        } else {
            BackupsPolicy::Skip
        }),
    };

    let check = check_required_baselines(&source_path, &target, &plan_opts)?;
    if !check.missing.is_empty() {
        println!(
            "\n{} Clean first-launch baselines are required before planning:",
            style("!").yellow().bold()
        );
        for missing in &check.missing {
            println!(
                "  • {} — GTNH {} ({})",
                missing.role.label(),
                style(&missing.gtnh_version).cyan().bold(),
                missing.java_variant.display_name()
            );
            if !prompt_yes_no(
                &format!(
                    "  Create clean Prism instance `UpgradeNH Baseline ({})` now? [Y/n]: ",
                    missing.gtnh_version
                ),
                true,
            )? {
                bail!(
                    "Clean first-launch baseline required for GTNH {} before upgrading.",
                    missing.gtnh_version
                );
            }
            let prep_pb = spinner(&format!(
                "Preparing clean Prism instance for GTNH {}...",
                missing.gtnh_version
            ));
            let prepared = prepare_prism_baseline_instance(
                missing,
                &check.prism_instances_dir,
                &CancelToken::new(),
                |ev| match ev {
                    CoreEvent::Phase { title } => prep_pb.set_message(title),
                    CoreEvent::Progress { item, .. } => prep_pb.set_message(item),
                    _ => {}
                },
            )?;
            prep_pb.finish_and_clear();
            println!(
                "\n{} Created `{}` in {}",
                style("✓").green().bold(),
                style(&prepared.instance_display_name).cyan().bold(),
                prepared.instance_dir.display()
            );
            println!(
                "  1. Open Prism Launcher and launch `{}`.",
                prepared.instance_display_name
            );
            println!("  2. Wait until the Minecraft Main Menu finishes loading.");
            println!("  3. Click Quit Game to close Minecraft cleanly.");
            loop {
                print!("  Press Enter once you have launched and quit the game: ");
                io::stdout().flush()?;
                let mut line = String::new();
                io::stdin().read_line(&mut line)?;
                match poll_prism_baseline_status(&prepared) {
                    PrismCaptureStatus::ReadyToCapture { config_count } => {
                        let delete_temp = if prepared.created_by_upgradenh {
                            prompt_yes_no(
                                &format!(
                                    "  Detected {config_count} config files. Delete temporary `{}` Prism instance after capturing? [Y/n]: ",
                                    prepared.instance_display_name
                                ),
                                true,
                            )?
                        } else {
                            false
                        };
                        let saved = finalize_prism_baseline_capture(&prepared, delete_temp)?;
                        println!(
                            "{} Captured and cached GTNH {} baseline at {}",
                            style("✓").green().bold(),
                            missing.gtnh_version,
                            style(saved.display()).cyan()
                        );
                        break;
                    }
                    PrismCaptureStatus::Running => {
                        println!(
                            "  {} Minecraft appears to still be running — please quit the game first.",
                            style("!").yellow().bold()
                        );
                    }
                    PrismCaptureStatus::WaitingForLaunch => {
                        println!(
                            "  {} `options.txt` not found yet — please launch `{}` to the Main Menu and quit.",
                            style("!").yellow().bold(),
                            prepared.instance_display_name
                        );
                    }
                }
            }
        }
    }

    let pb = spinner("Inspecting instance and computing 4-way semantic merge...");

    let plan = build_upgrade_plan(&source_path, target, &plan_opts, |ev| {
        if let CoreEvent::Phase { title } = ev {
            pb.set_message(title);
        }
    })?;
    pb.finish_and_clear();
    Ok(plan)
}

fn resolve_source_arg(from: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(from);
    if direct.exists() {
        return Ok(direct);
    }
    for inst in discover_instances() {
        if inst.name.eq_ignore_ascii_case(from)
            || inst
                .root_dir
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(from))
        {
            return Ok(inst.root_dir);
        }
    }
    bail!(
        "Could not find source instance `{from}` as a path or discovered Prism/MultiMC instance name"
    )
}

fn resolve_target_arg(
    to: Option<PathBuf>,
    to_version: Option<String>,
    variant: JavaVariant,
) -> Result<TargetSource> {
    if let Some(path) = to {
        if path.is_dir() {
            let mc = resolve_minecraft_subdir(&path);
            let detected_variant = detect_java_variant(&path, &mc);
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let gtnh_version = detect_gtnh_version(&path, &mc, &name);
            let has_launched = mc.join("options.txt").is_file() || mc.join("logs").is_dir();
            return Ok(TargetSource::ExistingInstance {
                root_dir: path,
                gtnh_version,
                java_variant: if detected_variant == JavaVariant::Unknown {
                    variant
                } else {
                    detected_variant
                },
                has_launched,
            });
        } else if path.is_file() {
            let (_, ver, detected_var) = snapshot_local_zip(&path, false)?;
            return Ok(TargetSource::LocalArchive {
                zip_path: path,
                gtnh_version: ver,
                java_variant: detected_var,
            });
        }
        bail!("Target path {} does not exist", path.display());
    }

    if let Some(ver) = to_version {
        let (j8, j17) = default_mmc_zip_urls(&ver);
        let download_url = match variant {
            JavaVariant::Java8 => j8,
            _ => j17,
        };
        return Ok(TargetSource::RemoteRelease {
            gtnh_version: ver,
            java_variant: variant,
            download_url,
        });
    }

    bail!("Specify either `--to <zip-or-instance-dir>` or `--to-version <gtnh-version>`")
}

fn print_plan_summary(plan: &UpgradePlan) {
    println!(
        "\n{}  {} ({}) -> {} ({})",
        style("UpgradeNH Plan").bold().underlined(),
        style(&plan.source.name).cyan().bold(),
        plan.source.gtnh_version.as_deref().unwrap_or("?"),
        style(&plan.new_instance_name).green().bold(),
        plan.target.version_label()
    );
    println!(
        "  Output Directory : {}",
        plan.output_parent_dir
            .join(&plan.new_instance_name)
            .display()
    );
    println!(
        "  Old Baseline     : {}",
        style(&plan.baseline_quality.old_source_description).dim()
    );
    println!(
        "  New Baseline     : {}",
        style(&plan.baseline_quality.new_source_description).dim()
    );

    for warn in &plan.version_warnings {
        println!(
            "\n  {} [{}] {}",
            style("!").yellow().bold(),
            style(&warn.code).yellow(),
            warn.message
        );
    }

    println!("\n  {}:", style("World Saves").bold());
    if plan.worlds.is_empty() {
        println!("    (none)");
    }
    for w in &plan.worlds {
        let badge = if w.selected {
            style("[MIGRATE]").green()
        } else {
            style("[SKIP]   ").dim()
        };
        println!(
            "    {} {} ({}) — {} + {} map/NEI data",
            badge,
            style(&w.display_name).bold(),
            w.game_mode,
            human_bytes(w.world_size_bytes),
            human_bytes(w.companion_size_bytes)
        );
    }

    if !plan.custom_mods.is_empty() || plan.default_server_list.is_some() {
        println!("\n  {}:", style("Mod Adjustments").bold());
        if let Some(ref dsl) = plan.default_server_list {
            let tag = if dsl.disable_in_target {
                style("[DISABLE]").green().bold()
            } else {
                style("[KEEP]   ").dim()
            };
            println!(
                "    {} DefaultServerList — {}",
                tag,
                style(&dsl.reason).dim()
            );
        }
        for m in &plan.custom_mods {
            let tag = if !m.compatible {
                style("[BLOCKED]").red().bold()
            } else if m.enabled {
                style("[COPY]   ").green()
            } else {
                style("[SKIP]   ").dim()
            };
            println!("    {} {} — {}", tag, m.file_name, style(&m.reason).dim());
        }
    }

    println!(
        "\n  {} ({} keep yours, {} keybindings, {} conflicts):",
        style("Smart Settings Merge").bold(),
        plan.applied_user_setting_count(),
        plan.keybinding_change_count(),
        plan.conflict_count()
    );
    for file in &plan.setting_diffs {
        println!("    {}", style(&file.rel_path).cyan());
        for c in &file.changes {
            let status = match c.disposition {
                MergeDisposition::CarryUserValue => style("KEEP_YOURS").green(),
                MergeDisposition::KeepNewDefault => style("USE_NEW_DEF").dim(),
                MergeDisposition::Conflict(choice) => {
                    if choice == ResolutionChoice::CarryUser {
                        style("CONFLICT->YOURS").yellow().bold()
                    } else {
                        style("CONFLICT->NEW").yellow().bold()
                    }
                }
            };
            let old_s = c
                .old_baseline
                .as_ref()
                .map(|v| options_txt::format_setting_value_for_ui(&file.rel_path, &c.key, v))
                .unwrap_or_else(|| "1st-boot".into());
            let yours_s = options_txt::format_setting_value_for_ui(
                &file.rel_path,
                &c.key,
                &c.effective_user_value,
            );
            let new_s = c
                .new_default
                .as_ref()
                .map(|v| options_txt::format_setting_value_for_ui(&file.rel_path, &c.key, v))
                .unwrap_or_else(|| "1st-boot".into());
            println!(
                "      [{status}] {:<44} old={old_s} | yours={} | new_default={new_s}",
                c.key,
                style(yours_s).bold()
            );
        }
    }
}

fn interactive_refine_plan(plan: &mut UpgradePlan) -> Result<()> {
    if plan.worlds.len() > 1 {
        println!(
            "\n{}",
            style("Review Single-Player Worlds to Migrate:").bold()
        );
        for w in &mut plan.worlds {
            let prompt = format!(
                "  Migrate save `{}` ({}, {})? [Y/n]: ",
                w.display_name,
                w.game_mode,
                human_bytes(w.world_size_bytes + w.companion_size_bytes)
            );
            w.selected = prompt_yes_no(&prompt, w.selected)?;
        }
    }

    for file in &mut plan.setting_diffs {
        for change in &mut file.changes {
            if matches!(change.disposition, MergeDisposition::Conflict(_)) {
                let old_s = change
                    .old_baseline
                    .as_ref()
                    .map(|v| v.short_display())
                    .unwrap_or_else(|| "unknown".into());
                let new_s = change
                    .new_default
                    .as_ref()
                    .map(|v| v.short_display())
                    .unwrap_or_else(|| "none".into());
                let default_carry = change.disposition.should_apply_user();
                println!(
                    "\n  {} {}:{}",
                    style("Resolve").yellow().bold(),
                    style(&file.rel_path).cyan(),
                    style(&change.key).bold()
                );
                println!(
                    "    [1] Carry your value     : {}",
                    change.effective_user_value.short_display()
                );
                println!("    [2] Keep new GTNH default: {new_s} (old baseline: {old_s})");
                let choice = prompt_yes_no(
                    &format!(
                        "  Carry your value? [{}]: ",
                        if default_carry { "Y/n" } else { "y/N" }
                    ),
                    default_carry,
                )?;
                change.disposition.set_choice(choice);
            }
        }
    }

    if !prompt_yes_no(
        &format!(
            "\nCreate upgraded instance `{}` now? [Y/n]: ",
            plan.new_instance_name
        ),
        true,
    )? {
        bail!("Upgrade cancelled by user.");
    }
    Ok(())
}

fn prompt_yes_no(prompt: &str, default_yes: bool) -> Result<bool> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let t = line.trim().to_ascii_lowercase();
    if t.is_empty() || t == "1" {
        return Ok(if t == "1" { true } else { default_yes });
    }
    if t == "2" {
        return Ok(false);
    }
    Ok(t.starts_with('y'))
}

fn run_executor(plan: &UpgradePlan) -> Result<()> {
    let pb = spinner("Creating upgraded GTNH instance...");
    let receipt = execute_upgrade_plan(plan, &CancelToken::new(), |ev| match ev {
        CoreEvent::Phase { title } => pb.set_message(title),
        CoreEvent::Progress { item, .. } => {
            pb.set_message(item);
        }
        _ => {}
    })?;
    pb.finish_and_clear();

    let total_files = receipt.used_cow_reflinks + receipt.copied_files;
    println!(
        "\n{} Created upgraded GTNH {} instance at {}",
        style("✓").green().bold(),
        receipt.target_version,
        style(receipt.new_instance_dir.display()).green().bold()
    );
    println!(
        "  Worlds migrated: {} | Settings applied: {} | Files transferred: {}{}",
        receipt.migrated_worlds.len(),
        receipt.applied_settings_count,
        total_files,
        if receipt.disabled_default_server_list {
            " | DefaultServerList disabled"
        } else {
            ""
        }
    );
    Ok(())
}

fn cmd_baseline(action: BaselineCommands) -> Result<()> {
    match action {
        BaselineCommands::SyncPlan {
            index,
            max_jobs,
            target_version,
            force_resync,
            output,
        } => {
            let existing = if index.is_file() {
                serde_json::from_str::<BaselineRepoIndex>(&fs::read_to_string(&index)?)?
            } else {
                BaselineRepoIndex::default()
            };
            let upstream = fetch_gtnh_versions_catalog()?;
            let matrix = compute_sync_plan(
                &upstream,
                &existing,
                max_jobs,
                target_version.as_deref(),
                force_resync,
            );
            let json = serde_json::to_string_pretty(&matrix)?;
            if let Some(out_path) = output {
                fs::write(out_path, &json)?;
            }
            println!("{json}");
            Ok(())
        }
        BaselineCommands::Capture {
            version,
            variant,
            zip_url,
            out,
            meta_out,
            timeout_secs,
            launch_cmd,
        } => {
            let pb = spinner("Capturing headless first-launch baseline bundle...");
            let rec = capture_baseline_bundle(&CaptureOptions {
                gtnh_version: version,
                java_variant: variant.into(),
                zip_source: zip_url,
                out_bundle_path: out.clone(),
                out_meta_sidecar: meta_out,
                custom_launch_cmd: launch_cmd,
                timeout: Duration::from_secs(timeout_secs),
            })?;
            pb.finish_and_clear();
            println!(
                "{} Captured {} ({}) -> {} ({} bytes, sha256={})",
                style("✓").green().bold(),
                rec.gtnh_version,
                rec.java_variant.as_slug(),
                out.display(),
                rec.size_bytes,
                &rec.lfs_sha256[..12]
            );
            Ok(())
        }
        BaselineCommands::UpdateIndex {
            baselines_dir,
            index,
            cdn_base,
        } => {
            let updated = update_baseline_repo_index(&baselines_dir, &index, cdn_base.as_deref())?;
            println!(
                "{} Updated {} ({} tracked GTNH versions)",
                style("✓").green().bold(),
                index.display(),
                updated.versions.len()
            );
            Ok(())
        }
    }
}

fn spinner(msg: &str) -> ProgressBar {
    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::with_template("{spinner:.cyan} {msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner()),
    );
    pb.enable_steady_tick(Duration::from_millis(90));
    pb.set_message(msg.to_string());
    pb
}

fn human_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let bf = b as f64;
    if bf >= GB {
        format!("{:.2} GB", bf / GB)
    } else if bf >= MB {
        format!("{:.1} MB", bf / MB)
    } else if bf >= KB {
        format!("{:.0} KB", bf / KB)
    } else {
        format!("{b} B")
    }
}

#[allow(dead_code)]
fn _path_ref(p: &Path) -> &Path {
    p
}
