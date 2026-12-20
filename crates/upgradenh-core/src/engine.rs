use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use walkdir::WalkDir;

use crate::baseline::{
    BASELINE_SCHEMA_VERSION, BaselineBundle, BaselineMetadata, load_cached_baseline_bundle,
    local_baseline_cache_dir, read_bundle_zst, save_cached_baseline_bundle,
};
use crate::cow::reflink_or_copy;
use crate::launcher::{
    apply_launcher_patch_to_instance_cfg, check_instance_not_locked, inspect_instance_dir,
    plan_launcher_patch, resolve_minecraft_subdir,
};
use crate::merge::{MergeInputs, RulesEngine, compute_smart_settings_plan};
use crate::parsers::forge_cfg::ForgeCfgDoc;
use crate::parsers::nbt_level::read_level_dat;
use crate::parsers::options_txt::{OptionsTxtDoc, vanilla_1_7_10_defaults};
use crate::parsers::{parse_settings_map, patch_settings_content};
use crate::plan::{
    BackupsPolicy, BaselineCheckResult, BaselineProvenance, BaselineRole, CancelToken, CoreEvent,
    CustomModAssessment, DataActionKind, DataTransferAction, DefaultServerListAction, JavaVariant,
    LauncherConfigPatch, LauncherKind, MissingBaseline, PrismCaptureStatus, SettingValue,
    TargetSource, UpgradePlan, UpgradeReceipt, UpgradeWarning, WorldMigrationSelection,
};
use crate::release::{
    StateSnapshot, default_mmc_zip_urls, ensure_cached_release_zip, local_downloads_cache_dir,
    normalize_rel_path, snapshot_minecraft_dir,
};
use crate::zip_io::extract_zip_to_instance_dir_with_progress;

#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    pub new_instance_name: Option<String>,
    pub output_parent_dir: Option<PathBuf>,
    /// Optional local directory or `.bundle.zst` file supplying precomputed `$Z_1 + L_1$` for source
    pub old_baseline_bundle_path: Option<PathBuf>,
    /// Optional local `.zip` for `$Z_1$` if no `.bundle.zst` is provided
    pub old_release_zip_path: Option<PathBuf>,
    /// Optional `.bundle.zst` for target `$V_2$`
    pub new_baseline_bundle_path: Option<PathBuf>,
    pub excluded_saves: Vec<String>,
    pub backups_policy: Option<BackupsPolicy>,
}

#[derive(Debug, Clone)]
pub struct PreparedBaselineInstance {
    pub missing: MissingBaseline,
    pub instance_dir: PathBuf,
    pub instance_display_name: String,
    pub shipped_snapshot: StateSnapshot,
    pub created_by_upgradenh: bool,
}

