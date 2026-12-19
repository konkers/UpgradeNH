use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use anyhow::{Context as AnyhowContext, Result, bail};
use boatswain::{CargoOptions, Context, Emoji, Task, TaskError};
use regex::Regex;
use ring::digest::{Context as DigestContext, SHA256};

const INFO_PLIST_REL: &str = "crates/upgradenh-gui/assets/Info.plist";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReleaseMeta {
    version: String,
    tag: String,
    release_type: String,
    prerelease: bool,
    draft: bool,
    create_tag: bool,
}

pub fn package_task() -> Task {
    Task {
        name: "package",
        about: "Package release binaries into dist/ archives for the current platform",
        status: "Packaging release archives",
        emoji: Emoji("📦 ", ""),
        install_hint: None,
        success_report: None,
        run: Box::new(run_package),
    }
}

pub fn prepare_task() -> Task {
    Task {
        name: "release-prepare",
        about: "Validate release metadata, bump versions, and commit before tagging",
        status: "Preparing release",
        emoji: Emoji("🏷️ ", ""),
        install_hint: Some("Install GitHub CLI (`gh`) and ensure GH_TOKEN is set"),
        success_report: None,
        run: Box::new(run_prepare),
    }
}

pub fn publish_task() -> Task {
    Task {
        name: "release-publish",
        about: "Generate SHA256SUMS.txt and create the GitHub Release",
        status: "Publishing GitHub Release",
        emoji: Emoji("🚀 ", ""),
        install_hint: Some("Install GitHub CLI (`gh`) and ensure GH_TOKEN is set"),
        success_report: None,
        run: Box::new(run_publish),
    }
}

fn err_other(err: impl Into<anyhow::Error>) -> TaskError {
    TaskError::Other(err.into().into())
}

fn default_target_triple_label() -> String {
    match (env::consts::OS, env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64".to_owned(),
        ("macos", "aarch64") => "macos-arm64".to_owned(),
        ("windows", "x86_64") => "windows-x86_64".to_owned(),
        (os, arch) => format!("{os}-{arch}"),
    }
}

fn archive_stem(bin_name: &str, tag: Option<&str>, target: &str) -> String {
    match tag {
        Some(t) if !t.is_empty() => format!("{bin_name}-{t}-{target}"),
        _ => format!("{bin_name}-{target}"),
    }
}

