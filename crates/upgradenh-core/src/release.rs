use crate::launcher::{contains_gtnh_keyword, extract_gtnh_semver};
use crate::merge::RulesEngine;
use crate::parsers::detect_config_format;
use crate::parsers::forge_cfg::ForgeCfgDoc;
use crate::parsers::ini_props::IniPropsDoc;
use crate::plan::{CancelToken, JavaVariant};
use crate::zip_io::{
    SimpleZipReader, ZipEntryMeta, decode_local_zip_entry, parse_central_directory,
    parse_eocd_from_tail,
};
use anyhow::{Context, Result, bail};
use ring::digest::{Context as DigestContext, SHA256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use walkdir::WalkDir;

pub const GTNH_VERSIONS_URL: &str = "https://downloads.gtnewhorizons.com/versions.json";
pub const GTNH_MMC_BASE_URL: &str = "https://downloads.gtnewhorizons.com/Multi_mc_downloads/";

/// Maximum gap (256 KiB) bridged when coalescing adjacent ZIP config entries into one HTTP `Range` request.
const RANGE_COALESCE_MAX_GAP_BYTES: u64 = 256 * 1024;
/// Maximum size (4 MiB) of a single coalesced HTTP `Range` batch.
const RANGE_COALESCE_MAX_BATCH_BYTES: u64 = 4 * 1024 * 1024;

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

    pub fn get_config(&self, rel_path: &str) -> Option<&str> {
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

/// Scans an extracted `.minecraft` / `minecraft` directory into a `StateSnapshot`,
/// pruning world region directories, backups, logs, and non-user quest/translation trees upfront.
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
                if lower.starts_with("saves/") && lower != "saves/nei" && !lower.starts_with("saves/nei/") {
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
            if let Some(disp) = doc.get_str("displayedModpackVersion") {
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
            if hash_mods
                && let Ok(bytes) = reader.read_entry_bytes(meta)
            {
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

        let (j8, j17) = default_mmc_zip_urls(ver);
        list.push(GtnhReleaseEntry {
            version: ver.clone(),
            channel,
            release_date,
            java8_zip_url: Some(j8),
            java17_25_zip_url: Some(j17),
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
    let j8 = format!("{GTNH_MMC_BASE_URL}GT_New_Horizons_{version}_Java_8.zip");
    // GTNH >= 2.9 names modern packages `Java_17-26.zip`; 2.7-2.8 used `Java_17-25.zip`
    let modern_suffix = if is_gtnh_2_9_or_newer(version) {
        "Java_17-26"
    } else {
        "Java_17-25"
    };
    let j17 = format!("{GTNH_MMC_BASE_URL}GT_New_Horizons_{version}_{modern_suffix}.zip");
    (j8, j17)
}

fn is_gtnh_2_9_or_newer(version: &str) -> bool {
    let mut parts = version.split(['.', '-']);
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    major > 2 || (major == 2 && minor >= 9)
}

#[derive(Debug)]
pub struct CoalescedZipBatch {
    pub start: u64,
    pub end_inclusive: u64,
    pub items: Vec<(String, ZipEntryMeta)>,
}

/// Filters Central Directory entries down to genuine user-relevant config files (skipping `DefaultQuests`,
/// `txloader`, `vendingmachine`, and mod JARs) and coalesces adjacent entries into 1-3 batched HTTP `Range` spans.
pub fn plan_coalesced_config_batches(
    entries: Vec<ZipEntryMeta>,
    total_size: u64,
    rules: &RulesEngine,
) -> Vec<CoalescedZipBatch> {
    if total_size == 0 {
        return Vec::new();
    }
    let mut relevant: Vec<(String, ZipEntryMeta)> = entries
        .into_iter()
        .filter_map(|item| {
            if item.is_dir || item.compressed_size >= 4 * 1024 * 1024 {
                return None;
            }
            let mc_rel = strip_archive_minecraft_prefix(&item.name);
            if rules.is_noise_file(&mc_rel) || detect_config_format(&mc_rel).is_none() {
                return None;
            }
            Some((mc_rel, item))
        })
        .collect();

    relevant.sort_by_key(|(_, m)| m.local_header_offset);

    let mut batches: Vec<CoalescedZipBatch> = Vec::new();
    for (mc_rel, item) in relevant {
        let item_start = item.local_header_offset;
        if item_start >= total_size {
            continue;
        }
        let header_allowance = 384 + item.name.len() as u64;
        let item_end = (item_start + header_allowance + item.compressed_size).min(total_size) - 1;

        if let Some(last) = batches.last_mut() {
            let gap = item_start.saturating_sub(last.end_inclusive + 1);
            let merged_end = last.end_inclusive.max(item_end);
            let merged_len = merged_end - last.start + 1;
            if gap <= RANGE_COALESCE_MAX_GAP_BYTES && merged_len <= RANGE_COALESCE_MAX_BATCH_BYTES
            {
                last.end_inclusive = merged_end;
                last.items.push((mc_rel, item));
                continue;
            }
        }

        batches.push(CoalescedZipBatch {
            start: item_start,
            end_inclusive: item_end,
            items: vec![(mc_rel, item)],
        });
    }
    batches
}

/// Extracts ONLY user-relevant config files (~350 KB across 1-3 coalesced HTTP `Range` requests)
/// from a remote GTNH `.zip` URL against the ZIP Central Directory, avoiding a 450 MB modpack download!
pub fn fetch_remote_zip_configs_via_range(url: &str) -> Result<StateSnapshot> {
    fetch_remote_zip_configs_via_range_with_progress(url, |_, _| {})
}

pub fn fetch_remote_zip_configs_via_range_with_progress(
    url: &str,
    mut on_batch: impl FnMut(usize, usize),
) -> Result<StateSnapshot> {
    #[cfg(feature = "http-ureq")]
    {
        let agent = build_fast_http_agent();
        let rules = RulesEngine::default();

        let tail_resp = agent
            .get(url)
            .header("Range", "bytes=-131072")
            .call()
            .with_context(|| format!("HTTP Range tail request failed for {url}"))?;

        let content_range = tail_resp
            .headers()
            .get("Content-Range")
            .and_then(|h| h.to_str().ok())
            .map(ToString::to_string);
        let total_size: u64 = content_range
            .as_deref()
            .and_then(|cr| cr.rsplit('/').next())
            .and_then(|s| s.parse().ok())
            .context("Server did not return Content-Range total length for ZIP Range read")?;

        let mut tail_buf = Vec::new();
        tail_resp
            .into_body()
            .into_reader()
            .read_to_end(&mut tail_buf)?;

        let (cd_offset, cd_size) = parse_eocd_from_tail(&tail_buf)
            .context("Could not find standard ZIP32 EOCD signature in archive tail")?;
        if cd_offset + cd_size > total_size {
            bail!("Invalid Central Directory bounds in remote ZIP");
        }

        let cd_range = format!("bytes={}-{}", cd_offset, cd_offset + cd_size - 1);
        let mut cd_buf = Vec::new();
        agent
            .get(url)
            .header("Range", &cd_range)
            .call()?
            .into_body()
            .into_reader()
            .read_to_end(&mut cd_buf)?;

        let entries = parse_central_directory(&cd_buf);
        let batches = plan_coalesced_config_batches(entries, total_size, &rules);
        let total_batches = batches.len();
        let mut snap = StateSnapshot::default();

        for (idx, batch) in batches.into_iter().enumerate() {
            on_batch(idx + 1, total_batches);
            let range_hdr = format!("bytes={}-{}", batch.start, batch.end_inclusive);
            let mut batch_buf = Vec::new();
            agent
                .get(url)
                .header("Range", &range_hdr)
                .call()?
                .into_body()
                .into_reader()
                .read_to_end(&mut batch_buf)?;

            for (mc_rel, item) in batch.items {
                let rel_offset = (item.local_header_offset - batch.start) as usize;
                if rel_offset >= batch_buf.len() {
                    continue;
                }
                let slice = &batch_buf[rel_offset..];
                if let Some(bytes) = decode_local_zip_entry(
                    slice,
                    item.compression_method,
                    item.compressed_size as usize,
                ) && let Ok(text) = String::from_utf8(bytes)
                {
                    snap.insert_config(&mc_rel, text);
                }
            }
        }

        Ok(snap)
    }
    #[cfg(not(feature = "http-ureq"))]
    {
        let _ = (
            url,
            &mut on_batch,
            parse_eocd_from_tail,
            parse_central_directory,
            decode_local_zip_entry,
        );
        let mut dummy = &[0u8][..];
        let mut v = Vec::new();
        let _ = dummy.read_to_end(&mut v);
        bail!("HTTP client disabled")
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip_io::SimpleZipWriter;
    use std::io::Cursor;

    #[test]
    fn coalesced_zip_range_batches_skip_quests_and_merge_nearby_configs() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = SimpleZipWriter::new(&mut buf);
            zw.add_file(
                "minecraft/config/GregTech/GregTech.cfg",
                b"pollution {\n    B:EnablePollution=true\n}\n",
            )
            .unwrap();
            zw.add_file(
                "minecraft/config/betterquesting/DefaultQuests/Quests/q1.json",
                b"{\"quest\": 1}",
            )
            .unwrap();
            // Insert >300 KB incompressible non-config mod payload to separate two config clusters
            let mut rng = 0x1234_5678_9ABC_DEF0u64;
            let big_mod: Vec<u8> = (0..350 * 1024)
                .map(|_| {
                    rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    (rng >> 32) as u8
                })
                .collect();
            zw.add_file("minecraft/mods/bigmod-1.0.jar", &big_mod)
                .unwrap();
            zw.add_file(
                "minecraft/serverutilities/serverutilities.cfg",
                b"world {\n    B:chunk_loading=false\n}\n",
            )
            .unwrap();
            zw.add_file(
                "minecraft/config/angelica-options.json",
                b"{\"quality\": {}}",
            )
            .unwrap();
            zw.finish().unwrap();
        }

        let archive = buf.into_inner();
        let total_size = archive.len() as u64;
        let (cd_off, cd_sz) = parse_eocd_from_tail(&archive).unwrap();
        let entries =
            parse_central_directory(&archive[cd_off as usize..(cd_off + cd_sz) as usize]);

        let rules = RulesEngine::default();
        let batches = plan_coalesced_config_batches(entries, total_size, &rules);

        // Expect 2 batches (1 before `bigmod-1.0.jar`, 1 coalescing the 2 configs after it), with `DefaultQuests` excluded!
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].items.len(), 1);
        assert_eq!(batches[1].items.len(), 2);

        let mut snap = StateSnapshot::default();
        for b in batches {
            let batch_slice = &archive[b.start as usize..=b.end_inclusive as usize];
            for (mc_rel, item) in b.items {
                let rel = (item.local_header_offset - b.start) as usize;
                let decoded = decode_local_zip_entry(
                    &batch_slice[rel..],
                    item.compression_method,
                    item.compressed_size as usize,
                )
                .unwrap();
                snap.insert_config(&mc_rel, String::from_utf8(decoded).unwrap());
            }
        }

        assert!(snap.get_config("config/GregTech/GregTech.cfg").is_some());
        assert!(snap.get_config("serverutilities/serverutilities.cfg").is_some());
        assert!(snap.get_config("config/angelica-options.json").is_some());
        assert!(
            snap.get_config("config/betterquesting/DefaultQuests/Quests/q1.json")
                .is_none()
        );
    }
}