/// Check whether clean first-launch baselines exist for both the source and target.
///
/// Any missing baseline is returned so the GUI or CLI can guide the user through launching
/// and quitting a clean Prism instance to construct and cache it.
pub fn check_required_baselines(
    source_dir: &Path,
    target: &TargetSource,
    opts: &PlanOptions,
) -> Result<BaselineCheckResult> {
    let source = inspect_instance_dir(source_dir)?;
    let prism_instances_dir = opts
        .output_parent_dir
        .clone()
        .or_else(|| source.root_dir.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let mut missing = Vec::new();

    // 1. Check source (V1) baseline
    let old_ready = if let Some(ref p) = opts.old_baseline_bundle_path {
        Some(format!("Bundle {}", p.display()))
    } else if let Some(ref v1) = source.gtnh_version
        && load_cached_baseline_bundle(v1, source.java_variant).is_some()
    {
        Some(format!("Cached GTNH {v1} baseline"))
    } else {
        let ver_str = source
            .gtnh_version
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let zip_url = source.gtnh_version.as_deref().map(|v| {
            let (j8, j17) = default_mmc_zip_urls(v);
            match source.java_variant {
                JavaVariant::Java8 => j8,
                _ => j17,
            }
        });
        missing.push(MissingBaseline {
            role: BaselineRole::OldSource,
            gtnh_version: ver_str,
            java_variant: source.java_variant,
            zip_url,
            local_zip_path: opts.old_release_zip_path.clone(),
            existing_unlaunched_dir: None,
        });
        None
    };

    // 2. Check target (V2) baseline
    let target_ver = target.version_label();
    let target_var = target.java_variant();
    let new_ready = if let Some(ref p) = opts.new_baseline_bundle_path {
        Some(format!("Bundle {}", p.display()))
    } else if matches!(
        target,
        TargetSource::ExistingInstance {
            has_launched: true,
            ..
        }
    ) {
        Some(format!("Pre-launched GTNH {target_ver} instance"))
    } else if load_cached_baseline_bundle(&target_ver, target_var).is_some() {
        Some(format!("Cached GTNH {target_ver} baseline"))
    } else {
        let (zip_url, local_zip_path, existing_unlaunched_dir) = match target {
            TargetSource::RemoteRelease { download_url, .. } => {
                (Some(download_url.clone()), None, None)
            }
            TargetSource::LocalArchive { zip_path, .. } => (None, Some(zip_path.clone()), None),
            TargetSource::ExistingInstance { root_dir, .. } => (None, None, Some(root_dir.clone())),
        };
        missing.push(MissingBaseline {
            role: BaselineRole::NewTarget,
            gtnh_version: target_ver,
            java_variant: target_var,
            zip_url,
            local_zip_path,
            existing_unlaunched_dir,
        });
        None
    };

    Ok(BaselineCheckResult {
        source,
        old_ready,
        new_ready,
        missing,
        prism_instances_dir,
    })
}

/// Creates (or reuses) a clean Prism Launcher instance for a missing GTNH baseline so the user can
/// launch it to the Main Menu and quit cleanly.
pub fn prepare_prism_baseline_instance(
    missing: &MissingBaseline,
    prism_instances_dir: &Path,
    cancel: &CancelToken,
    mut on_event: impl FnMut(CoreEvent),
) -> Result<PreparedBaselineInstance> {
    if let Some(ref unlaunched_dir) = missing.existing_unlaunched_dir {
        let mc_dir = resolve_minecraft_subdir(unlaunched_dir);
        let shipped = snapshot_minecraft_dir(&mc_dir, false)?;
        let display_name = unlaunched_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("GTNH {}", missing.gtnh_version));
        return Ok(PreparedBaselineInstance {
            missing: missing.clone(),
            instance_dir: unlaunched_dir.clone(),
            instance_display_name: display_name,
            shipped_snapshot: shipped,
            created_by_upgradenh: false,
        });
    }

    let safe_ver: String = missing
        .gtnh_version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let folder_name = format!(
        "UpgradeNH-Baseline-{safe_ver}-{}",
        missing.java_variant.as_slug()
    );
    let display_name = format!("UpgradeNH Baseline ({})", missing.gtnh_version);
    let instance_dir = prism_instances_dir.join(&folder_name);

    if instance_dir.join("instance.cfg").is_file() {
        let mc_dir = resolve_minecraft_subdir(&instance_dir);
        let shipped = snapshot_minecraft_dir(&mc_dir, false)?;
        return Ok(PreparedBaselineInstance {
            missing: missing.clone(),
            instance_dir,
            instance_display_name: display_name,
            shipped_snapshot: shipped,
            created_by_upgradenh: true,
        });
    }

    fs::create_dir_all(prism_instances_dir)?;
    let staging_dir = prism_instances_dir.join(format!(
        ".upgradenh-baseline-staging-{}",
        Timestamp::now().as_millisecond()
    ));
    fs::create_dir_all(&staging_dir)?;

    let extract_res = (|| -> Result<()> {
        if let Some(ref local_zip) = missing.local_zip_path {
            on_event(CoreEvent::Phase {
                title: format!("Unpacking GTNH {} archive...", missing.gtnh_version),
            });
            extract_zip_to_instance_dir_with_progress(
                local_zip,
                &staging_dir,
                cancel,
                |cur, total| {
                    on_event(CoreEvent::Progress {
                        current: cur,
                        total,
                        item: format!(
                            "Unpacking GTNH {} ({cur}/{total} files)",
                            missing.gtnh_version
                        ),
                    });
                },
            )?;
        } else if let Some(ref url) = missing.zip_url {
            let cached_zip = ensure_cached_release_zip(
                &missing.gtnh_version,
                missing.java_variant,
                url,
                cancel,
                &mut on_event,
            )?;

            on_event(CoreEvent::Phase {
                title: format!("Unpacking GTNH {} archive...", missing.gtnh_version),
            });
            extract_zip_to_instance_dir_with_progress(
                &cached_zip,
                &staging_dir,
                cancel,
                |cur, total| {
                    on_event(CoreEvent::Progress {
                        current: cur,
                        total,
                        item: format!(
                            "Unpacking GTNH {} ({cur}/{total} files)",
                            missing.gtnh_version
                        ),
                    });
                },
            )?;
        } else {
            bail!(
                "No download URL or local .zip archive available to create a clean GTNH {} instance.",
                missing.gtnh_version
            );
        }

        let icfg_path = staging_dir.join("instance.cfg");
        if icfg_path.is_file() {
            let raw = fs::read_to_string(&icfg_path)?;
            let patched = apply_launcher_patch_to_instance_cfg(
                &raw,
                &display_name,
                &LauncherConfigPatch::default(),
            )?;
            fs::write(&icfg_path, patched)?;
        }

        if instance_dir.exists() {
            fs::remove_dir_all(&instance_dir)?;
        }
        fs::rename(&staging_dir, &instance_dir)?;
        Ok(())
    })();

    if extract_res.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    extract_res?;

    let mc_dir = resolve_minecraft_subdir(&instance_dir);
    let shipped_snapshot = snapshot_minecraft_dir(&mc_dir, false)?;

    Ok(PreparedBaselineInstance {
        missing: missing.clone(),
        instance_dir,
        instance_display_name: display_name,
        shipped_snapshot,
        created_by_upgradenh: true,
    })
}

/// Returns `true` when Minecraft 1.7.10 / Forge has completed a clean first launch.
/// Note: Minecraft 1.7.10 does not write `options.txt` if the user quits from the Main Menu without
/// opening Options, so we also accept a completed `logs/latest.log` (`Stopping!`) or FML load completion.
fn has_completed_first_launch(mc_dir: &Path) -> bool {
    if mc_dir.join("options.txt").is_file() {
        return true;
    }
    let latest_path = mc_dir.join("logs/latest.log");
    if let Ok(latest) = fs::read_to_string(&latest_path) {
        return latest.contains("Stopping!");
    }
    if let Ok(fml) = fs::read_to_string(mc_dir.join("logs/fml-client-latest.log"))
        && fml.contains("Forge Mod Loader has successfully loaded")
    {
        return true;
    }
    false
}

/// Poll whether the user has launched and cleanly exited the prepared Prism baseline instance.
pub fn poll_prism_baseline_status(prepared: &PreparedBaselineInstance) -> PrismCaptureStatus {
    let mc_dir = resolve_minecraft_subdir(&prepared.instance_dir);
    let is_locked = check_instance_not_locked(&prepared.instance_dir).is_err();
    if is_locked {
        return PrismCaptureStatus::Running;
    }

    if has_completed_first_launch(&mc_dir) {
        let config_count = WalkDir::new(mc_dir.join("config"))
            .max_depth(3)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .count()
            + usize::from(mc_dir.join("options.txt").is_file());
        return PrismCaptureStatus::ReadyToCapture { config_count };
    }

    if mc_dir.join("logs/latest.log").is_file()
        || mc_dir.join("logs/fml-client-latest.log").is_file()
    {
        return PrismCaptureStatus::Running;
    }

    PrismCaptureStatus::WaitingForLaunch
}

