use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use ring::digest::{Context as DigestContext, SHA256};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::launcher::{contains_gtnh_keyword, extract_gtnh_semver};
use crate::merge::RulesEngine;
use crate::parsers::detect_config_format;
use crate::parsers::forge_cfg::ForgeCfgDoc;
use crate::parsers::ini_props::IniPropsDoc;
use crate::plan::{CancelToken, CoreEvent, JavaVariant};
use crate::zip_io::SimpleZipReader;

pub const GTNH_VERSIONS_URL: &str = "https://downloads.gtnewhorizons.com/versions.json";
pub const GTNH_MMC_BASE_URL: &str = "https://downloads.gtnewhorizons.com/Multi_mc_downloads/";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GtnhReleaseEntry {
    pub version: String,
    pub channel: String,
    pub release_date: Option<String>,
    pub java8_zip_url: Option<String>,
    pub java17_25_zip_url: Option<String>,
}

/// Snapshot of config text files and mod JAR SHA-256 hashes from either a `.zip` archive or disk folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub configs: BTreeMap<String, String>,
    pub canonical_paths: BTreeMap<String, String>,
    pub mod_hashes: BTreeMap<String, String>,
    pub shipped_packs: Vec<String>,
}

impl StateSnapshot {
    pub fn insert_config(&mut self, rel_path: &str, content: String) {
        let norm = normalize_rel_path(rel_path);
        let lower = norm.to_ascii_lowercase();
        self.canonical_paths.insert(lower.clone(), norm);
        self.configs.insert(lower, content);
    }

    /// The raw config text for `rel_path` (case-insensitive), if present.
    pub fn config(&self, rel_path: &str) -> Option<&str> {
        let lower = normalize_rel_path(rel_path).to_ascii_lowercase();
        self.configs.get(&lower).map(String::as_str)
    }

    pub fn canonical_path(&self, rel_path: &str) -> String {
        let norm = normalize_rel_path(rel_path);
        let lower = norm.to_ascii_lowercase();
        self.canonical_paths.get(&lower).cloned().unwrap_or(norm)
    }
}

pub fn normalize_rel_path(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches('/').to_string()
}

/// Scan an extracted `.minecraft` or `minecraft` directory into a `StateSnapshot`.
///
/// Prunes world region directories, backups, logs, and non-user quest/translation trees upfront.
pub fn snapshot_minecraft_dir(minecraft_dir: &Path, hash_mods: bool) -> Result<StateSnapshot> {
    let mut snap = StateSnapshot::default();
    if !minecraft_dir.is_dir() {
        return Ok(snap);
    }
    let rules = RulesEngine::default();

    let walker = WalkDir::new(minecraft_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            let Ok(rel) = entry.path().strip_prefix(minecraft_dir) else {
                return true;
            };
            let rel_str = normalize_rel_path(&rel.to_string_lossy());
            if rel_str.is_empty() {
                return true;
            }
            let lower = rel_str.to_ascii_lowercase();
            if entry.file_type().is_dir() {
                if lower == "backups"
                    || lower == "logs"
                    || lower == "crash-reports"
                    || lower == "screenshots"
                    || lower == "journeymap/data"
                    || lower == "config/betterquesting/defaultquests"
                    || lower == "config/txloader"
                    || lower == "config/vendingmachine"
                {
                    return false;
                }
                if lower.starts_with("saves/")
                    && lower != "saves/nei"
                    && !lower.starts_with("saves/nei/")
                {
                    return false;
                }
            }
            true
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(minecraft_dir) else {
            continue;
        };
        let rel_str = normalize_rel_path(&rel.to_string_lossy());
        let lower = rel_str.to_ascii_lowercase();

        if lower.starts_with("resourcepacks/") || lower.starts_with("shaderpacks/") {
            snap.shipped_packs.push(lower);
            continue;
        }

        if hash_mods && lower.starts_with("mods/") && lower.ends_with(".jar") {
            if let Ok(hash) = sha256_file(entry.path()) {
                let fname = entry.file_name().to_string_lossy().to_string();
                snap.mod_hashes.insert(fname, hash);
            }
            continue;
        }

        if rules.is_noise_file(&rel_str) {
            continue;
        }

        if detect_config_format(&rel_str).is_some()
            && let Ok(text) = fs::read_to_string(entry.path())
        {
            snap.insert_config(&rel_str, text);
        }
    }
    Ok(snap)
}

