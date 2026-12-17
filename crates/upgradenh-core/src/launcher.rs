use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::parsers::forge_cfg::ForgeCfgDoc;
use crate::parsers::ini_props::IniPropsDoc;
use crate::plan::{InstanceMetadata, JavaVariant, LauncherConfigPatch, LauncherKind, SettingValue};
use crate::zip_io::SimpleZipReader;

/// Discovers standard & custom Prism Launcher / MultiMC instance directories across
/// Windows, macOS, and Linux (including Linux Flatpak and custom `InstanceDir` settings).
pub fn discover_launcher_instance_roots() -> Vec<(LauncherKind, PathBuf)> {
    let mut roots = Vec::new();
    let mut push_if_dir = |kind: LauncherKind, p: PathBuf| {
        if p.is_dir() && !roots.iter().any(|(_, existing)| existing == &p) {
            roots.push((kind, p));
        }
    };

    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir();
        let data = base.data_dir();

        // Standard PrismLauncher & MultiMC data dirs (Windows %APPDATA%, macOS Application Support, Linux XDG_DATA_HOME)
        check_launcher_root(
            LauncherKind::PrismLauncher,
            &data.join("PrismLauncher"),
            &mut push_if_dir,
        );
        check_launcher_root(
            LauncherKind::MultiMc,
            &data.join("MultiMC"),
            &mut push_if_dir,
        );
        check_launcher_root(
            LauncherKind::MultiMc,
            &data.join("multimc"),
            &mut push_if_dir,
        );

        // Linux Flatpak PrismLauncher
        let flatpak_prism =
            home.join(".var/app/org.prismlauncher.PrismLauncher/data/PrismLauncher");
        check_launcher_root(
            LauncherKind::PrismLauncher,
            &flatpak_prism,
            &mut push_if_dir,
        );

        // Windows Scoop PrismLauncher
        let scoop_prism = home.join("scoop/persist/prismlauncher");
        check_launcher_root(LauncherKind::PrismLauncher, &scoop_prism, &mut push_if_dir);
    }

    roots
}

fn check_launcher_root(
    kind: LauncherKind,
    launcher_dir: &Path,
    push_if_dir: &mut impl FnMut(LauncherKind, PathBuf),
) {
    for cfg_name in ["prismlauncher.cfg", "multimc.cfg"] {
        let cfg_path = launcher_dir.join(cfg_name);
        if let Ok(raw) = fs::read_to_string(&cfg_path) {
            let doc = IniPropsDoc::parse(&raw);
            if let Some(custom_dir) = doc.value_str("InstanceDir")
                && !custom_dir.is_empty()
            {
                let candidate = PathBuf::from(custom_dir);
                let resolved = if candidate.is_absolute() {
                    candidate
                } else {
                    launcher_dir.join(candidate)
                };
                push_if_dir(kind, resolved);
            }
        }
    }
    push_if_dir(kind, launcher_dir.join("instances"));
}