/// Captures the post-first-launch baseline from a launched & exited Prism instance, saves it to the
/// local baseline cache, and optionally removes the temporary Prism instance folder.
pub fn finalize_prism_baseline_capture(
    prepared: &PreparedBaselineInstance,
    delete_temp_instance: bool,
) -> Result<PathBuf> {
    check_instance_not_locked(&prepared.instance_dir)?;
    let mc_dir = resolve_minecraft_subdir(&prepared.instance_dir);
    if !has_completed_first_launch(&mc_dir) {
        bail!(
            "First launch has not completed yet in {}. Please launch `{}` in Prism Launcher until the Main Menu loads, then quit cleanly before capturing.",
            mc_dir.display(),
            prepared.instance_display_name
        );
    }

    let first_launch = snapshot_minecraft_dir(&mc_dir, true)?;
    let bundle = BaselineBundle {
        metadata: Some(BaselineMetadata {
            schema_version: BASELINE_SCHEMA_VERSION,
            gtnh_version: prepared.missing.gtnh_version.clone(),
            java_variant: prepared.missing.java_variant,
            source_zip_url: prepared
                .missing
                .zip_url
                .clone()
                .or_else(|| {
                    prepared
                        .missing
                        .local_zip_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                })
                .unwrap_or_default(),
            source_zip_sha256: String::new(),
            upgradenh_version: env!("CARGO_PKG_VERSION").to_string(),
            captured_at_utc: Timestamp::now().to_string(),
        }),
        shipped: prepared.shipped_snapshot.clone(),
        first_launch,
    };

    let saved_path = save_cached_baseline_bundle(
        &prepared.missing.gtnh_version,
        prepared.missing.java_variant,
        &bundle,
    )?;

    if delete_temp_instance && prepared.created_by_upgradenh {
        let _ = fs::remove_dir_all(&prepared.instance_dir);
    }

    Ok(saved_path)
}

/// Phase 2 Planner: Inspects `$U_1$`, resolves `$B_1$` and `$B_2$`, enumerates worlds + sidecar sizes,
/// audits custom mods & Java 8 -> 17-25 transitions, and computes the 4-way smart settings diff.
pub fn build_upgrade_plan(
    source_dir: &Path,
    target: TargetSource,
    opts: &PlanOptions,
    mut on_event: impl FnMut(CoreEvent),
) -> Result<UpgradePlan> {
    on_event(CoreEvent::Phase {
        title: "Inspecting source GTNH instance".into(),
    });
    let source = inspect_instance_dir(source_dir)?;
    let rules = RulesEngine::default();

    let user_old = snapshot_minecraft_dir(&source.minecraft_dir, true)?;

    on_event(CoreEvent::Phase {
        title: "Resolving old & target configuration baselines".into(),
    });
    let (old_bundle, old_desc) =
        resolve_old_baseline(&source.gtnh_version, source.java_variant, opts)?;
    let (new_bundle, new_desc) = resolve_new_baseline(&target, opts)?;

    // Version & Java architecture transition warnings
    let mut version_warnings = Vec::new();
    let target_variant = target.java_variant();
    if source.java_variant == JavaVariant::Java8 && target_variant == JavaVariant::Java17To25 {
        version_warnings.push(UpgradeWarning {
            code: "JAVA8_TO_JAVA17".into(),
            message: "Migrating from Java 8 (LWJGL 2) to Java 17+ (lwjgl3ify): custom keybinds and modifier chords will be preserved, obsolete Java 8 GC flags will be stripped, and incompatible Java 8 performance mods (OptiFine/FastCraft) will be disabled.".into(),
        });
    }
    if let (Some(v1), v2) = (&source.gtnh_version, target.version_label())
        && let (Some(m1), Some(m2)) = (minor_ver_num(v1), minor_ver_num(&v2))
        && m2 > m1 + 1
    {
        version_warnings.push(UpgradeWarning {
                    code: "MAJOR_VERSION_JUMP".into(),
                    message: format!(
                        "Jumping across multiple GTNH minor releases ({v1} -> {v2}); the GTNH Wiki recommends loading worlds incrementally through intermediate minor releases if legacy mod migrations (e.g. < 2.6 FTBUtilities -> ServerUtilities) apply."
                    ),
                });
    }

    // Enumerate single-player saves + coupled companion sizes (JourneyMap SP + NEI local)
    on_event(CoreEvent::Phase {
        title: "Scanning world saves and companion caches".into(),
    });
    let worlds = discover_worlds(&source.minecraft_dir, &opts.excluded_saves);

    // Enumerate global data artifacts from the GTNH Migration Guide
    let backups_policy = opts.backups_policy.unwrap_or(BackupsPolicy::Skip);
    let data_actions = discover_data_actions(&source.minecraft_dir, backups_policy);

    // Audit user-added mods (`U1/mods \ Z1/mods`) & check whether DefaultServerList was disabled
    let custom_mods =
        assess_custom_mods(&user_old, &old_bundle, &new_bundle, target_variant, &rules);
    let default_server_list = detect_disabled_default_server_list(&source.minecraft_dir, &user_old);

    // Sanitize launcher `instance.cfg`
    let launcher_patch = plan_launcher_patch(
        &source.root_dir,
        target_variant,
        &rules.obsolete_java8_jvm_prefixes,
    );

    // Compute exact 3-way smart settings diff using required clean baselines
    on_event(CoreEvent::Phase {
        title: "Computing semantic settings diff".into(),
    });
    let setting_diffs = compute_smart_settings_plan(&MergeInputs {
        rules: &rules,
        old_bundle: &old_bundle,
        user_old: &user_old,
        new_bundle: &new_bundle,
        source_variant: source.java_variant,
        target_variant,
    });

    let output_parent_dir = opts.output_parent_dir.clone().unwrap_or_else(|| {
        source
            .root_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });
    let default_name = opts.new_instance_name.clone().unwrap_or_else(|| {
        let base = format!("GTNH-{}", target.version_label());
        if !output_parent_dir.join(&base).exists() {
            return base;
        }
        for n in 2..=999 {
            let candidate = format!("{base}-{n}");
            if !output_parent_dir.join(&candidate).exists() {
                return candidate;
            }
        }
        base
    });

    Ok(UpgradePlan {
        new_instance_name: default_name,
        output_parent_dir,
        source,
        target,
        baseline_quality: BaselineProvenance {
            old_source_description: old_desc,
            new_source_description: new_desc,
        },
        version_warnings,
        worlds,
        data_actions,
        custom_mods,
        default_server_list,
        launcher_patch,
        setting_diffs,
    })
}

fn resolve_old_baseline(
    source_ver: &Option<String>,
    source_variant: JavaVariant,
    opts: &PlanOptions,
) -> Result<(BaselineBundle, String)> {
    if let Some(ref bundle_path) = opts.old_baseline_bundle_path {
        let b = read_bundle_zst(bundle_path)?;
        return Ok((b, format!("Bundle {}", bundle_path.display())));
    }
    if let Some(ver) = source_ver
        && let Some(cached) = load_cached_baseline_bundle(ver, source_variant)
    {
        return Ok((cached, format!("Cached GTNH {ver} baseline")));
    }
    bail!(
        "Clean first-launch baseline required for source GTNH {}. Capture a baseline first before building the upgrade plan.",
        source_ver.as_deref().unwrap_or("unknown")
    );
}