/// Inspects a local MultiMC/Prism GTNH `.zip` archive without extracting mod JARs to disk.
pub fn snapshot_local_zip(
    zip_path: &Path,
    hash_mods: bool,
) -> Result<(StateSnapshot, Option<String>, JavaVariant)> {
    let mut reader = SimpleZipReader::open(zip_path)?;
    let metas = reader.entries.clone();
    let rules = RulesEngine::default();

    let mut snap = StateSnapshot::default();
    let mut variant = JavaVariant::Java8;
    let mut zip_name_ver = zip_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| contains_gtnh_keyword(n))
        .and_then(|n| extract_gtnh_semver(&n));
    let mut stamped_pack_ver: Option<String> = None;
    let mut coremod_ver: Option<String> = None;

    for meta in &metas {
        if meta.is_dir {
            continue;
        }
        let raw_name = normalize_rel_path(&meta.name);
        let mc_rel = strip_archive_minecraft_prefix(&raw_name);
        let lower = mc_rel.to_ascii_lowercase();

        if raw_name.ends_with("instance.cfg") && zip_name_ver.is_none() {
            if let Ok(bytes) = reader.read_entry_bytes(meta) {
                let s = String::from_utf8_lossy(&bytes);
                if contains_gtnh_keyword(&s) {
                    zip_name_ver = extract_gtnh_semver(&s);
                }
            }
            continue;
        }
        if raw_name.ends_with("mmc-pack.json") {
            if let Ok(bytes) = reader.read_entry_bytes(meta) {
                let s = String::from_utf8_lossy(&bytes);
                if s.to_ascii_lowercase().contains("lwjgl3ify") {
                    variant = JavaVariant::Java17To25;
                }
            }
            continue;
        }

        if lower == "config/dreamcoremod.properties"
            && let Ok(bytes) = reader.read_entry_bytes(meta)
        {
            let s = String::from_utf8_lossy(&bytes);
            let doc = IniPropsDoc::parse(&s);
            if let Some(disp) = doc.value_str("displayedModpackVersion") {
                stamped_pack_ver = extract_gtnh_semver(disp);
            }
            continue;
        }

        if lower.starts_with("mods/") && lower.ends_with(".jar") {
            if lower.contains("lwjgl3ify") {
                variant = JavaVariant::Java17To25;
            }
            let fname = Path::new(&mc_rel)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let fl = fname.to_ascii_lowercase();
            if (fl.starts_with("gtnewhorizonscoremod-") || fl.starts_with("newhorizonscoremod-"))
                && let Some((_, v)) = fname[..fname.len() - 4].split_once('-')
            {
                coremod_ver = Some(v.to_string());
            }
            if hash_mods && let Ok(bytes) = reader.read_entry_bytes(meta) {
                let digest = ring::digest::digest(&SHA256, &bytes);
                snap.mod_hashes.insert(fname, hex::encode(digest.as_ref()));
            }
            continue;
        }

        if lower.starts_with("resourcepacks/") || lower.starts_with("shaderpacks/") {
            snap.shipped_packs.push(lower);
            continue;
        }

        if stamped_pack_ver.is_none()
            && lower == "config/gtnewhorizons/dreamcraft.cfg"
            && let Ok(bytes) = reader.read_entry_bytes(meta)
            && let Ok(text) = String::from_utf8(bytes)
        {
            let doc = ForgeCfgDoc::parse(&text);
            for (k, v) in doc.values() {
                if k.to_ascii_lowercase().ends_with("modpackversion") {
                    let s = v.short_display();
                    let trimmed = s.trim().trim_matches('"');
                    if !trimmed.ends_with(".x") {
                        stamped_pack_ver = extract_gtnh_semver(trimmed);
                    }
                }
            }
            if !rules.is_noise_file(&mc_rel) {
                snap.insert_config(&mc_rel, text);
            }
            continue;
        }

        if !rules.is_noise_file(&mc_rel)
            && detect_config_format(&mc_rel).is_some()
            && let Ok(bytes) = reader.read_entry_bytes(meta)
            && let Ok(text) = String::from_utf8(bytes)
        {
            snap.insert_config(&mc_rel, text);
        }
    }

    let detected_ver = stamped_pack_ver
        .or(zip_name_ver)
        .or_else(|| coremod_ver.map(|cm| format!("CoreMod {cm}")));

    Ok((snap, detected_ver, variant))
}

