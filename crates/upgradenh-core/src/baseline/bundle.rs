use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

use crate::parsers::options_txt::{self, OptionsTxtDoc};
use crate::plan::{JavaVariant, SettingValue};
use crate::release::StateSnapshot;

/// Current on-disk schema version for `.bundle.zst` baseline archives.
pub const BASELINE_SCHEMA_VERSION: u32 = 1;

/// Provenance metadata recorded alongside a captured baseline bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineMetadata {
    pub schema_version: u32,
    pub gtnh_version: String,
    pub java_variant: JavaVariant,
    pub source_zip_url: String,
    pub source_zip_sha256: String,
    pub upgradenh_version: String,
    pub captured_at_utc: String,
}

/// Complete baseline bundle for a `(gtnh_version, java_variant)` release.
///
/// Holds both the shipped archive snapshot (`Z_v`) and the clean post-first-launch
/// snapshot (`L_v`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineBundle {
    pub metadata: Option<BaselineMetadata>,
    pub shipped: StateSnapshot,
    pub first_launch: StateSnapshot,
}

/// Catalog stored as plain-Git `index.json` in `upgradenh-baselines`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineRepoIndex {
    pub schema_version: u32,
    pub updated_at_utc: String,
    pub versions: BTreeMap<String, BTreeMap<String, BaselineIndexRecord>>,
}

/// Metadata and download coordinates for a single `(gtnh_version, java_variant)` baseline bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineIndexRecord {
    pub gtnh_version: String,
    pub java_variant: JavaVariant,
    pub schema_version: u32,
    pub bundle_rel_path: String,
    #[serde(alias = "bundle_sha256")]
    pub lfs_sha256: String,
    pub size_bytes: u64,
    pub cdn_download_url: Option<String>,
    pub source_zip_sha256: String,
    pub captured_at_utc: String,
}

impl BaselineBundle {
    /// Synthesize the effective `options.txt` defaults for this release.
    ///
    /// Layers GTNH's `defaultoptions.txt` and `defaultkeys.txt` over built-in
    /// Minecraft 1.7.10 defaults.
    pub fn synthesize_default_options(&self) -> BTreeMap<String, SettingValue> {
        let mut defaults = options_txt::vanilla_1_7_10_defaults();

        for snapshot in [&self.shipped, &self.first_launch] {
            for rel_path in ["config/defaultoptions.txt", "config/defaultkeys.txt"] {
                let Some(raw) = snapshot.config(rel_path) else {
                    continue;
                };
                for (key, value) in OptionsTxtDoc::parse(raw).values() {
                    defaults.insert(key, value);
                }
            }
        }

        defaults
    }
}

/// Resolve the per-user directory storing cached clean first-launch baseline bundles.
pub fn local_baseline_cache_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("io.github", "upgradenh", "UpgradeNH") {
        return proj.cache_dir().join("baselines");
    }

    PathBuf::from(".upgradenh-cache/baselines")
}

/// Resolve the cache path for a `(gtnh_version, variant)` baseline bundle.
pub fn cached_bundle_path(gtnh_version: &str, variant: JavaVariant) -> PathBuf {
    let safe_version: String = gtnh_version
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();

    local_baseline_cache_dir()
        .join(safe_version)
        .join(format!("{}.bundle.zst", variant.as_slug()))
}

/// Load a locally cached clean first-launch baseline bundle if present and non-empty.
pub fn load_cached_baseline_bundle(
    gtnh_version: &str,
    variant: JavaVariant,
) -> Option<BaselineBundle> {
    let path = cached_bundle_path(gtnh_version, variant);
    if !path.is_file() {
        return None;
    }

    let bundle = read_bundle_zst(&path).ok()?;
    if bundle.first_launch.configs.is_empty() && bundle.shipped.configs.is_empty() {
        return None;
    }

    Some(bundle)
}

/// Save a clean first-launch baseline bundle into the local cache.
pub fn save_cached_baseline_bundle(
    gtnh_version: &str,
    variant: JavaVariant,
    bundle: &BaselineBundle,
) -> Result<PathBuf> {
    let path = cached_bundle_path(gtnh_version, variant);
    write_bundle_zst(&path, bundle)?;
    Ok(path)
}

/// Read a compressed `.bundle.zst` baseline archive from disk.
///
/// Accepts both Zstandard framing (when compiled with `zstd-bundle`) and gzip framing.
pub fn read_bundle_zst(path: &Path) -> Result<BaselineBundle> {
    let bytes = fs::read(path)
        .with_context(|| format!("Failed to open baseline bundle {}", path.display()))?;

    // Zstandard magic number: 0xFD2FB528 (little-endian).
    if bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        #[cfg(feature = "zstd-bundle")]
        {
            let mut decoder = zstd::stream::read::Decoder::new(&bytes[..])?;
            let mut json = String::new();
            decoder.read_to_string(&mut json)?;
            return Ok(serde_json::from_str(&json)?);
        }

        #[cfg(not(feature = "zstd-bundle"))]
        {
            anyhow::bail!("Bundle uses zstd framing; compile with default `zstd-bundle` feature");
        }
    }

    let mut decoder = GzDecoder::new(&bytes[..]);
    let mut json = String::new();
    decoder.read_to_string(&mut json)?;
    Ok(serde_json::from_str(&json)?)
}

/// Write a deterministic compressed `.bundle.zst` baseline archive to disk.
pub fn write_bundle_zst(path: &Path, bundle: &BaselineBundle) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_vec(bundle)?;
    let out_file = File::create(path)?;

    #[cfg(feature = "zstd-bundle")]
    {
        let mut encoder = zstd::stream::write::Encoder::new(out_file, 15)?;
        encoder.write_all(&payload)?;
        encoder.finish()?;
        Ok(())
    }

    #[cfg(not(feature = "zstd-bundle"))]
    {
        let mut encoder = flate2::write::GzEncoder::new(out_file, flate2::Compression::best());
        encoder.write_all(&payload)?;
        encoder.finish()?;
        Ok(())
    }
}