fn resolve_new_baseline(
    target: &TargetSource,
    opts: &PlanOptions,
) -> Result<(BaselineBundle, String)> {
    if let Some(ref bundle_path) = opts.new_baseline_bundle_path {
        let b = read_bundle_zst(bundle_path)?;
        return Ok((b, format!("Bundle {}", bundle_path.display())));
    }
    let target_ver = target.version_label();
    let target_var = target.java_variant();

    if let TargetSource::ExistingInstance {
        root_dir,
        has_launched: true,
        ..
    } = target
    {
        let mc_dir = resolve_minecraft_subdir(root_dir);
        let snap = snapshot_minecraft_dir(&mc_dir, true)?;
        return Ok((
            BaselineBundle {
                metadata: None,
                shipped: snap.clone(),
                first_launch: snap,
            },
            format!("Existing V2 instance {}", root_dir.display()),
        ));
    }

    if let Some(cached) = load_cached_baseline_bundle(&target_ver, target_var) {
        return Ok((cached, format!("Cached GTNH {target_ver} baseline")));
    }

    bail!(
        "Clean first-launch baseline required for target GTNH {target_ver}. Capture a baseline first before building the upgrade plan."
    );
}

fn discover_worlds(minecraft_dir: &Path, excluded: &[String]) -> Vec<WorldMigrationSelection> {
    let saves_dir = minecraft_dir.join("saves");
    let Ok(entries) = fs::read_dir(&saves_dir) else {
        return Vec::new();
    };
    let excluded_set: BTreeSet<String> = excluded.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut worlds = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let folder_name = entry.file_name().to_string_lossy().to_string();
        if folder_name.eq_ignore_ascii_case("NEI") {
            continue;
        }
        let level_dat = path.join("level.dat");
        if !level_dat.is_file() && !path.join("level.dat_old").is_file() {
            continue;
        }

        let summary = read_level_dat(&level_dat).unwrap_or_default();
        let display_name = summary
            .level_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| folder_name.clone());
        let game_mode = summary.game_mode_label().to_string();
        let world_size_bytes = dir_size_bytes(&path);

        let jm_sp = minecraft_dir.join("journeymap/data/sp").join(&folder_name);
        let nei_local = minecraft_dir.join("saves/NEI/local").join(&folder_name);
        let nei_world = minecraft_dir.join("saves/NEI/world").join(&folder_name);
        let companion_size_bytes =
            dir_size_bytes(&jm_sp) + dir_size_bytes(&nei_local) + dir_size_bytes(&nei_world);

        let is_excluded = excluded_set.contains(&folder_name.to_ascii_lowercase())
            || excluded_set.contains(&display_name.to_ascii_lowercase());

        worlds.push(WorldMigrationSelection {
            folder_name,
            display_name,
            game_mode,
            last_played_ms: summary.last_played_ms,
            world_size_bytes,
            companion_size_bytes,
            selected: !is_excluded,
        });
    }

    worlds.sort_by(|a, b| {
        b.last_played_ms
            .cmp(&a.last_played_ms)
            .then_with(|| a.folder_name.cmp(&b.folder_name))
    });
    worlds
}

fn discover_data_actions(
    minecraft_dir: &Path,
    backups_policy: BackupsPolicy,
) -> Vec<DataTransferAction> {
    let mut actions = Vec::new();
    let candidates = [
        (
            "saves/NEI/global",
            "NEI global recipe bookmarks & panel layout",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "journeymap/data/mp",
            "JourneyMap multiplayer maps & waypoints",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "journeymap/icon",
            "JourneyMap custom icons & themes",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "visualprospecting",
            "VisualProspecting ore vein & underground fluid scans",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "TCNodeTracker",
            "Thaumcraft aura node tracking data",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "schematics",
            "Saved Schematica building templates",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "local",
            "Legacy FTBUtilities data (for < 2.6.0 auto-import into ServerUtilities)",
            DataActionKind::DirectoryVerbatim,
            true,
        ),
        (
            "resourcepacks",
            "Custom user-added resource packs (set-diff against shipped packs)",
            DataActionKind::SetDiffDirectory,
            true,
        ),
        (
            "shaderpacks",
            "Custom user-added shader packs",
            DataActionKind::SetDiffDirectory,
            true,
        ),
        (
            "servers.dat",
            "Multiplayer server list",
            DataActionKind::FileVerbatim,
            true,
        ),
        (
            "BotaniaVars.dat",
            "Lexica Botania persistent state",
            DataActionKind::FileVerbatim,
            true,
        ),
        (
            "backups",
            "Historical world backup archives (old instance stays untouched on disk)",
            DataActionKind::Backups(backups_policy),
            backups_policy == BackupsPolicy::ReflinkOrCopy,
        ),
    ];

    for (rel, desc, kind, enabled) in candidates {
        let full = find_case_insensitive_child(minecraft_dir, rel);
        if let Some(existing_path) = full {
            let size_bytes = if existing_path.is_dir() {
                dir_size_bytes(&existing_path)
            } else {
                fs::metadata(&existing_path).map(|m| m.len()).unwrap_or(0)
            };
            actions.push(DataTransferAction {
                rel_path: rel.to_string(),
                description: desc.to_string(),
                size_bytes,
                enabled,
                kind,
            });
        }
    }
    actions
}