pub fn strip_archive_minecraft_prefix(entry_name: &str) -> String {
    let norm = normalize_rel_path(entry_name);
    for marker in ["minecraft/", ".minecraft/"] {
        if let Some(idx) = norm.find(marker) {
            return norm[idx + marker.len()..].to_string();
        }
    }
    norm
}

#[cfg(feature = "http-ureq")]
fn build_fast_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_resolve(Some(Duration::from_secs(6)))
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(45)))
        .build()
        .into()
}

/// Fetches the upstream GTNH `versions.json` catalog via `ureq` (`rustls` + `ring` + `platform-verifier`).
pub fn fetch_gtnh_versions_catalog() -> Result<Vec<GtnhReleaseEntry>> {
    #[cfg(feature = "http-ureq")]
    {
        let agent = build_fast_http_agent();
        let body: serde_json::Value = agent
            .get(GTNH_VERSIONS_URL)
            .call()
            .context("Failed to fetch GTNH versions.json")?
            .into_body()
            .read_json()
            .context("Failed to decode GTNH versions.json")?;
        parse_versions_catalog_json(&body)
    }
    #[cfg(not(feature = "http-ureq"))]
    {
        bail!("HTTP client disabled (compile with default `http-ureq` feature enabled)")
    }
}

pub fn download_url_to_file(url: &str, dest: &Path) -> Result<()> {
    download_url_to_file_with_progress(url, dest, &CancelToken::new(), |_, _| {})
}

pub fn download_url_to_file_with_progress(
    url: &str,
    dest: &Path,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    #[cfg(feature = "http-ureq")]
    {
        use std::io::Write;
        use std::time::Instant;

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_resolve(Some(Duration::from_secs(8)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .build()
            .into();
        let resp = agent
            .get(url)
            .call()
            .with_context(|| format!("Failed to download {url}"))?;
        let total_bytes: u64 = resp
            .headers()
            .get("Content-Length")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut reader = resp.into_body().into_reader();
        let mut out = File::create(dest)?;
        let mut buf = [0u8; 64 * 1024];
        let mut downloaded = 0u64;
        let mut last_emit = Instant::now();
        on_progress(0, total_bytes);

        loop {
            if cancel.is_cancelled() {
                bail!("Upgrade cancelled by user");
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            downloaded += n as u64;
            if last_emit.elapsed() >= Duration::from_millis(50) {
                on_progress(downloaded, total_bytes);
                last_emit = Instant::now();
            }
        }
        on_progress(downloaded, total_bytes.max(downloaded));
        Ok(())
    }
    #[cfg(not(feature = "http-ureq"))]
    {
        let _ = (url, dest, cancel, &mut on_progress, Duration::from_secs(1));
        bail!("HTTP client disabled (compile with default `http-ureq` feature enabled)")
    }
}

pub fn parse_versions_catalog_json(body: &serde_json::Value) -> Result<Vec<GtnhReleaseEntry>> {
    let map = body
        .get("versions")
        .and_then(|v| v.as_object())
        .or_else(|| body.as_object())
        .context("Unexpected versions.json structure")?;

    let mut list = Vec::new();
    for (ver, info) in map {
        let channel = info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Release")
            .to_string();
        let release_date = info
            .get("releaseDate")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let (fallback_j8, fallback_j17) = default_mmc_zip_urls(ver);
        let (java8_zip_url, java17_25_zip_url) =
            if let Some(mmc) = info.get("mmc").and_then(|v| v.as_object()) {
                let j8 = mmc
                    .get("java8Url")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string);
                let j17 = mmc
                    .get("java17_2XUrl")
                    .or_else(|| mmc.get("java17_25Url"))
                    .or_else(|| mmc.get("java17_21Url"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string);
                (j8, j17)
            } else {
                (Some(fallback_j8), Some(fallback_j17))
            };

        list.push(GtnhReleaseEntry {
            version: ver.clone(),
            channel,
            release_date,
            java8_zip_url,
            java17_25_zip_url,
        });
    }
    list.sort_by(|a, b| {
        b.release_date
            .cmp(&a.release_date)
            .then_with(|| b.version.cmp(&a.version))
    });
    Ok(list)
}

pub fn default_mmc_zip_urls(version: &str) -> (String, String) {
    let lower = version.to_ascii_lowercase();
    let is_prerelease = lower.contains("-beta") || lower.contains("-rc");
    let base = if is_prerelease {
        format!("{GTNH_MMC_BASE_URL}betas/")
    } else {
        GTNH_MMC_BASE_URL.to_string()
    };

    let j8 = format!("{base}GT_New_Horizons_{version}_Java_8.zip");
    let modern_suffix = modern_java_zip_suffix(version);
    let j17 = format!("{base}GT_New_Horizons_{version}_{modern_suffix}.zip");
    (j8, j17)
}

fn modern_java_zip_suffix(version: &str) -> &'static str {
    let mut parts = version.split(['.', '-']);
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);

    if major > 2 || (major == 2 && minor >= 9) {
        let lower = version.to_ascii_lowercase();
        if lower == "2.9.0-beta-1" || lower == "2.9.0-beta-2" {
            return "Java_17-25";
        }
        return "Java_17-26";
    }
    if major == 2 && minor == 8 {
        if version.eq_ignore_ascii_case("2.8.0-rc-1") {
            return "Java_17-24";
        }
        if version.to_ascii_lowercase().starts_with("2.8.0-beta") {
            return "Java_17-21";
        }
        return "Java_17-25";
    }
    if major == 2 && (5..=7).contains(&minor) {
        if version.eq_ignore_ascii_case("2.5.0-beta-1") {
            return "Java_17-20";
        }
        return "Java_17-21";
    }
    if major == 2 && minor == 4 {
        return "Java_17-20";
    }
    "Java_17-25"
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut ctx = DigestContext::new(&SHA256);
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex::encode(ctx.finish().as_ref()))
}