/// Scans all discovered launcher instance roots and returns ONLY verified GTNH instances
/// (filtering out non-GTNH modpacks such as 1.20.1 packs or unrelated 1.7.10 instances).
pub fn discover_instances() -> Vec<InstanceMetadata> {
    let mut found = Vec::new();
    for (kind, instances_root) in discover_launcher_instance_roots() {
        let Ok(entries) = fs::read_dir(&instances_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !path.is_dir() || name.starts_with('.') || name == "_LAUNCHER_TEMP" {
                continue;
            }
            if let Ok(mut meta) = inspect_instance_dir(&path)
                && is_gtnh_instance(&meta.minecraft_dir)
            {
                if meta.launcher == LauncherKind::PrismLauncher
                    || meta.launcher == LauncherKind::MultiMc
                {
                    meta.launcher = kind;
                }
                found.push(meta);
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Inspects an instance folder (either a Prism/MultiMC root containing `instance.cfg` + `minecraft/`/`.minecraft/`,
/// or a raw `.minecraft` directory directly).
pub fn inspect_instance_dir(path: &Path) -> Result<InstanceMetadata> {
    let path = dunce::simplified(path);
    if !path.is_dir() {
        bail!(
            "Instance path does not exist or is not a directory: {}",
            path.display()
        );
    }

    let instance_cfg_path = path.join("instance.cfg");
    let mmc_pack_path = path.join("mmc-pack.json");

    let (launcher, minecraft_dir, display_name) =
        if instance_cfg_path.is_file() || mmc_pack_path.is_file() {
            let mc_dir = resolve_minecraft_subdir(path);
            let cfg_raw = fs::read_to_string(&instance_cfg_path).unwrap_or_default();
            let cfg_doc = IniPropsDoc::parse(&cfg_raw);
            let name = cfg_doc
                .value_str("name")
                .or_else(|| cfg_doc.value_str("General.name"))
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "GTNH Instance".to_string())
                });
            let kind = if cfg_raw.contains("ManagedPack") || mmc_pack_path.is_file() {
                LauncherKind::PrismLauncher
            } else {
                LauncherKind::MultiMc
            };
            (kind, mc_dir, name)
        } else if path.join("mods").is_dir()
            || path.join("config").is_dir()
            || path.join("saves").is_dir()
        {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Minecraft Instance".to_string());
            (LauncherKind::RawMinecraft, path.to_path_buf(), name)
        } else {
            bail!(
                "Directory {} does not look like a Prism/MultiMC instance or .minecraft directory",
                path.display()
            );
        };

    let java_variant = detect_java_variant(path, &minecraft_dir);
    let gtnh_version = detect_gtnh_version(path, &minecraft_dir, &display_name);
    let has_local_baseline = path.join(".upgradenh/baseline.json").is_file()
        || minecraft_dir.join(".upgradenh/baseline.json").is_file();

    Ok(InstanceMetadata {
        name: display_name,
        root_dir: path.to_path_buf(),
        minecraft_dir,
        gtnh_version,
        java_variant,
        launcher,
        has_local_baseline,
    })
}

/// Resolves `minecraft/` (Windows & MultiMC templates) vs `.minecraft/` (common on Linux/macOS).
pub fn resolve_minecraft_subdir(instance_root: &Path) -> PathBuf {
    let dot_mc = instance_root.join(".minecraft");
    let plain_mc = instance_root.join("minecraft");
    if plain_mc.is_dir() {
        plain_mc
    } else if dot_mc.is_dir() {
        dot_mc
    } else {
        plain_mc
    }
}

pub fn check_instance_not_locked(instance_root: &Path) -> Result<()> {
    for lock_name in [
        "instance.lock",
        ".lock",
        "minecraft/session.lock",
        ".minecraft/session.lock",
    ] {
        let lock_path = instance_root.join(lock_name);
        if lock_path.exists()
            && lock_name.ends_with(".lock")
            && lock_name != "minecraft/session.lock"
            && lock_name != ".minecraft/session.lock"
        {
            bail!(
                "Instance appears to be running or locked ({}). Please close Minecraft and Prism Launcher before migrating.",
                lock_path.display()
            );
        }
    }
    Ok(())
}

pub fn detect_java_variant(instance_root: &Path, minecraft_dir: &Path) -> JavaVariant {
    // Check `mods/` for `lwjgl3ify`
    let mods_dir = minecraft_dir.join("mods");
    if let Ok(entries) = fs::read_dir(&mods_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if fname.contains("lwjgl3ify") {
                return JavaVariant::Java17To25;
            }
        }
    }

    // Check `mmc-pack.json` for `me.eigenraven.lwjgl3ify.*` component patches
    if let Ok(mmc_raw) = fs::read_to_string(instance_root.join("mmc-pack.json")) {
        let lower = mmc_raw.to_ascii_lowercase();
        if lower.contains("lwjgl3ify") {
            return JavaVariant::Java17To25;
        }
        if lower.contains("org.lwjgl") && !lower.contains("org.lwjgl3") {
            return JavaVariant::Java8;
        }
    }

    if mods_dir.is_dir()
        || minecraft_dir.join("options.txt").is_file()
        || instance_root.join("instance.cfg").is_file()
    {
        JavaVariant::Java8
    } else {
        JavaVariant::Unknown
    }
}

/// Determines whether a directory is a GregTech: New Horizons (GTNH) instance strictly via
/// GTNH config fingerprints (`DreamCoreMod.properties` / `GTNewHorizons/dreamcraft.cfg`)
/// or `GTNewHorizonsCoreMod` `mcmod.info` (`modid == "dreamcraft"`).
pub fn is_gtnh_instance(minecraft_dir: &Path) -> bool {
    minecraft_dir
        .join("config/DreamCoreMod.properties")
        .is_file()
        || minecraft_dir
            .join("config/GTNewHorizons/dreamcraft.cfg")
            .is_file()
        || detect_coremod_version_from_mods(&minecraft_dir.join("mods")).is_some()
}

pub fn contains_gtnh_keyword(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("gtnh")
        || lower.contains("gt new horizons")
        || lower.contains("gt_new_horizons")
        || lower.contains("gt-new-horizons")
        || lower.contains("gregtech new horizons")
        || lower.contains("gregtech: new horizons")
}

/// Discovers the exact GTNH version of an instance by cross-checking:
/// 1. `mods/GTNewHorizonsCoreMod-<ver>.jar` (both JAR `mcmod.info` metadata & filename)
/// 2. `config/DreamCoreMod.properties` (`displayedModpackVersion`, validated against CoreMod `savedVersion` / series)
/// 3. `config/GTNewHorizons/dreamcraft.cfg` (`S:ModPackVersion`, validated against CoreMod series)
/// 4. `config/txloader/load/mainmenu/version.txt` & `manifest.json`
fn matches_coremod_series(coremod_series: Option<&str>, candidate: &str) -> bool {
    match (coremod_series, major_minor_prefix(candidate)) {
        (Some(cm_mm), Some(cand_mm)) => cm_mm == cand_mm,
        _ => true,
    }
}

/// Detect the GTNH release version from a verified GTNH instance.
///
/// Checks `DreamCoreMod.properties`, `dreamcraft.cfg`, `GregTech.cfg`, `BetterQuesting`,
/// GTNH-named launcher metadata, and the CoreMod JAR version in priority order.
pub fn detect_gtnh_version(
    instance_root: &Path,
    minecraft_dir: &Path,
    display_name: &str,
) -> Option<String> {
    let coremod_ver = detect_coremod_version_from_mods(&minecraft_dir.join("mods"));
    let coremod_series = coremod_ver.as_deref().and_then(major_minor_prefix);

    // 1. `config/DreamCoreMod.properties` (stamped by DreamAssemblerXXL + verified by DreamCoreMod at runtime)
    if let Ok(raw) = fs::read_to_string(minecraft_dir.join("config/DreamCoreMod.properties")) {
        let doc = IniPropsDoc::parse(&raw);
        let saved_ok = match (&coremod_ver, doc.value_str("savedVersion")) {
            (Some(cm), Some(sv)) => {
                cm == sv || matches_coremod_series(coremod_series.as_deref(), sv)
            }
            _ => true,
        };
        if saved_ok
            && let Some(disp) = doc.value_str("displayedModpackVersion")
            && let Some(ver) = extract_gtnh_semver(disp)
            && matches_coremod_series(coremod_series.as_deref(), &ver)
        {
            return Some(ver);
        }
    }

    // 2. `config/GTNewHorizons/dreamcraft.cfg` (`S:ModPackVersion=2.9.2`)
    for rel in [
        "config/GTNewHorizons/dreamcraft.cfg",
        "config/dreamcraft.cfg",
    ] {
        if let Ok(raw) = fs::read_to_string(minecraft_dir.join(rel)) {
            let doc = ForgeCfgDoc::parse(&raw);
            for (k, val) in doc.values() {
                if k.to_ascii_lowercase().ends_with("modpackversion") {
                    let s = val.short_display();
                    let trimmed = s.trim().trim_matches('"');
                    if !trimmed.ends_with(".x")
                        && let Some(ver) = extract_gtnh_semver(trimmed)
                        && matches_coremod_series(coremod_series.as_deref(), &ver)
                    {
                        return Some(ver);
                    }
                }
            }
        }
    }

    // 3. `config/txloader/load/mainmenu/version.txt` or `manifest.json`
    if let Ok(raw) =
        fs::read_to_string(minecraft_dir.join("config/txloader/load/mainmenu/version.txt"))
        && let Some(ver) = extract_gtnh_semver(raw.trim())
        && matches_coremod_series(coremod_series.as_deref(), &ver)
    {
        return Some(ver);
    }

    if let Ok(raw) = fs::read_to_string(minecraft_dir.join("manifest.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(v) = val.get("version").and_then(|v| v.as_str())
        && let Some(ver) = extract_gtnh_semver(v)
        && matches_coremod_series(coremod_series.as_deref(), &ver)
    {
        return Some(ver);
    }

    // 4. `config/CustomMainMenu/mainmenu.json` (used in older GTNH releases)
    for rel in [
        "config/CustomMainMenu/mainmenu.json",
        "config/CustomMainMenu/mainmenu_light.json",
    ] {
        if let Ok(raw) = fs::read_to_string(minecraft_dir.join(rel))
            && contains_gtnh_keyword(&raw)
            && let Some(ver) = extract_gtnh_semver(&raw)
            && matches_coremod_series(coremod_series.as_deref(), &ver)
        {
            return Some(ver);
        }
    }

    // 5. Explicit GTNH-named `instance.cfg` `name` or folder name (NEVER arbitrary non-GTNH names!)
    if let Ok(raw) = fs::read_to_string(instance_root.join("instance.cfg")) {
        let doc = IniPropsDoc::parse(&raw);
        if let Some(name_val) = doc
            .value_str("name")
            .or_else(|| doc.value_str("General.name"))
            && contains_gtnh_keyword(name_val)
            && let Some(ver) = extract_gtnh_semver(name_val)
            && matches_coremod_series(coremod_series.as_deref(), &ver)
        {
            return Some(ver);
        }
    }

    let folder_name = instance_root
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    for candidate_label in [display_name, folder_name.as_ref()] {
        if contains_gtnh_keyword(candidate_label)
            && let Some(ver) = extract_gtnh_semver(candidate_label)
            && matches_coremod_series(coremod_series.as_deref(), &ver)
        {
            return Some(ver);
        }
    }

    // 6. Pure `mods/` fallback when `config/` is missing/wiped and folder is simply named "GTNH"
    if let Some(cm_ver) = coremod_ver {
        if let Some(mm) = major_minor_prefix(&cm_ver) {
            return Some(format!("{mm}.x (CoreMod {cm_ver})"));
        }
        return Some(format!("CoreMod {cm_ver}"));
    }

    None
}

/// Inspects `mods/GTNewHorizonsCoreMod-*.jar` (or `NewHorizonsCoreMod-*.jar`), reading `mcmod.info`
/// inside the JAR archive (`modid == "dreamcraft"`) to verify GTNH and extract the CoreMod build version.
pub fn detect_coremod_version_from_mods(mods_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(mods_dir).ok()?;
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        let lower = fname.to_ascii_lowercase();
        if (lower.contains("newhorizonscoremod") || lower.contains("dreamcraft"))
            && (lower.ends_with(".jar") || lower.ends_with(".jar.disabled"))
            && let Some(ver_from_jar) = read_mcmod_info_version(&entry.path())
        {
            return Some(ver_from_jar);
        }
    }
    None
}

fn read_mcmod_info_version(jar_path: &Path) -> Option<String> {
    let mut reader = SimpleZipReader::open(jar_path).ok()?;
    let meta = reader
        .entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("mcmod.info"))?
        .clone();
    let bytes = reader.read_entry_bytes(&meta).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let arr = json
        .as_array()
        .or_else(|| json.get("modList")?.as_array())?;
    for item in arr {
        let is_dreamcraft = item.get("modid").and_then(|m| m.as_str()) == Some("dreamcraft")
            || item
                .get("name")
                .and_then(|n| n.as_str())
                .is_some_and(contains_gtnh_keyword);
        if is_dreamcraft
            && let Some(v) = item.get("version").and_then(|v| v.as_str())
            && !v.is_empty()
            && !v.contains("${")
        {
            return Some(v.to_string());
        }
    }
    None
}

fn major_minor_prefix(ver: &str) -> Option<String> {
    let mut it = ver.split(['.', '-']);
    let major = it.next()?;
    let minor = it.next()?;
    if major.chars().all(|c| c.is_ascii_digit()) && minor.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{major}.{minor}"))
    } else {
        None
    }
}