fn assess_custom_mods(
    user_old: &StateSnapshot,
    old_bundle: &BaselineBundle,
    new_bundle: &BaselineBundle,
    target_variant: JavaVariant,
    rules: &RulesEngine,
) -> Vec<CustomModAssessment> {
    if old_bundle.shipped.mod_hashes.is_empty() {
        // Without Z1's mod list, only flag explicitly incompatible mods like OptiFine/FastCraft when moving to Angelica
        let mut flagged = Vec::new();
        let target_has_angelica = new_bundle
            .shipped
            .mod_hashes
            .keys()
            .any(|k| k.to_ascii_lowercase().contains("angelica"))
            || target_variant == JavaVariant::Java17To25;
        if target_has_angelica {
            for (fname, sha) in &user_old.mod_hashes {
                if rules.is_incompatible_angelica_mod(fname) {
                    flagged.push(CustomModAssessment {
                        file_name: fname.clone(),
                        sha256: sha.clone(),
                        compatible: false,
                        reason: "Incompatible with Angelica / Java 17-25 rendering pipeline".into(),
                        enabled: false,
                    });
                }
            }
        }
        return flagged;
    }

    let z1_hashes: BTreeSet<&String> = old_bundle
        .shipped
        .mod_hashes
        .values()
        .chain(old_bundle.first_launch.mod_hashes.values())
        .collect();
    let z1_names: BTreeSet<String> = old_bundle
        .shipped
        .mod_hashes
        .keys()
        .chain(old_bundle.first_launch.mod_hashes.keys())
        .map(|k| k.to_ascii_lowercase())
        .collect();
    let target_has_angelica = new_bundle
        .shipped
        .mod_hashes
        .keys()
        .any(|k| k.to_ascii_lowercase().contains("angelica"))
        || target_variant == JavaVariant::Java17To25;

    let mut out = Vec::new();
    for (fname, sha) in &user_old.mod_hashes {
        if z1_hashes.contains(sha) || z1_names.contains(&fname.to_ascii_lowercase()) {
            continue;
        }
        let incompatible = target_has_angelica && rules.is_incompatible_angelica_mod(fname);
        out.push(CustomModAssessment {
            file_name: fname.clone(),
            sha256: sha.clone(),
            compatible: !incompatible,
            reason: if incompatible {
                "Incompatible with Angelica / Java 17-25 in target GTNH release".into()
            } else {
                "User-added mod not part of base GTNH release; verify 1.7.10 / GTNH compatibility"
                    .into()
            },
            enabled: !incompatible,
        });
    }
    out.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    out
}

/// Phase 3 Transactional Executor:
/// Stages the new instance inside `<output_parent_dir>/.upgradenh-staging-<pid>-<ts>`,
/// materializes `$V_2$`, reflinks/copies selected worlds & artifacts, applies lossless CST config patches,
/// records `.upgradenh/baseline.json` + `.upgradenh/receipt.json`, verifies syntax, and atomically renames.
pub fn execute_upgrade_plan(
    plan: &UpgradePlan,
    cancel: &CancelToken,
    mut on_event: impl FnMut(CoreEvent),
) -> Result<UpgradeReceipt> {
    check_instance_not_locked(&plan.source.root_dir)?;

    let final_dir = plan.output_parent_dir.join(&plan.new_instance_name);
    if final_dir.exists() {
        bail!(
            "Target instance directory already exists: {}. Choose a distinct instance name.",
            final_dir.display()
        );
    }
    fs::create_dir_all(&plan.output_parent_dir)?;

    let staging_dir = plan.output_parent_dir.join(format!(
        ".upgradenh-staging-{}-{}",
        std::process::id(),
        Timestamp::now().as_millisecond()
    ));
    fs::create_dir_all(&staging_dir)?;

    let res = execute_in_staging(plan, &staging_dir, &final_dir, cancel, &mut on_event);
    if res.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    res
}

#[derive(Default)]
struct TransferCounters {
    reflinked: usize,
    copied: usize,
}