fn run_package(ctx: &Context) -> std::result::Result<(), TaskError> {
    let target = env::var("TARGET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(default_target_triple_label);
    let tag = env::var("RELEASE_TAG")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let dist_dir = ctx.root.join("dist");
    fs::create_dir_all(&dist_dir)
        .with_context(|| format!("failed to create {}", dist_dir.display()))
        .map_err(err_other)?;

    let gui_stem = archive_stem("upgradenh", tag.as_deref(), &target);
    let cli_stem = archive_stem("upgradenh-cli", tag.as_deref(), &target);

    if cfg!(target_os = "linux") {
        for (stem, bin) in [(&gui_stem, "upgradenh"), (&cli_stem, "upgradenh-cli")] {
            let archive = format!("dist/{stem}.tar.xz");
            ctx.command("tar")
                .env("XZ_OPT", "-6")
                .args(["-C", "target/release", "-cJf", &archive, bin])
                .run()?;
        }
    } else if cfg!(target_os = "macos") {
        for (stem, bin) in [
            (&gui_stem, "target/release/upgradenh"),
            (&cli_stem, "target/release/upgradenh-cli"),
        ] {
            let archive = format!("dist/{stem}.zip");
            ctx.command("zip").args(["-9", "-j", &archive, bin]).run()?;
        }
    } else if cfg!(target_os = "windows") {
        for (stem, bin) in [
            (&gui_stem, "target/release/upgradenh.exe"),
            (&cli_stem, "target/release/upgradenh-cli.exe"),
        ] {
            let archive = format!("dist/{stem}.zip");
            ctx.command("7z")
                .args(["a", "-tzip", "-mx=9", &archive, bin])
                .run()?;
        }
    } else {
        return Err(err_other(anyhow::anyhow!(
            "unsupported target OS for packaging: {}",
            env::consts::OS
        )));
    }

    Ok(())
}

fn resolve_dispatch_meta(
    input_version: &str,
    release_type: &str,
    prerelease_number: &str,
    draft: bool,
) -> Result<ReleaseMeta> {
    let base_version = input_version
        .trim()
        .strip_prefix('v')
        .unwrap_or(input_version.trim());
    let semver_re = Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").unwrap();
    if !semver_re.is_match(base_version) {
        bail!("Invalid version '{input_version}'. Expected MAJOR.MINOR.PATCH (e.g. 0.2.0).");
    }

    let (version, prerelease) = match release_type {
        "full" => (base_version.to_owned(), false),
        "alpha" | "beta" | "rc" => {
            let num = prerelease_number.trim();
            let num_re = Regex::new(r"^[0-9]+$").unwrap();
            if !num_re.is_match(num) {
                bail!(
                    "Invalid prerelease_number '{prerelease_number}'. Expected a non-negative integer (e.g. 1)."
                );
            }
            (format!("{base_version}-{release_type}{num}"), true)
        }
        other => {
            bail!("Invalid release_type '{other}'. Expected alpha, beta, rc, or full.");
        }
    };

    Ok(ReleaseMeta {
        tag: format!("v{version}"),
        version,
        release_type: release_type.to_owned(),
        prerelease,
        draft,
        create_tag: true,
    })
}

fn resolve_tag_meta(tag: &str) -> Result<ReleaseMeta> {
    let full_re = Regex::new(r"^v([0-9]+\.[0-9]+\.[0-9]+)$").unwrap();
    let pre_re = Regex::new(r"^v([0-9]+\.[0-9]+\.[0-9]+-(alpha|beta|rc)[0-9]+)$").unwrap();

    if let Some(caps) = full_re.captures(tag) {
        Ok(ReleaseMeta {
            version: caps[1].to_owned(),
            tag: tag.to_owned(),
            release_type: "full".to_owned(),
            prerelease: false,
            draft: false,
            create_tag: false,
        })
    } else if let Some(caps) = pre_re.captures(tag) {
        Ok(ReleaseMeta {
            version: caps[1].to_owned(),
            tag: tag.to_owned(),
            release_type: caps[2].to_owned(),
            prerelease: true,
            draft: false,
            create_tag: false,
        })
    } else {
        bail!(
            "Tag '{tag}' does not match vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-{{alpha|beta|rc}}N."
        );
    }
}

fn extract_cargo_toml_version(content: &str) -> Result<String> {
    let mut in_pkg = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[workspace.package]" {
            in_pkg = true;
            continue;
        }
        if trimmed.starts_with('[') {
            in_pkg = false;
            continue;
        }
        if in_pkg
            && let Some(rest) = trimmed.strip_prefix("version = \"")
            && let Some(ver) = rest.strip_suffix('"')
        {
            return Ok(ver.to_owned());
        }
    }
    bail!("could not find [workspace.package] version in Cargo.toml")
}

fn rewrite_cargo_toml_version(content: &str, new_version: &str) -> Result<String> {
    let mut in_pkg = false;
    let mut replaced = false;
    let mut out = String::with_capacity(content.len() + 16);

    for line in content.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "[workspace.package]" {
            in_pkg = true;
        } else if trimmed.starts_with('[') {
            in_pkg = false;
        }

        if in_pkg && trimmed.starts_with("version = \"") {
            let line_ending = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            out.push_str(&format!("version = \"{new_version}\"{line_ending}"));
            replaced = true;
        } else {
            out.push_str(line);
        }
    }

    if !replaced {
        bail!("could not find [workspace.package] version in Cargo.toml");
    }
    Ok(out)
}

fn rewrite_info_plist_version(content: &str, new_version: &str) -> Result<String> {
    let re = Regex::new(
        r"(<key>CFBundle(?:ShortVersionString|Version)</key>\r?\n[ \t]*<string>)[^<]*(</string>)",
    )
    .unwrap();
    let count = re.find_iter(content).count();
    if count == 0 {
        bail!("could not find CFBundleShortVersionString/CFBundleVersion in Info.plist");
    }
    Ok(re
        .replace_all(content, format!("${{1}}{new_version}${{2}}"))
        .into_owned())
}

fn gh_succeeds(root: &Path, args: &[&str]) -> Result<bool> {
    let status = StdCommand::new("gh")
        .current_dir(root)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("failed to execute `gh`")?;
    Ok(status.success())
}

