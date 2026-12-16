use crate::baseline::{
    BaselineBundle, load_local_instance_baseline, read_bundle_zst, save_local_instance_baseline,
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
    BackupsPolicy, BaselineProvenance, CancelToken, CoreEvent, CustomModAssessment,
    DataActionKind, DataTransferAction, DefaultServerListAction, JavaVariant, LauncherKind,
    SettingValue, TargetSource, UpgradePlan, UpgradeReceipt, UpgradeWarning,
    WorldMigrationSelection,
};
use crate::release::{
    StateSnapshot, download_url_to_file_with_progress,
    fetch_remote_zip_configs_via_range_with_progress, normalize_rel_path, sha256_file,
    snapshot_local_zip, snapshot_minecraft_dir,
};
use crate::zip_io::extract_zip_to_instance_dir_with_progress;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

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
    let old_local_snapshot = load_local_instance_baseline(&source.root_dir, &source.minecraft_dir);

    on_event(CoreEvent::Phase {
        title: "Resolving old & target configuration baselines".into(),
    });
    let (old_bundle, old_desc) = resolve_old_baseline(&source.gtnh_version, opts)?;
    let (new_bundle, new_desc) = resolve_new_baseline(&target, opts, &mut on_event)?;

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
            && m2 > m1 + 1 {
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
    let custom_mods = assess_custom_mods(&user_old, &old_bundle, &new_bundle, target_variant, &rules);
    let default_server_list =
        detect_disabled_default_server_list(&source.minecraft_dir, &user_old);

    // Sanitize launcher `instance.cfg`
    let launcher_patch =
        plan_launcher_patch(&source.root_dir, target_variant, &rules.obsolete_java8_jvm_prefixes);

    // Compute 4-way smart settings diff
    on_event(CoreEvent::Phase {
        title: "Computing 4-way semantic settings diff".into(),
    });
    let (setting_diffs, unchanged_mod_count) = compute_smart_settings_plan(&MergeInputs {
        rules: &rules,
        old_bundle: &old_bundle,
        old_local_snapshot: old_local_snapshot.as_ref(),
        user_old: &user_old,
        new_bundle: &new_bundle,
        source_variant: source.java_variant,
        target_variant,
    });

    let default_name = opts.new_instance_name.clone().unwrap_or_else(|| {
        format!("GTNH-{}", target.version_label())
    });
    let output_parent_dir = opts.output_parent_dir.clone().unwrap_or_else(|| {
        source
            .root_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });

    Ok(UpgradePlan {
        new_instance_name: default_name,
        output_parent_dir,
        source,
        target,
        baseline_quality: BaselineProvenance {
            old_source_description: if old_local_snapshot.is_some() {
                format!("{old_desc} + local .upgradenh/baseline.json (100% exact)")
            } else {
                old_desc
            },
            new_source_description: new_desc,
            unchanged_mod_count,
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
    _source_ver: &Option<String>,
    opts: &PlanOptions,
) -> Result<(BaselineBundle, String)> {
    if let Some(ref bundle_path) = opts.old_baseline_bundle_path {
        let b = read_bundle_zst(bundle_path)?;
        return Ok((b, format!("Bundle {}", bundle_path.display())));
    }
    if let Some(ref zip_path) = opts.old_release_zip_path {
        let (shipped, _, _) = snapshot_local_zip(zip_path, true)?;
        return Ok((
            BaselineBundle {
                metadata: None,
                shipped,
                first_launch: StateSnapshot::default(),
            },
            format!("Archive {}", zip_path.display()),
        ));
    }
    Ok((
        BaselineBundle::default(),
        "No external V1 archive supplied (using Default-Configs & Unchanged-Mod Invariant)".into(),
    ))
}

fn resolve_new_baseline(
    target: &TargetSource,
    opts: &PlanOptions,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<(BaselineBundle, String)> {
    if let Some(ref bundle_path) = opts.new_baseline_bundle_path {
        let b = read_bundle_zst(bundle_path)?;
        return Ok((b, format!("Bundle {}", bundle_path.display())));
    }
    match target {
        TargetSource::LocalArchive { zip_path, .. } => {
            let (shipped, _, _) = snapshot_local_zip(zip_path, true)?;
            Ok((
                BaselineBundle {
                    metadata: None,
                    shipped,
                    first_launch: StateSnapshot::default(),
                },
                format!("Target ZIP {}", zip_path.display()),
            ))
        }
        TargetSource::ExistingInstance {
            root_dir,
            has_launched,
            ..
        } => {
            let mc_dir = resolve_minecraft_subdir(root_dir);
            let snap = snapshot_minecraft_dir(&mc_dir, true)?;
            let bundle = if *has_launched {
                BaselineBundle {
                    metadata: None,
                    shipped: snap.clone(),
                    first_launch: snap,
                }
            } else {
                BaselineBundle {
                    metadata: None,
                    shipped: snap,
                    first_launch: StateSnapshot::default(),
                }
            };
            Ok((bundle, format!("Existing V2 instance {}", root_dir.display())))
        }
        TargetSource::RemoteRelease {
            download_url,
            gtnh_version,
            ..
        } => {
            on_event(CoreEvent::Phase {
                title: format!("Fetching GTNH {gtnh_version} config baseline via HTTP Range..."),
            });
            let ver_label = gtnh_version.clone();
            let shipped = fetch_remote_zip_configs_via_range_with_progress(
                download_url,
                |cur, total| {
                    on_event(CoreEvent::Phase {
                        title: format!(
                            "Fetching GTNH {ver_label} config baseline (chunk {cur}/{total})..."
                        ),
                    });
                },
            )
            .unwrap_or_default();
            Ok((
                BaselineBundle {
                    metadata: None,
                    shipped,
                    first_launch: StateSnapshot::default(),
                },
                format!("Remote HTTP Range ZIP ({gtnh_version})"),
            ))
        }
    }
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

    let z1_hashes: BTreeSet<&String> = old_bundle.shipped.mod_hashes.values().collect();
    let z1_names: BTreeSet<String> = old_bundle
        .shipped
        .mod_hashes
        .keys()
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
        Utc::now().timestamp_millis()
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

    // Snapshot clean V2 config baseline BEFORE applying user settings so future V2 -> V3 upgrades have 100% exact B2!
    let clean_target_baseline = snapshot_minecraft_dir(&target_mc_dir, false)?;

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
            let src_world = plan.source.minecraft_dir.join("saves").join(&world.folder_name);
            let dst_world = target_mc_dir.join("saves").join(&world.folder_name);
            if src_world.is_dir() {
                copy_tree_with_progress(&src_world, &dst_world, &label, cancel, &mut counters, on_event)?;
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
        let src_mod = plan.source.minecraft_dir.join("mods").join(&custom.file_name);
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

    // 7. Record `.upgradenh/baseline.json` and `.upgradenh/receipt.json`
    save_local_instance_baseline(staging_dir, &clean_target_baseline)?;

    let receipt = UpgradeReceipt {
        upgraded_at_utc: Utc::now().to_rfc3339(),
        new_instance_dir: final_dir.to_path_buf(),
        source_name: plan.source.name.clone(),
        target_version: plan.target.version_label(),
        migrated_worlds: selected_worlds.iter().map(|w| w.folder_name.clone()).collect(),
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
        TargetSource::RemoteRelease { download_url, .. } => {
            let tmp_zip = staging_dir.join(".download.zip");
            on_event(CoreEvent::Phase {
                title: format!("Downloading GTNH {ver} release archive..."),
            });
            download_url_to_file_with_progress(download_url, &tmp_zip, cancel, |cur, total| {
                let cur_mb = cur as f64 / (1024.0 * 1024.0);
                let item = if total > 0 {
                    let tot_mb = total as f64 / (1024.0 * 1024.0);
                    format!("Downloading GTNH {ver} ({cur_mb:.1} / {tot_mb:.1} MB)")
                } else {
                    format!("Downloading GTNH {ver} ({cur_mb:.1} MB)")
                };
                on_event(CoreEvent::Progress {
                    current: cur,
                    total,
                    item,
                });
            })?;

            on_event(CoreEvent::Phase {
                title: format!("Unpacking GTNH {ver} archive..."),
            });
            extract_zip_to_instance_dir_with_progress(
                &tmp_zip,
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
            let _ = fs::remove_file(&tmp_zip);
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

fn reflink_or_copy_single(
    src: &Path,
    dst: &Path,
    counters: &mut TransferCounters,
) -> Result<()> {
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
            if entry.file_name().to_string_lossy().eq_ignore_ascii_case(seg) {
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

    if let Some(raw_cfg) = user_old.get_config("config/defaultserverlist.cfg") {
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

/// Records a clean post-first-launch `.upgradenh/baseline.json` snapshot for an existing instance (`upgradenh snapshot`).
pub fn record_clean_instance_snapshot(instance_dir: &Path) -> Result<usize> {
    let meta = inspect_instance_dir(instance_dir)?;
    let snap = snapshot_minecraft_dir(&meta.minecraft_dir, true)?;
    let count = snap.configs.len();
    save_local_instance_baseline(&meta.root_dir, &snap)?;
    let _ = sha256_file;
    Ok(count)
}