pub fn extract_gtnh_semver(text: &str) -> Option<String> {
    // Matches GTNH version tokens like `2.7.4`, `2.8.0-beta-2`, `2.8.0-RC-1`, `2.6.1`,
    // stopping cleanly before filename suffixes like `_Java_17-25.zip`.
    let clean = text.strip_suffix(".zip").unwrap_or(text);
    let bytes = clean.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'2' && bytes.get(i + 1) == Some(&b'.') {
            if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
                continue;
            }
            let mut end = i + 2;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'.' || bytes[end] == b'-')
            {
                end += 1;
            }
            let candidate = clean[i..end].trim_end_matches(['.', '-']);
            let parts: Vec<&str> = candidate.split('.').collect();
            if parts.len() >= 2 && parts[1].chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

/// Computes a cross-platform, Java-version-safe `LauncherConfigPatch` from the user's old `instance.cfg`.
pub fn plan_launcher_patch(
    old_instance_root: &Path,
    target_variant: JavaVariant,
    obsolete_java8_prefixes: &[String],
) -> LauncherConfigPatch {
    let mut patch = LauncherConfigPatch::default();
    let Ok(old_raw) = fs::read_to_string(old_instance_root.join("instance.cfg")) else {
        return patch;
    };
    let old_doc = IniPropsDoc::parse(&old_raw);

    patch.min_mem_mb = old_doc
        .value_str("MinMemAlloc")
        .or_else(|| old_doc.value_str("General.MinMemAlloc"))
        .and_then(|v| v.parse().ok());
    patch.max_mem_mb = old_doc
        .value_str("MaxMemAlloc")
        .or_else(|| old_doc.value_str("General.MaxMemAlloc"))
        .and_then(|v| v.parse().ok());
    patch.icon_key = old_doc
        .value_str("iconKey")
        .or_else(|| old_doc.value_str("General.iconKey"))
        .filter(|k| *k != "default" && !k.is_empty())
        .map(ToString::to_string);
    patch.notes = old_doc
        .value_str("notes")
        .or_else(|| old_doc.value_str("General.notes"))
        .filter(|n| !n.is_empty())
        .map(ToString::to_string);

    // Validate host JavaPath portability & target major version compatibility
    let override_java = old_doc
        .value_str("OverrideJavaLocation")
        .or_else(|| old_doc.value_str("General.OverrideJavaLocation"))
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if override_java
        && let Some(java_path) = old_doc
            .value_str("JavaPath")
            .or_else(|| old_doc.value_str("General.JavaPath"))
        && !is_java_path_valid_for_host_and_target(Path::new(java_path), target_variant)
    {
        patch.reset_invalid_java_path = Some(java_path.to_string());
    }

    // Sanitize custom JvmArgs when moving to Java 17-25
    if let Some(jvm_args) = old_doc
        .value_str("JvmArgs")
        .or_else(|| old_doc.value_str("General.JvmArgs"))
        && !jvm_args.trim().is_empty()
    {
        if target_variant == JavaVariant::Java17To25 {
            let mut kept = Vec::new();
            for token in jvm_args.split_whitespace() {
                if obsolete_java8_prefixes.iter().any(|p| token.starts_with(p)) {
                    patch.stripped_java8_flags.push(token.to_string());
                } else if !token.starts_with("--add-opens")
                    && !token.starts_with("-XX:+UnlockExperimentalVMOptions")
                {
                    kept.push(token);
                }
            }
            if !kept.is_empty() {
                patch.carried_jvm_args = Some(kept.join(" "));
            }
        } else {
            patch.carried_jvm_args = Some(jvm_args.to_string());
        }
    }

    patch
}