fn execute_in_staging(
    plan: &UpgradePlan,
    staging_dir: &Path,
    final_dir: &Path,
    cancel: &CancelToken,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<UpgradeReceipt> {
    let mut counters = TransferCounters::default();

    // 1. Set up clean V2 target into `staging_dir`
    let ver_label = plan.target.version_label();
    on_event(CoreEvent::Phase {
        title: format!("Setting up clean GTNH {ver_label} base instance"),
    });
    materialize_target_base(&plan.target, staging_dir, cancel, &mut counters, on_event)?;
    check_cancelled(cancel)?;

    let target_mc_dir = if plan.source.launcher == LauncherKind::RawMinecraft
        && !staging_dir.join("instance.cfg").exists()
        && !staging_dir.join("mmc-pack.json").exists()
    {
        staging_dir.to_path_buf()
    } else {
        let mc = resolve_minecraft_subdir(staging_dir);
        fs::create_dir_all(&mc)?;
        mc
    };

    // 2. Migrate selected single-player worlds + coupled companion directories
    let selected_worlds: Vec<&WorldMigrationSelection> =
        plan.worlds.iter().filter(|w| w.selected).collect();
    let excluded_world_names: BTreeSet<String> = plan
        .worlds
        .iter()
        .filter(|w| !w.selected)
        .map(|w| w.folder_name.to_ascii_lowercase())
        .collect();

    if !selected_worlds.is_empty() {
        on_event(CoreEvent::Phase {
            title: format!("Copying {} selected world save(s)", selected_worlds.len()),
        });
        for world in &selected_worlds {
            check_cancelled(cancel)?;
            let label = format!("world `{}`", world.display_name);
            let src_world = plan
                .source
                .minecraft_dir
                .join("saves")
                .join(&world.folder_name);
            let dst_world = target_mc_dir.join("saves").join(&world.folder_name);
            if src_world.is_dir() {
                copy_tree_with_progress(
                    &src_world,
                    &dst_world,
                    &label,
                    cancel,
                    &mut counters,
                    on_event,
                )?;
            }

            // Coupled JourneyMap SP map & NEI per-world subsets
            for coupled_rel in [
                format!("journeymap/data/sp/{}", world.folder_name),
                format!("saves/NEI/local/{}", world.folder_name),
                format!("saves/NEI/world/{}", world.folder_name),
            ] {
                if let Some(src_c) =
                    find_case_insensitive_child(&plan.source.minecraft_dir, &coupled_rel)
                {
                    let dst_c = target_mc_dir.join(&coupled_rel);
                    copy_tree_with_progress(
                        &src_c,
                        &dst_c,
                        &coupled_rel,
                        cancel,
                        &mut counters,
                        on_event,
                    )?;
                }
            }
        }
    }

    // 3. Migrate enabled global data artifacts (filtering excluded worlds out of VisualProspecting/TCNodeTracker)
    let enabled_actions: Vec<_> = plan.data_actions.iter().filter(|a| a.enabled).collect();
    if !enabled_actions.is_empty() {
        on_event(CoreEvent::Phase {
            title: "Copying maps, prospecting caches, and resource packs".into(),
        });
    }
    for (a_idx, action) in enabled_actions.iter().enumerate() {
        check_cancelled(cancel)?;
        on_event(CoreEvent::Progress {
            current: (a_idx + 1) as u64,
            total: enabled_actions.len().max(1) as u64,
            item: format!("Copying {}", action.rel_path),
        });
        let Some(src_path) =
            find_case_insensitive_child(&plan.source.minecraft_dir, &action.rel_path)
        else {
            continue;
        };
        let dst_path = target_mc_dir.join(&action.rel_path);

        match action.kind {
            DataActionKind::FileVerbatim => {
                if src_path.is_file() {
                    reflink_or_copy_single(&src_path, &dst_path, &mut counters)?;
                }
            }
            DataActionKind::DirectoryVerbatim => {
                copy_tree_filtered_with_progress(
                    &src_path,
                    &dst_path,
                    &excluded_world_names,
                    &action.rel_path,
                    cancel,
                    &mut counters,
                    on_event,
                )?;
            }
            DataActionKind::SetDiffDirectory => {
                // Only copy files/packs that don't already exist in V2's clean shipped folder
                if src_path.is_dir() {
                    fs::create_dir_all(&dst_path)?;
                    for entry in fs::read_dir(&src_path)?.flatten() {
                        let target_item = dst_path.join(entry.file_name());
                        if !target_item.exists() {
                            if entry.path().is_dir() {
                                copy_tree_with_progress(
                                    &entry.path(),
                                    &target_item,
                                    &action.rel_path,
                                    cancel,
                                    &mut counters,
                                    on_event,
                                )?;
                            } else {
                                reflink_or_copy_single(&entry.path(), &target_item, &mut counters)?;
                            }
                        }
                    }
                }
            }
            DataActionKind::Backups(BackupsPolicy::ReflinkOrCopy) => {
                copy_tree_with_progress(
                    &src_path,
                    &dst_path,
                    "backups",
                    cancel,
                    &mut counters,
                    on_event,
                )?;
            }
            DataActionKind::Backups(BackupsPolicy::Skip) => {}
        }
    }

    // 4. Copy opted-in user custom mods
    for custom in plan.custom_mods.iter().filter(|m| m.enabled) {
        let src_mod = plan
            .source
            .minecraft_dir
            .join("mods")
            .join(&custom.file_name);
        let dst_mod = target_mc_dir.join("mods").join(&custom.file_name);
        if src_mod.is_file() && !dst_mod.exists() {
            reflink_or_copy_single(&src_mod, &dst_mod, &mut counters)?;
        }
    }

    // 4b. Disable `DefaultServerList` mod in upgraded instance if disabled in previous client
    let disabled_default_server_list = if plan
        .default_server_list
        .as_ref()
        .is_some_and(|d| d.disable_in_target)
    {
        disable_default_server_list_in_mods(&target_mc_dir.join("mods"))?
    } else {
        false
    };

    // 5. Apply settings & keybindings patches
    on_event(CoreEvent::Phase {
        title: "Applying your settings and keybindings".into(),
    });
    let total_cfg_files = plan.setting_diffs.len().max(1) as u64;
    let mut applied_settings_count = 0usize;
    for (cfg_idx, file_plan) in plan.setting_diffs.iter().enumerate() {
        on_event(CoreEvent::Progress {
            current: (cfg_idx + 1) as u64,
            total: total_cfg_files,
            item: format!("Updating {}", file_plan.rel_path),
        });
        let updates: BTreeMap<String, SettingValue> = file_plan
            .changes
            .iter()
            .filter(|c| c.disposition.should_apply_user())
            .map(|c| (c.key.clone(), c.effective_user_value.clone()))
            .collect();
        if updates.is_empty() {
            continue;
        }

        let dst_cfg_path = target_mc_dir.join(&file_plan.rel_path);
        let base_text = if dst_cfg_path.is_file() {
            fs::read_to_string(&dst_cfg_path).unwrap_or_default()
        } else if file_plan.rel_path.eq_ignore_ascii_case("options.txt") {
            seed_initial_options_txt(&target_mc_dir)
        } else {
            continue;
        };

        if let Some(patched) = patch_settings_content(file_plan.format, &base_text, &updates) {
            // Verification check: confirm patched text re-parses cleanly!
            if parse_settings_map(file_plan.format, &patched).is_none() {
                bail!(
                    "Verification failed: configuration patch produced invalid syntax in {}",
                    file_plan.rel_path
                );
            }
            if let Some(parent) = dst_cfg_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dst_cfg_path, patched)?;
            applied_settings_count += updates.len();
        }
    }

    // Synchronize Default-Configs (`options.txt` seeded + `modpack-update` sentinel handled cleanly)
    if target_mc_dir.join("options.txt").is_file() {
        let sentinel = target_mc_dir.join("config/modpack-update");
        if sentinel.is_file() {
            let _ = fs::remove_file(sentinel);
        }
    }

    // 6. Patch Prism / MultiMC `instance.cfg`
    let target_instance_cfg = staging_dir.join("instance.cfg");
    if target_instance_cfg.is_file() {
        let raw_icfg = fs::read_to_string(&target_instance_cfg)?;
        let patched_icfg = apply_launcher_patch_to_instance_cfg(
            &raw_icfg,
            &plan.new_instance_name,
            &plan.launcher_patch,
        )?;
        fs::write(&target_instance_cfg, patched_icfg)?;
    }

    // 7. Record `.upgradenh/receipt.json`
    fs::create_dir_all(staging_dir.join(".upgradenh"))?;

    let receipt = UpgradeReceipt {
        upgraded_at_utc: Timestamp::now().to_string(),
        new_instance_dir: final_dir.to_path_buf(),
        source_name: plan.source.name.clone(),
        target_version: plan.target.version_label(),
        migrated_worlds: selected_worlds
            .iter()
            .map(|w| w.folder_name.clone())
            .collect(),
        applied_settings_count,
        disabled_default_server_list,
        used_cow_reflinks: counters.reflinked,
        copied_files: counters.copied,
    };
    fs::write(
        staging_dir.join(".upgradenh/receipt.json"),
        serde_json::to_string_pretty(&receipt)?,
    )?;

    // 8. Atomic directory cutover on same volume
    check_cancelled(cancel)?;
    fs::rename(staging_dir, final_dir).with_context(|| {
        format!(
            "Failed atomic rename from {} to {}",
            staging_dir.display(),
            final_dir.display()
        )
    })?;

    on_event(CoreEvent::Completed {
        output_instance: final_dir.to_path_buf(),
    });
    Ok(receipt)
}