fn git_stdout(root: &Path, args: &[&str]) -> Result<String> {
    let output = StdCommand::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .with_context(|| format!("failed to execute `git {}`", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("`git {}` failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_prepare(ctx: &Context) -> std::result::Result<(), TaskError> {
    let event_name =
        env::var("GITHUB_EVENT_NAME").unwrap_or_else(|_| "workflow_dispatch".to_owned());
    let ref_name = env::var("GITHUB_REF_NAME")
        .context("GITHUB_REF_NAME is required")
        .map_err(err_other)?;

    let meta = if event_name == "workflow_dispatch" {
        let input_version = env::var("INPUT_VERSION")
            .context("INPUT_VERSION is required")
            .map_err(err_other)?;
        let release_type = env::var("INPUT_RELEASE_TYPE")
            .context("INPUT_RELEASE_TYPE is required")
            .map_err(err_other)?;
        let prerelease_number =
            env::var("INPUT_PRERELEASE_NUMBER").unwrap_or_else(|_| "1".to_owned());
        let draft = env::var("INPUT_DRAFT").is_ok_and(|v| v == "true");
        let meta = resolve_dispatch_meta(&input_version, &release_type, &prerelease_number, draft)
            .map_err(err_other)?;

        let repo = env::var("GITHUB_REPOSITORY")
            .context("GITHUB_REPOSITORY is required")
            .map_err(err_other)?;
        let tag_endpoint = format!("repos/{repo}/git/ref/tags/{}", meta.tag);
        if gh_succeeds(&ctx.root, &["api", &tag_endpoint]).map_err(err_other)? {
            return Err(err_other(anyhow::anyhow!(
                "Git tag '{}' already exists. Choose a new version or prerelease number.",
                meta.tag
            )));
        }
        meta
    } else {
        resolve_tag_meta(&ref_name).map_err(err_other)?
    };

    if gh_succeeds(&ctx.root, &["release", "view", &meta.tag]).map_err(err_other)? {
        return Err(err_other(anyhow::anyhow!(
            "GitHub Release '{}' already exists.",
            meta.tag
        )));
    }

    let cargo_toml_path = ctx.root.join("Cargo.toml");
    let info_plist_path = ctx.root.join(INFO_PLIST_REL);

    if event_name == "workflow_dispatch" {
        let cargo_toml = fs::read_to_string(&cargo_toml_path).map_err(err_other)?;
        let updated_cargo =
            rewrite_cargo_toml_version(&cargo_toml, &meta.version).map_err(err_other)?;
        fs::write(&cargo_toml_path, updated_cargo).map_err(err_other)?;

        let info_plist = fs::read_to_string(&info_plist_path).map_err(err_other)?;
        let updated_plist =
            rewrite_info_plist_version(&info_plist, &meta.version).map_err(err_other)?;
        fs::write(&info_plist_path, updated_plist).map_err(err_other)?;

        ctx.cargo(CargoOptions::default())
            .args(["update", "--workspace"])
            .run()?;

        let diff_status = StdCommand::new("git")
            .current_dir(&ctx.root)
            .args([
                "diff",
                "--quiet",
                "Cargo.toml",
                "Cargo.lock",
                INFO_PLIST_REL,
            ])
            .status()
            .context("failed to run `git diff`")
            .map_err(err_other)?;

        if !diff_status.success() {
            ctx.command("git")
                .args(["config", "user.name", "github-actions[bot]"])
                .run()?;
            ctx.command("git")
                .args([
                    "config",
                    "user.email",
                    "41898282+github-actions[bot]@users.noreply.github.com",
                ])
                .run()?;
            ctx.command("git")
                .args(["add", "Cargo.toml", "Cargo.lock", INFO_PLIST_REL])
                .run()?;
            let commit_msg = format!("chore(release): {}", meta.tag);
            ctx.command("git")
                .args(["commit", "-m", &commit_msg])
                .run()?;
            let push_refspec = format!("HEAD:refs/heads/{ref_name}");
            ctx.command("git")
                .args(["push", "origin", &push_refspec])
                .run()?;
        }
    } else {
        let cargo_toml = fs::read_to_string(&cargo_toml_path).map_err(err_other)?;
        let cargo_version = extract_cargo_toml_version(&cargo_toml).map_err(err_other)?;
        if cargo_version != meta.version {
            return Err(err_other(anyhow::anyhow!(
                "Cargo.toml workspace version '{}' does not match tag version '{}'.",
                cargo_version,
                meta.version
            )));
        }
    }

    let commit_sha = git_stdout(&ctx.root, &["rev-parse", "HEAD"]).map_err(err_other)?;

    if let Ok(output_path) = env::var("GITHUB_OUTPUT") {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&output_path)
            .map_err(err_other)?;
        writeln!(f, "version={}", meta.version).map_err(err_other)?;
        writeln!(f, "tag={}", meta.tag).map_err(err_other)?;
        writeln!(f, "release_type={}", meta.release_type).map_err(err_other)?;
        writeln!(f, "prerelease={}", meta.prerelease).map_err(err_other)?;
        writeln!(f, "draft={}", meta.draft).map_err(err_other)?;
        writeln!(f, "create_tag={}", meta.create_tag).map_err(err_other)?;
        writeln!(f, "commit_sha={commit_sha}").map_err(err_other)?;
    }

    if let Ok(summary_path) = env::var("GITHUB_STEP_SUMMARY") {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&summary_path)
            .map_err(err_other)?;
        writeln!(f, "### Release Metadata").map_err(err_other)?;
        writeln!(f, "- **Version:** `{}`", meta.version).map_err(err_other)?;
        writeln!(f, "- **Tag:** `{}`", meta.tag).map_err(err_other)?;
        writeln!(
            f,
            "- **Channel:** `{}` (prerelease: `{}`)",
            meta.release_type, meta.prerelease
        )
        .map_err(err_other)?;
        writeln!(f, "- **Draft:** `{}`", meta.draft).map_err(err_other)?;
        writeln!(f, "- **Source ref:** `{ref_name}` (`{commit_sha}`)").map_err(err_other)?;
    }

    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open {} for hashing", path.display()))?;
    let mut hasher = DigestContext::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finish().as_ref()))
}

