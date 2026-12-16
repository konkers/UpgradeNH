pub mod pipeline;

use crate::parsers::options_txt::{OptionsTxtDoc, vanilla_1_7_10_defaults};
use crate::plan::{JavaVariant, SettingValue};
use crate::release::StateSnapshot;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

pub const BASELINE_SCHEMA_VERSION: u32 = 1;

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

/// Complete baseline bundle for a specific `(gtnh_version, java_variant)` release,
/// containing both `$Z_v$` (shipped in `.zip`) and `$L_v$` (clean post-first-launch).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineBundle {
    pub metadata: Option<BaselineMetadata>,
    pub shipped: StateSnapshot,
    pub first_launch: StateSnapshot,
}

impl BaselineBundle {
    /// Synthesizes `Default-Configs` baseline for `options.txt` using explicit right-hand map overrides:
    /// `vanilla_1_7_10_defaults().with_overrides(defaultoptions.txt).with_overrides(defaultkeys.txt)`
    pub fn synthesized_default_options(&self) -> BTreeMap<String, SettingValue> {
        let mut map = vanilla_1_7_10_defaults();
        for source_snap in [&self.shipped, &self.first_launch] {
            for rel in ["config/defaultoptions.txt", "config/defaultkeys.txt"] {
                if let Some(raw) = source_snap.get_config(rel) {
                    for (k, v) in OptionsTxtDoc::parse(raw).values() {
                        map.insert(k, v);
                    }
                }
            }
        }
        map
    }
}

/// Loads `.upgradenh/baseline.json` stored locally inside an instance if previously created/snapshotted.
pub fn load_local_instance_baseline(
    instance_root: &Path,
    minecraft_dir: &Path,
) -> Option<StateSnapshot> {
    for candidate in [
        instance_root.join(".upgradenh/baseline.json"),
        minecraft_dir.join(".upgradenh/baseline.json"),
    ] {
        if let Ok(raw) = fs::read_to_string(&candidate)
            && let Ok(snap) = serde_json::from_str::<StateSnapshot>(&raw) {
                return Some(snap);
            }
    }
    None
}

pub fn save_local_instance_baseline(instance_root: &Path, snap: &StateSnapshot) -> Result<()> {
    let dir = instance_root.join(".upgradenh");
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(snap)?;
    fs::write(dir.join("baseline.json"), json)?;
    Ok(())
}

/// Reads a deterministic `.bundle.zst` archive produced by `upgradenh baseline capture`
/// (supports `zstd`-compressed framing when `zstd-bundle` is enabled and gzip/zlib framing transparently).
pub fn read_bundle_zst(path: &Path) -> Result<BaselineBundle> {
    let bytes = fs::read(path)
        .with_context(|| format!("Failed to open baseline bundle {}", path.display()))?;

    // Zstandard magic number: 0xFD2FB528 (little-endian: [0x28, 0xB5, 0x2F, 0xFD])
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

    let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
    let mut json = String::new();
    decoder.read_to_string(&mut json)?;
    Ok(serde_json::from_str(&json)?)
}

/// Writes a deterministic compressed `.bundle.zst` (`BTreeMap`-sorted JSON compressed with `zstd` level 15,
/// or deterministic `flate2` gzip when compiled without `zstd-bundle`).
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