/// Resolve the per-user directory storing downloaded GTNH release `.zip` archives.
///
/// Cached archives are reused between baseline capture, upgrade execution, and
/// subsequent runs until the user chooses to remove them.
pub fn local_downloads_cache_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("io.github", "upgradenh", "UpgradeNH") {
        return proj.cache_dir().join("downloads");
    }
    PathBuf::from(".upgradenh-cache/downloads")
}

pub fn cached_release_zip_path(gtnh_version: &str, variant: JavaVariant) -> PathBuf {
    let safe_ver: String = gtnh_version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    local_downloads_cache_dir().join(format!(
        "GT_New_Horizons_{safe_ver}_{}.zip",
        variant.as_slug()
    ))
}

/// Ensure the GTNH release `.zip` for `(gtnh_version, variant)` is cached locally.
///
/// Reuses an existing valid archive or downloads atomically via a `.part` file.
pub fn ensure_cached_release_zip(
    gtnh_version: &str,
    variant: JavaVariant,
    download_url: &str,
    cancel: &CancelToken,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<PathBuf> {
    let cached_path = cached_release_zip_path(gtnh_version, variant);
    if cached_path.is_file() && SimpleZipReader::open(&cached_path).is_ok() {
        on_event(CoreEvent::Phase {
            title: format!("Using cached GTNH {gtnh_version} release archive"),
        });
        return Ok(cached_path);
    }

    if let Some(parent) = cached_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part_path = cached_path.with_extension("zip.part");
    on_event(CoreEvent::Phase {
        title: format!("Downloading GTNH {gtnh_version} release archive..."),
    });
    let res = download_url_to_file_with_progress(download_url, &part_path, cancel, |cur, total| {
        let cur_mb = cur as f64 / (1024.0 * 1024.0);
        let item = if total > 0 {
            let tot_mb = total as f64 / (1024.0 * 1024.0);
            format!("Downloading GTNH {gtnh_version} ({cur_mb:.1} / {tot_mb:.1} MB)")
        } else {
            format!("Downloading GTNH {gtnh_version} ({cur_mb:.1} MB)")
        };
        on_event(CoreEvent::Progress {
            current: cur,
            total,
            item,
        });
    });

    if let Err(e) = res {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }
    if cached_path.exists() {
        let _ = fs::remove_file(&cached_path);
    }
    fs::rename(&part_path, &cached_path)?;
    Ok(cached_path)
}