fn generate_sha256sums(assets_dir: &Path) -> Result<(Vec<PathBuf>, PathBuf)> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(assets_dir)
        .with_context(|| format!("failed to read {}", assets_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name != "SHA256SUMS.txt" {
                files.push((name, path));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        bail!("no release asset files found in {}", assets_dir.display());
    }

    let mut sums = String::new();
    let mut asset_paths = Vec::with_capacity(files.len());
    for (name, path) in files {
        let hash = sha256_file(&path)?;
        sums.push_str(&format!("{hash}  {name}\n"));
        asset_paths.push(path);
    }

    let sums_path = assets_dir.join("SHA256SUMS.txt");
    fs::write(&sums_path, &sums)?;
    print!("{sums}");
    Ok((asset_paths, sums_path))
}

fn run_publish(ctx: &Context) -> std::result::Result<(), TaskError> {
    let tag = env::var("RELEASE_TAG")
        .context("RELEASE_TAG is required")
        .map_err(err_other)?;
    let commit_sha = env::var("RELEASE_COMMIT_SHA")
        .context("RELEASE_COMMIT_SHA is required")
        .map_err(err_other)?;
    let prerelease = env::var("RELEASE_PRERELEASE").is_ok_and(|v| v == "true");
    let draft = env::var("RELEASE_DRAFT").is_ok_and(|v| v == "true");
    let create_tag = env::var("RELEASE_CREATE_TAG").is_ok_and(|v| v == "true");
    let assets_dir_rel =
        env::var("RELEASE_ASSETS_DIR").unwrap_or_else(|_| "release-assets".to_owned());
    let assets_dir = ctx.root.join(&assets_dir_rel);

    let (asset_paths, sums_path) = generate_sha256sums(&assets_dir).map_err(err_other)?;

    let title = format!("UpgradeNH {tag}");
    let mut args = vec![
        "release".to_owned(),
        "create".to_owned(),
        tag,
        "--title".to_owned(),
        title,
        "--generate-notes".to_owned(),
    ];
    if create_tag {
        args.push("--target".to_owned());
        args.push(commit_sha);
    }
    if prerelease {
        args.push("--prerelease".to_owned());
    }
    if draft {
        args.push("--draft".to_owned());
    }
    for path in asset_paths {
        args.push(path.to_string_lossy().into_owned());
    }
    args.push(sums_path.to_string_lossy().into_owned());

    ctx.command("gh").args(&args).run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_dispatch_supports_all_channels_without_dot() {
        let alpha = resolve_dispatch_meta("0.2.0", "alpha", "1", false).unwrap();
        assert_eq!(alpha.version, "0.2.0-alpha1");
        assert_eq!(alpha.tag, "v0.2.0-alpha1");
        assert!(alpha.prerelease);
        assert!(alpha.create_tag);

        let beta = resolve_dispatch_meta("v0.2.0", "beta", "2", true).unwrap();
        assert_eq!(beta.version, "0.2.0-beta2");
        assert_eq!(beta.tag, "v0.2.0-beta2");
        assert!(beta.prerelease);
        assert!(beta.draft);

        let rc = resolve_dispatch_meta("0.2.0", "rc", "3", false).unwrap();
        assert_eq!(rc.version, "0.2.0-rc3");
        assert_eq!(rc.tag, "v0.2.0-rc3");
        assert!(rc.prerelease);

        let full = resolve_dispatch_meta("1.0.0", "full", "99", false).unwrap();
        assert_eq!(full.version, "1.0.0");
        assert_eq!(full.tag, "v1.0.0");
        assert!(!full.prerelease);
    }

    #[test]
    fn resolve_dispatch_rejects_invalid_inputs() {
        assert!(resolve_dispatch_meta("0.2", "full", "1", false).is_err());
        assert!(resolve_dispatch_meta("0.2.0-alpha1", "alpha", "1", false).is_err());
        assert!(resolve_dispatch_meta("0.2.0", "alpha", "abc", false).is_err());
        assert!(resolve_dispatch_meta("0.2.0", "nightly", "1", false).is_err());
    }

    #[test]
    fn resolve_tag_parses_full_and_dotless_prereleases() {
        let full = resolve_tag_meta("v0.2.0").unwrap();
        assert_eq!(full.version, "0.2.0");
        assert_eq!(full.release_type, "full");
        assert!(!full.prerelease);
        assert!(!full.create_tag);

        let alpha = resolve_tag_meta("v0.2.0-alpha1").unwrap();
        assert_eq!(alpha.version, "0.2.0-alpha1");
        assert_eq!(alpha.release_type, "alpha");
        assert!(alpha.prerelease);

        assert!(resolve_tag_meta("v0.2.0-alpha.1").is_err());
        assert!(resolve_tag_meta("0.2.0").is_err());
    }

    #[test]
    fn rewrites_cargo_toml_and_info_plist_versions() {
        let cargo = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n";
        assert_eq!(extract_cargo_toml_version(cargo).unwrap(), "0.1.0");
        let updated = rewrite_cargo_toml_version(cargo, "0.2.0-alpha1").unwrap();
        assert_eq!(
            extract_cargo_toml_version(&updated).unwrap(),
            "0.2.0-alpha1"
        );
        assert!(updated.contains("edition = \"2024\""));

        let plist = "<key>CFBundleInfoDictionaryVersion</key>\n    <string>6.0</string>\n    <key>CFBundleShortVersionString</key>\n    <string>0.1.0</string>\n    <key>CFBundleVersion</key>\n    <string>0.1.0</string>\n";
        let updated_plist = rewrite_info_plist_version(plist, "0.2.0-alpha1").unwrap();
        assert!(updated_plist.contains("<string>6.0</string>"));
        assert_eq!(
            updated_plist
                .matches("<string>0.2.0-alpha1</string>")
                .count(),
            2
        );
    }

    #[test]
    fn generates_sorted_sha256sums() {
        let dir = env::temp_dir().join(format!("upgradenh-xtask-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("upgradenh-v0.2.0-macos-arm64.zip"), b"mac").unwrap();
        fs::write(dir.join("upgradenh-v0.2.0-linux-x86_64.tar.xz"), b"linux").unwrap();

        let (paths, sums_path) = generate_sha256sums(&dir).unwrap();
        assert_eq!(paths.len(), 2);
        let sums = fs::read_to_string(&sums_path).unwrap();
        let lines: Vec<&str> = sums.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("  upgradenh-v0.2.0-linux-x86_64.tar.xz"));
        assert!(lines[1].ends_with("  upgradenh-v0.2.0-macos-arm64.zip"));

        let _ = fs::remove_dir_all(&dir);
    }
}