fn is_java_path_valid_for_host_and_target(java_bin: &Path, target_variant: JavaVariant) -> bool {
    if !java_bin.is_file() {
        return false;
    }
    // Inspect `<jdk_root>/release` file if present (fast, no subprocess needed!)
    if let Some(jdk_root) = java_bin.parent().and_then(|p| p.parent()) {
        let release_file = jdk_root.join("release");
        if let Ok(raw) = fs::read_to_string(release_file) {
            for line in raw.lines() {
                if let Some(ver) = line.strip_prefix("JAVA_VERSION=") {
                    let ver = ver.trim_matches('"');
                    let is_java8 = ver.starts_with("1.8") || ver.starts_with("8.");
                    let major: u32 = ver.split('.').next().unwrap_or("0").parse().unwrap_or(0);
                    return match target_variant {
                        JavaVariant::Java8 => is_java8,
                        JavaVariant::Java17To25 => major >= 17,
                        JavaVariant::Unknown => true,
                    };
                }
            }
        }
    }
    true
}

fn instance_cfg_key(doc: &IniPropsDoc, has_general_sec: bool, name: &str) -> String {
    if has_general_sec && doc.value_str(&format!("General.{name}")).is_some() {
        format!("General.{name}")
    } else {
        name.to_string()
    }
}

