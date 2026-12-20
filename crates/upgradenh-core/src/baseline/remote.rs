use std::path::PathBuf;
use std::{env, fs};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use crate::baseline::{
    BASELINE_SCHEMA_VERSION, BaselineRepoIndex, cached_bundle_path, read_bundle_zst,
};
use crate::plan::{CancelToken, CoreEvent, JavaVariant};
use crate::release;

/// Default `index.json` manifest URL on the `baselines-cdn` Release in `upgradenh-baselines`.
pub const DEFAULT_BASELINES_INDEX_URL: &str =
    "https://github.com/konkers/upgradenh-baselines/releases/download/baselines-cdn/index.json";

/// Default GitHub Release asset base URL in `upgradenh-baselines`.
pub const DEFAULT_BASELINES_CDN_BASE_URL: &str =
    "https://github.com/konkers/upgradenh-baselines/releases/download/baselines-cdn";

/// Fetch and parse the remote `upgradenh-baselines` `index.json` catalog.
///
/// Honors `UPGRADENH_BASELINES_INDEX_URL` when set so tests and mirrors can override
/// the upstream catalog endpoint.
pub fn fetch_remote_baseline_index(explicit_url: Option<&str>) -> Result<BaselineRepoIndex> {
    let env_override = env::var("UPGRADENH_BASELINES_INDEX_URL")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let index_url = explicit_url
        .or(env_override.as_deref())
        .unwrap_or(DEFAULT_BASELINES_INDEX_URL);

    let temp_path = env::temp_dir().join(format!(
        "upgradenh-baseline-index-{}-{}.json",
        std::process::id(),
        Timestamp::now().as_nanosecond()
    ));
    let mut download_result =
        fetch_url_or_local_file(index_url, &temp_path, &CancelToken::new(), |_, _| {});
    if download_result.is_err() && !index_url.starts_with("file://") {
        // Mask the brief sub-second `--clobber` replacement window on GitHub Releases.
        std::thread::sleep(std::time::Duration::from_millis(600));
        download_result =
            fetch_url_or_local_file(index_url, &temp_path, &CancelToken::new(), |_, _| {});
    }
    if let Err(err) = download_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err).with_context(|| format!("Failed to fetch baseline index {index_url}"));
    }

    let raw = fs::read_to_string(&temp_path);
    let _ = fs::remove_file(&temp_path);
    let raw = raw.context("Failed to read downloaded baseline index")?;
    serde_json::from_str(&raw).context("Failed to decode remote baseline index.json")
}

/// Download, verify, and cache a precomputed baseline bundle from `upgradenh-baselines`
/// when available at the current schema version.
///
/// Returns `Ok(Some(cache_path))` when a matching remote bundle was downloaded and verified,
/// or `Ok(None)` when the requested `(gtnh_version, variant)` is not published in `index.json`.
pub fn fetch_and_cache_remote_baseline(
    gtnh_version: &str,
    variant: JavaVariant,
    cancel: &CancelToken,
    mut on_event: impl FnMut(CoreEvent),
) -> Result<Option<PathBuf>> {
    on_event(CoreEvent::Phase {
        title: format!("Checking upgradenh-baselines for GTNH {gtnh_version}..."),
    });
    let index = fetch_remote_baseline_index(None)?;
    fetch_from_index(&index, gtnh_version, variant, cancel, &mut on_event)
}

/// Download, verify, and cache a baseline bundle using an already-fetched `BaselineRepoIndex`.
pub fn fetch_from_index(
    index: &BaselineRepoIndex,
    gtnh_version: &str,
    variant: JavaVariant,
    cancel: &CancelToken,
    on_event: &mut impl FnMut(CoreEvent),
) -> Result<Option<PathBuf>> {
    let slug = variant.as_slug();
    let Some(record) = index
        .versions
        .get(gtnh_version)
        .and_then(|by_variant| by_variant.get(slug))
    else {
        return Ok(None);
    };

    if record.schema_version < BASELINE_SCHEMA_VERSION {
        return Ok(None);
    }

    let download_url = record.cdn_download_url.clone().unwrap_or_else(|| {
        format!("{DEFAULT_BASELINES_CDN_BASE_URL}/gtnh-{gtnh_version}-{slug}.bundle.zst")
    });

    let dest = cached_bundle_path(gtnh_version, variant);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part_path = dest.with_extension("bundle.zst.part");

    on_event(CoreEvent::Phase {
        title: format!("Downloading GTNH {gtnh_version} ({slug}) baseline..."),
    });

    let dl_res = fetch_url_or_local_file(&download_url, &part_path, cancel, |cur, tot| {
        let cur_kb = cur / 1024;
        let detail = if tot > 0 {
            format!(
                "Downloading GTNH {gtnh_version} baseline ({cur_kb} / {} KB)",
                tot / 1024
            )
        } else {
            format!("Downloading GTNH {gtnh_version} baseline ({cur_kb} KB)")
        };
        on_event(CoreEvent::Progress {
            current: cur,
            total: tot,
            item: detail,
        });
    });

    if let Err(err) = dl_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if !record.lfs_sha256.is_empty() {
        let actual_sha = release::sha256_file(&part_path)?;
        if !actual_sha.eq_ignore_ascii_case(&record.lfs_sha256) {
            let _ = fs::remove_file(&part_path);
            bail!(
                "SHA-256 mismatch for downloaded GTNH {gtnh_version} ({slug}) baseline: expected {}, got {actual_sha}",
                record.lfs_sha256
            );
        }
    }

    let bundle = match read_bundle_zst(&part_path) {
        Ok(b) => b,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err).context("Downloaded baseline bundle failed archive verification");
        }
    };
    if bundle.shipped.configs.is_empty() && bundle.first_launch.configs.is_empty() {
        let _ = fs::remove_file(&part_path);
        bail!("Downloaded GTNH {gtnh_version} ({slug}) baseline bundle is empty");
    }

    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    fs::rename(&part_path, &dest)?;
    Ok(Some(dest))
}

fn fetch_url_or_local_file(
    url: &str,
    dest: &std::path::Path,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    if let Some(local_path) = url.strip_prefix("file://") {
        let bytes = fs::metadata(local_path)
            .with_context(|| format!("Failed to stat local file {local_path}"))?
            .len();
        on_progress(0, bytes);
        fs::copy(local_path, dest)
            .with_context(|| format!("Failed to copy local file {local_path}"))?;
        on_progress(bytes, bytes);
        return Ok(());
    }
    release::download_url_to_file_with_progress(url, dest, cancel, on_progress)
}