fn materialize_target_base(
    target: &TargetSource,
    staging_dir: &Path,
    cancel: &CancelToken,
    counters: &mut TransferCounters,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<()> {
    let ver = target.version_label();
    match target {
        TargetSource::LocalArchive { zip_path, .. } => {
            on_event(CoreEvent::Phase {
                title: format!("Unpacking GTNH {ver} archive..."),
            });
            extract_zip_to_instance_dir_with_progress(
                zip_path,
                staging_dir,
                cancel,
                |cur, total| {
                    on_event(CoreEvent::Progress {
                        current: cur,
                        total,
                        item: format!("Unpacking GTNH {ver} files ({cur}/{total})"),
                    });
                },
            )?;
        }
        TargetSource::ExistingInstance { root_dir, .. } => {
            on_event(CoreEvent::Phase {
                title: format!("Copying clean GTNH {ver} base instance..."),
            });
            copy_tree_with_progress(
                root_dir,
                staging_dir,
                &format!("GTNH {ver} base files"),
                cancel,
                counters,
                on_event,
            )?;
        }
        TargetSource::RemoteRelease {
            download_url,
            gtnh_version,
            java_variant,
        } => {
            let cached_zip = ensure_cached_release_zip(
                gtnh_version,
                *java_variant,
                download_url,
                cancel,
                on_event,
            )?;

            on_event(CoreEvent::Phase {
                title: format!("Unpacking GTNH {ver} archive..."),
            });
            extract_zip_to_instance_dir_with_progress(
                &cached_zip,
                staging_dir,
                cancel,
                |cur, total| {
                    on_event(CoreEvent::Progress {
                        current: cur,
                        total,
                        item: format!("Unpacking GTNH {ver} files ({cur}/{total})"),
                    });
                },
            )?;
        }
    }
    Ok(())
}

fn seed_initial_options_txt(target_mc_dir: &Path) -> String {
    let mut map = BTreeMap::new();
    for (k, v) in vanilla_1_7_10_defaults() {
        if !k.starts_with("key_") {
            map.insert(k, v);
        }
    }
    for rel in ["config/defaultoptions.txt", "config/defaultkeys.txt"] {
        if let Ok(s) = fs::read_to_string(target_mc_dir.join(rel)) {
            for (k, v) in OptionsTxtDoc::parse(&s).values() {
                map.insert(k, v);
            }
        }
    }
    let mut out = String::new();
    for (k, v) in map {
        out.push_str(&k);
        out.push(':');
        out.push_str(&v.short_display());
        out.push('\n');
    }
    out
}

fn copy_tree_with_progress(
    src: &Path,
    dst: &Path,
    label: &str,
    cancel: &CancelToken,
    counters: &mut TransferCounters,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<()> {
    copy_tree_filtered_with_progress(
        src,
        dst,
        &BTreeSet::new(),
        label,
        cancel,
        counters,
        on_event,
    )
}

fn copy_tree_filtered_with_progress(
    src: &Path,
    dst: &Path,
    excluded_world_names: &BTreeSet<String>,
    label: &str,
    cancel: &CancelToken,
    counters: &mut TransferCounters,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    let total_files = WalkDir::new(src)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .count()
        .max(1) as u64;
    let mut done_files = 0u64;

    for entry in WalkDir::new(src).follow_links(false).into_iter().flatten() {
        check_cancelled(cancel)?;
        let Ok(rel) = entry.path().strip_prefix(src) else {
            continue;
        };
        if !excluded_world_names.is_empty() {
            let hit_excluded = rel.components().any(|c| {
                let seg = c.as_os_str().to_string_lossy().to_ascii_lowercase();
                excluded_world_names.contains(&seg)
            });
            if hit_excluded {
                continue;
            }
        }
        let target_path = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target_path)?;
        } else if entry.file_type().is_file() {
            reflink_or_copy_single(entry.path(), &target_path, counters)?;
            done_files += 1;
            if done_files == 1 || done_files.is_multiple_of(32) || done_files >= total_files {
                let clamped = done_files.min(total_files);
                on_event(CoreEvent::Progress {
                    current: clamped,
                    total: total_files,
                    item: format!("Copying {label} ({clamped}/{total_files} files)"),
                });
            }
        }
    }
    Ok(())
}

fn reflink_or_copy_single(src: &Path, dst: &Path, counters: &mut TransferCounters) -> Result<()> {
    if reflink_or_copy(src, dst)? {
        counters.reflinked += 1;
    } else {
        counters.copied += 1;
    }
    Ok(())
}

fn find_case_insensitive_child(root: &Path, rel_path: &str) -> Option<PathBuf> {
    let direct = root.join(rel_path);
    if direct.exists() {
        return Some(direct);
    }
    let norm = normalize_rel_path(rel_path);
    let mut cur = root.to_path_buf();
    for seg in norm.split('/') {
        let entries = fs::read_dir(&cur).ok()?;
        let mut matched = None;
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(seg)
            {
                matched = Some(entry.path());
                break;
            }
        }
        cur = matched?;
    }
    Some(cur)
}

fn dir_size_bytes(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    WalkDir::new(path)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum()
}

fn minor_ver_num(ver: &str) -> Option<u32> {
    ver.split(['.', '-']).nth(1)?.parse().ok()
}

fn check_cancelled(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        bail!("Upgrade cancelled by user");
    }
    Ok(())
}