/// Apply `LauncherConfigPatch` and the new instance display name onto target `instance.cfg`.
///
/// Keeps the target pack's required Java 17-25 `--add-opens` `JvmArgs` intact.
pub fn apply_launcher_patch_to_instance_cfg(
    target_instance_cfg_raw: &str,
    new_instance_name: &str,
    patch: &LauncherConfigPatch,
) -> Result<String> {
    let doc = IniPropsDoc::parse(target_instance_cfg_raw);
    let has_general_sec = target_instance_cfg_raw.contains("[General]");

    let mut updates = BTreeMap::new();
    updates.insert(
        instance_cfg_key(&doc, has_general_sec, "name"),
        SettingValue::Scalar(new_instance_name.to_string()),
    );

    if let Some(min_m) = patch.min_mem_mb {
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "OverrideMemory"),
            SettingValue::Scalar("true".to_string()),
        );
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "MinMemAlloc"),
            SettingValue::Scalar(min_m.to_string()),
        );
    }
    if let Some(max_m) = patch.max_mem_mb {
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "OverrideMemory"),
            SettingValue::Scalar("true".to_string()),
        );
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "MaxMemAlloc"),
            SettingValue::Scalar(max_m.to_string()),
        );
    }
    if let Some(ref icon) = patch.icon_key {
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "iconKey"),
            SettingValue::Scalar(icon.clone()),
        );
    }
    if patch.reset_invalid_java_path.is_some() {
        updates.insert(
            instance_cfg_key(&doc, has_general_sec, "OverrideJavaLocation"),
            SettingValue::Scalar("false".to_string()),
        );
    }

    // Preserve target pack's required JvmArgs (e.g., lwjgl3ify --add-opens), appending safe user extras if absent
    if let Some(ref extra_args) = patch.carried_jvm_args {
        let jvm_key = instance_cfg_key(&doc, has_general_sec, "JvmArgs");
        let existing_target_args = doc.value_str(&jvm_key).unwrap_or_default().to_string();
        let mut combined = existing_target_args.clone();
        for tok in extra_args.split_whitespace() {
            if !existing_target_args.contains(tok) {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(tok);
            }
        }
        updates.insert(jvm_key, SettingValue::Scalar(combined));
    }

    Ok(doc.patch(&updates))
}

