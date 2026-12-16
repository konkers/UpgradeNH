use crate::baseline::{
    BASELINE_SCHEMA_VERSION, BaselineBundle, BaselineMetadata, read_bundle_zst, write_bundle_zst,
};
use crate::launcher::resolve_minecraft_subdir;
use crate::plan::JavaVariant;
use crate::release::{
    GtnhReleaseEntry, StateSnapshot, download_url_to_file, sha256_file, snapshot_local_zip,
    snapshot_minecraft_dir,
};
use crate::zip_io::extract_zip_to_instance_dir;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineRepoIndex {
    pub schema_version: u32,
    pub updated_at_utc: String,
    pub versions: BTreeMap<String, BTreeMap<String, BaselineIndexRecord>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineIndexRecord {
    pub gtnh_version: String,
    pub java_variant: JavaVariant,
    pub schema_version: u32,
    pub bundle_rel_path: String,
    pub lfs_sha256: String,
    pub size_bytes: u64,
    pub cdn_download_url: Option<String>,
    pub source_zip_sha256: String,
    pub captured_at_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncMatrixJob {
    pub version: String,
    pub variant: String,
    pub java_major: u32,
    pub zip_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncMatrixOutput {
    pub include: Vec<SyncMatrixJob>,
}

pub fn compute_sync_plan(
    upstream: &[GtnhReleaseEntry],
    existing_index: &BaselineRepoIndex,
    max_jobs: usize,
    target_version_filter: Option<&str>,
    force_resync: bool,
) -> SyncMatrixOutput {
    let mut jobs = Vec::new();

    for rel in upstream {
        if let Some(target) = target_version_filter {
            if rel.version != target {
                continue;
            }
        } else if !is_supported_gtnh_version(&rel.version) {
            continue;
        }

        let candidates = [
            (JavaVariant::Java8, 8u32, rel.java8_zip_url.as_deref()),
            (
                JavaVariant::Java17To25,
                21u32,
                rel.java17_25_zip_url.as_deref(),
            ),
        ];

        for (variant, java_major, url_opt) in candidates {
            let Some(zip_url) = url_opt else {
                continue;
            };
            let slug = variant.as_slug();
            let up_to_date = !force_resync
                && existing_index
                    .versions
                    .get(&rel.version)
                    .and_then(|m| m.get(slug))
                    .is_some_and(|rec| rec.schema_version >= BASELINE_SCHEMA_VERSION);

            if !up_to_date {
                jobs.push(SyncMatrixJob {
                    version: rel.version.clone(),
                    variant: slug.to_string(),
                    java_major,
                    zip_url: zip_url.to_string(),
                });
                if jobs.len() >= max_jobs {
                    return SyncMatrixOutput { include: jobs };
                }
            }
        }
    }

    SyncMatrixOutput { include: jobs }
}

fn is_supported_gtnh_version(v: &str) -> bool {
    if v.to_ascii_lowercase().contains("april") {
        return false;
    }
    let parts: Vec<&str> = v.split(['.', '-']).collect();
    let major: u32 = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    major > 2 || (major == 2 && minor >= 5)
}

#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub gtnh_version: String,
    pub java_variant: JavaVariant,
    pub zip_source: String,
    pub out_bundle_path: PathBuf,
    pub out_meta_sidecar: Option<PathBuf>,
    pub custom_launch_cmd: Option<Vec<String>>,
    pub timeout: Duration,
}

pub fn capture_baseline_bundle(opts: &CaptureOptions) -> Result<BaselineIndexRecord> {
    let work_dir = std::env::temp_dir().join(format!(
        "upgradenh-capture-{}-{}-{}",
        opts.gtnh_version,
        opts.java_variant.as_slug(),
        std::process::id()
    ));
    if work_dir.exists() {
        fs::remove_dir_all(&work_dir)?;
    }
    fs::create_dir_all(&work_dir)?;

    let result = capture_inner(&work_dir, opts);
    let _ = fs::remove_dir_all(&work_dir);
    result
}

fn capture_inner(work_dir: &Path, opts: &CaptureOptions) -> Result<BaselineIndexRecord> {
    let zip_path = if opts.zip_source.starts_with("http://") || opts.zip_source.starts_with("https://")
    {
        let dl_path = work_dir.join("pack.zip");
        download_url_to_file(&opts.zip_source, &dl_path)?;
        dl_path
    } else {
        PathBuf::from(&opts.zip_source)
    };

    let source_zip_sha256 = sha256_file(&zip_path)?;
    let (shipped_snap, _, _) = snapshot_local_zip(&zip_path, true)?;

    let instance_dir = work_dir.join("instance");
    extract_zip_to_instance_dir(&zip_path, &instance_dir)?;
    let mc_dir = resolve_minecraft_subdir(&instance_dir);

    run_headless_first_launch_and_wait(&instance_dir, &mc_dir, opts)?;

    let mut first_launch_snap = snapshot_minecraft_dir(&mc_dir, false)?;
    sanitize_snapshot_noise(&mut first_launch_snap, work_dir);

    let captured_at_utc = Utc::now().to_rfc3339();
    let metadata = BaselineMetadata {
        schema_version: BASELINE_SCHEMA_VERSION,
        gtnh_version: opts.gtnh_version.clone(),
        java_variant: opts.java_variant,
        source_zip_url: opts.zip_source.clone(),
        source_zip_sha256: source_zip_sha256.clone(),
        upgradenh_version: env!("CARGO_PKG_VERSION").to_string(),
        captured_at_utc: captured_at_utc.clone(),
    };

    let bundle = BaselineBundle {
        metadata: Some(metadata),
        shipped: shipped_snap,
        first_launch: first_launch_snap,
    };
    write_bundle_zst(&opts.out_bundle_path, &bundle)?;

    let lfs_sha256 = sha256_file(&opts.out_bundle_path)?;
    let size_bytes = fs::metadata(&opts.out_bundle_path)?.len();
    let bundle_rel_path = format!(
        "baselines/{}/{}.bundle.zst",
        opts.gtnh_version,
        opts.java_variant.as_slug()
    );

    let record = BaselineIndexRecord {
        gtnh_version: opts.gtnh_version.clone(),
        java_variant: opts.java_variant,
        schema_version: BASELINE_SCHEMA_VERSION,
        bundle_rel_path,
        lfs_sha256,
        size_bytes,
        cdn_download_url: None,
        source_zip_sha256,
        captured_at_utc,
    };

    if let Some(ref sidecar) = opts.out_meta_sidecar {
        if let Some(parent) = sidecar.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(sidecar, serde_json::to_string_pretty(&record)?)?;
    }

    Ok(record)
}

fn run_headless_first_launch_and_wait(
    instance_dir: &Path,
    mc_dir: &Path,
    opts: &CaptureOptions,
) -> Result<()> {
    let cmd_tokens = opts.custom_launch_cmd.clone().unwrap_or_else(|| {
        vec![
            "xvfb-run".to_string(),
            "-a".to_string(),
            "-s".to_string(),
            "-screen 0 1280x720x24".to_string(),
            "prismlauncher".to_string(),
            "--launch".to_string(),
            instance_dir.to_string_lossy().into_owned(),
        ]
    });

    let (program, args) = cmd_tokens
        .split_first()
        .context("Launch command must not be empty")?;

    let mut child: Child = Command::new(program)
        .args(args)
        .current_dir(instance_dir)
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("UPGRADENH_INSTANCE_DIR", instance_dir)
        .env("UPGRADENH_MC_DIR", mc_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to spawn headless launcher `{program}`"))?;

    let start = Instant::now();
    let crash_dir = mc_dir.join("crash-reports");
    let fml_log = mc_dir.join("logs/fml-client-latest.log");
    let latest_log = mc_dir.join("logs/latest.log");
    let modpack_sentinel = mc_dir.join("config/modpack-update");

    let mut ready_since: Option<Instant> = None;

    loop {
        if start.elapsed() > opts.timeout {
            let _ = child.kill();
            bail!("Headless first-launch timed out after {:?}", opts.timeout);
        }

        if crash_dir.is_dir()
            && let Ok(mut entries) = fs::read_dir(&crash_dir)
                && let Some(Ok(crash)) = entries.next() {
                    let _ = child.kill();
                    let snippet = fs::read_to_string(crash.path()).unwrap_or_default();
                    bail!(
                        "Minecraft crashed during baseline capture ({}):\n{}",
                        crash.path().display(),
                        snippet.lines().take(25).collect::<Vec<_>>().join("\n")
                    );
                }

        let log_body = fs::read_to_string(&fml_log)
            .or_else(|_| fs::read_to_string(&latest_log))
            .unwrap_or_default();

        if log_body.contains("Fatal errors were detected during the transition") {
            let _ = child.kill();
            bail!("FML reported fatal startup transition errors during capture");
        }

        let fml_loaded = log_body.contains("Forge Mod Loader has successfully loaded")
            || log_body.contains("SoundSystem started");
        let sentinel_consumed = !modpack_sentinel.exists();

        if fml_loaded && sentinel_consumed {
            match ready_since {
                None => ready_since = Some(Instant::now()),
                Some(t) if t.elapsed() >= Duration::from_millis(800) => {
                    graceful_stop_child(&mut child);
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(status) = child.try_wait()? {
            if fml_loaded && status.success() {
                return Ok(());
            }
            bail!("Headless client exited prematurely ({status}) before FML load completion");
        }

        std::thread::sleep(Duration::from_millis(100));
    }
}

fn graceful_stop_child(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe {
            let _ = libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn sanitize_snapshot_noise(snap: &mut StateSnapshot, work_dir: &Path) {
    let work_str = work_dir.to_string_lossy().into_owned();
    for content in snap.configs.values_mut() {
        if content.contains(&work_str) {
            *content = content.replace(&work_str, "<INSTANCE_ROOT>");
        }
        if content.contains("llvmpipe") {
            *content = content
                .lines()
                .map(|l| {
                    if l.contains("llvmpipe") {
                        "# <sanitized-gpu-renderer>"
                    } else {
                        l
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
}

pub fn update_baseline_repo_index(
    baselines_dir: &Path,
    existing_index_path: &Path,
    cdn_base_url: Option<&str>,
) -> Result<BaselineRepoIndex> {
    let mut index = if existing_index_path.is_file() {
        serde_json::from_str::<BaselineRepoIndex>(&fs::read_to_string(existing_index_path)?)
            .unwrap_or_default()
    } else {
        BaselineRepoIndex::default()
    };
    index.schema_version = BASELINE_SCHEMA_VERSION;
    index.updated_at_utc = Utc::now().to_rfc3339();

    if baselines_dir.is_dir() {
        for entry in WalkDir::new(baselines_dir).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let fname = path.file_name().unwrap_or_default().to_string_lossy();

            if fname.ends_with(".meta.json") {
                let mut rec: BaselineIndexRecord =
                    serde_json::from_str(&fs::read_to_string(path)?)?;
                attach_cdn_url(&mut rec, cdn_base_url);
                index
                    .versions
                    .entry(rec.gtnh_version.clone())
                    .or_default()
                    .insert(rec.java_variant.as_slug().to_string(), rec);
            } else if fname.ends_with(".bundle.zst") {
                let head = fs::read(path).unwrap_or_default();
                if head.starts_with(b"version https://git-lfs.github.com/spec") {
                    continue;
                }
                if let Ok(bundle) = read_bundle_zst(path)
                    && let Some(meta) = bundle.metadata {
                        let lfs_sha256 = sha256_file(path)?;
                        let size_bytes = head.len() as u64;
                        let mut rec = BaselineIndexRecord {
                            bundle_rel_path: format!(
                                "baselines/{}/{}.bundle.zst",
                                meta.gtnh_version,
                                meta.java_variant.as_slug()
                            ),
                            gtnh_version: meta.gtnh_version.clone(),
                            java_variant: meta.java_variant,
                            schema_version: meta.schema_version,
                            lfs_sha256,
                            size_bytes,
                            cdn_download_url: None,
                            source_zip_sha256: meta.source_zip_sha256,
                            captured_at_utc: meta.captured_at_utc,
                        };
                        attach_cdn_url(&mut rec, cdn_base_url);
                        index
                            .versions
                            .entry(meta.gtnh_version)
                            .or_default()
                            .insert(meta.java_variant.as_slug().to_string(), rec);
                    }
            }
        }
    }

    fs::write(existing_index_path, serde_json::to_string_pretty(&index)?)?;
    Ok(index)
}

fn attach_cdn_url(rec: &mut BaselineIndexRecord, cdn_base: Option<&str>) {
    if let Some(base) = cdn_base {
        let asset_name = format!(
            "gtnh-{}-{}.bundle.zst",
            rec.gtnh_version,
            rec.java_variant.as_slug()
        );
        rec.cdn_download_url = Some(format!("{}/{}", base.trim_end_matches('/'), asset_name));
    }
}