fn detect_disabled_default_server_list(
    source_mc_dir: &Path,
    user_old: &StateSnapshot,
) -> Option<DefaultServerListAction> {
    let mut disabled_jar_name: Option<String> = None;
    let mut has_active_jar = false;

    if let Ok(entries) = fs::read_dir(source_mc_dir.join("mods")) {
        for entry in entries.flatten() {
            if !entry.path().is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            let lower = fname.to_ascii_lowercase();
            if !lower.starts_with("defaultserverlist") {
                continue;
            }
            if lower.ends_with(".jar") {
                has_active_jar = true;
            } else if lower.ends_with(".jar.disabled")
                || lower.ends_with(".disabled")
                || lower.ends_with(".jar.dis")
            {
                disabled_jar_name = Some(fname);
            }
        }
    }

    if let Some(fname) = disabled_jar_name
        && !has_active_jar
    {
        return Some(DefaultServerListAction {
            reason: format!("Disabled in previous client ({fname})"),
            disable_in_target: true,
        });
    }

    if let Some(raw_cfg) = user_old.config("config/defaultserverlist.cfg") {
        let values = ForgeCfgDoc::parse(raw_cfg).values();
        let cfg_disabled = values.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("general.B:enabled")
                && v.short_display().trim().eq_ignore_ascii_case("false")
        });
        if cfg_disabled {
            return Some(DefaultServerListAction {
                reason: "Disabled in config/defaultserverlist.cfg (B:enabled=false)".into(),
                disable_in_target: true,
            });
        }
        if !has_active_jar && !user_old.mod_hashes.is_empty() {
            return Some(DefaultServerListAction {
                reason: "DefaultServerList JAR was removed from previous client's mods/ folder"
                    .into(),
                disable_in_target: true,
            });
        }
    }

    None
}

fn disable_default_server_list_in_mods(target_mods_dir: &Path) -> Result<bool> {
    let Ok(entries) = fs::read_dir(target_mods_dir) else {
        return Ok(false);
    };
    let mut disabled_any = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let lower = fname.to_ascii_lowercase();
        if !lower.starts_with("defaultserverlist") {
            continue;
        }
        if lower.ends_with(".jar.disabled") || lower.ends_with(".disabled") {
            disabled_any = true;
            continue;
        }
        if lower.ends_with(".jar") {
            let disabled_path = target_mods_dir.join(format!("{fname}.disabled"));
            if disabled_path.exists() {
                fs::remove_file(&path)?;
            } else {
                fs::rename(&path, &disabled_path)?;
            }
            disabled_any = true;
        }
    }
    Ok(disabled_any)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupItemKind {
    CachedReleaseZip,
    TempBaselineInstance,
    CachedBaselineBundle,
}

#[derive(Debug, Clone)]
pub struct CleanupItem {
    pub kind: CleanupItemKind,
    pub label: String,
    pub detail: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub selected: bool,
}

/// Discover cached release `.zip` archives, temporary baseline instances, and cached baselines.
///
/// Downloaded archives and temporary instances are selected for removal by default;
/// cached baselines are unselected by default.
pub fn discover_cleanup_items(instances_dir: Option<&Path>) -> Vec<CleanupItem> {
    let mut items = Vec::new();

    // 1. Cached downloaded GTNH release archives (default ON)
    let downloads_dir = local_downloads_cache_dir();
    if let Ok(entries) = fs::read_dir(&downloads_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            let lower = fname.to_ascii_lowercase();
            if !lower.ends_with(".zip") && !lower.ends_with(".zip.part") {
                continue;
            }
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let is_part = lower.ends_with(".zip.part");
            items.push(CleanupItem {
                kind: CleanupItemKind::CachedReleaseZip,
                label: fname,
                detail: if is_part {
                    "Incomplete download fragment".into()
                } else {
                    "Downloaded GTNH release archive — uncheck to keep for future runs".into()
                },
                path,
                size_bytes,
                selected: true,
            });
        }
    }

    // 2. Leftover temporary `UpgradeNH-Baseline-*` Prism instances (default ON)
    if let Some(inst_dir) = instances_dir
        && let Ok(entries) = fs::read_dir(inst_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("UpgradeNH-Baseline-") {
                continue;
            }
            let size_bytes = dir_size_bytes(&path);
            items.push(CleanupItem {
                kind: CleanupItemKind::TempBaselineInstance,
                label: name,
                detail: "Temporary Prism instance used for clean baseline capture".into(),
                path,
                size_bytes,
                selected: true,
            });
        }
    }

    // 3. Cached clean first-launch baseline bundles (default OFF)
    let baselines_dir = local_baseline_cache_dir();
    if baselines_dir.is_dir() {
        for entry in WalkDir::new(&baselines_dir)
            .min_depth(1)
            .max_depth(3)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_path_buf();
            let fname = entry.file_name().to_string_lossy().to_string();
            if !fname.ends_with(".bundle.zst") {
                continue;
            }
            let version = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".into());
            let variant = fname.trim_end_matches(".bundle.zst");
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            items.push(CleanupItem {
                kind: CleanupItemKind::CachedBaselineBundle,
                label: format!("GTNH {version} ({variant}) baseline"),
                detail: "Cached clean first-launch baseline — keep to skip baseline capture on future upgrades".into(),
                path,
                size_bytes,
                selected: false,
            });
        }
    }

    items.sort_by(|a, b| {
        cleanup_kind_rank(a.kind)
            .cmp(&cleanup_kind_rank(b.kind))
            .then_with(|| a.label.cmp(&b.label))
    });
    items
}

fn cleanup_kind_rank(kind: CleanupItemKind) -> u8 {
    match kind {
        CleanupItemKind::CachedReleaseZip => 0,
        CleanupItemKind::TempBaselineInstance => 1,
        CleanupItemKind::CachedBaselineBundle => 2,
    }
}

/// Remove all selected cleanup items and return `(removed_count, freed_bytes)`.
pub fn execute_cleanup_items(items: &[CleanupItem]) -> Result<(usize, u64)> {
    let mut removed = 0usize;
    let mut freed = 0u64;
    for item in items.iter().filter(|i| i.selected) {
        if !item.path.exists() {
            continue;
        }
        if item.path.is_dir() {
            fs::remove_dir_all(&item.path)
                .with_context(|| format!("Failed to delete directory {}", item.path.display()))?;
        } else {
            fs::remove_file(&item.path)
                .with_context(|| format!("Failed to delete file {}", item.path.display()))?;
            if item.kind == CleanupItemKind::CachedBaselineBundle
                && let Some(parent) = item.path.parent()
            {
                let _ = fs::remove_dir(parent);
            }
        }
        removed += 1;
        freed += item.size_bytes;
    }
    Ok((removed, freed))
}