pub fn cache_root_dir() -> Result<PathBuf> {
    if let Some(proj) = directories::ProjectDirs::from("org", "upgradenh", "UpgradeNH") {
        let dir = proj.cache_dir().to_path_buf();
        fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create cache dir {}", dir.display()))?;
        Ok(dir)
    } else {
        let fallback = std::env::temp_dir().join("upgradenh-cache");
        fs::create_dir_all(&fallback)?;
        Ok(fallback)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use tempfile::tempdir;

    use super::*;
    use crate::zip_io::SimpleZipWriter;

    #[test]
    fn rejects_non_gtnh_modpacks_like_reclamation() {
        let dir = tempdir().unwrap();
        let rec = dir.path().join("Reclamation.2.3.2");
        let mc = rec.join("minecraft");
        fs::create_dir_all(mc.join("mods")).unwrap();
        fs::write(rec.join("instance.cfg"), "name=Reclamation.2.3.2\n").unwrap();
        fs::write(
            rec.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"org.lwjgl3","version":"3.3.1"}]}"#,
        )
        .unwrap();
        fs::write(mc.join("mods/ars_nouveau-1.20.1-4.12.7.jar"), b"jar").unwrap();

        assert!(!is_gtnh_instance(&mc));
    }

    #[test]
    fn detects_gtnh_version_from_dreamcraft_and_mods_when_named_gtnh() {
        let dir = tempdir().unwrap();
        let inst = dir.path().join("GTNH");
        let mc = inst.join(".minecraft");
        fs::create_dir_all(mc.join("mods")).unwrap();
        fs::create_dir_all(mc.join("config/GTNewHorizons")).unwrap();
        fs::write(inst.join("instance.cfg"), "name=GTNH\n").unwrap();

        // Build realistic GTNewHorizonsCoreMod-2.9.106.jar with mcmod.info
        {
            let f = File::create(mc.join("mods/GTNewHorizonsCoreMod-2.9.106.jar")).unwrap();
            let mut zw = SimpleZipWriter::new(f);
            zw.add_file(
                "mcmod.info",
                br#"[{"modid":"dreamcraft","name":"GT: New Horizons","version":"2.9.106"}]"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }

        // Case A: Only `mods/` exists (`config/` wiped) -> falls back to CoreMod series from JAR
        assert!(is_gtnh_instance(&mc));
        assert_eq!(
            detect_gtnh_version(&inst, &mc, "GTNH").as_deref(),
            Some("2.9.x (CoreMod 2.9.106)")
        );

        // Case B: `config/GTNewHorizons/dreamcraft.cfg` / `DreamCoreMod.properties` present -> exact `2.9.2`!
        fs::write(
            mc.join("config/GTNewHorizons/dreamcraft.cfg"),
            "general {\n    S:ModPackVersion=2.9.2\n}\n",
        )
        .unwrap();
        assert_eq!(
            detect_gtnh_version(&inst, &mc, "GTNH").as_deref(),
            Some("2.9.2")
        );
    }
}
