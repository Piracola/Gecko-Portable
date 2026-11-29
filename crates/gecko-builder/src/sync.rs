//! `sync-libportable`：把上游的注入二进制搬进 `bin/`，并记下来源。
//!
//! `bin/` 里放的是「注入到每个包里的运行时」，`bin/manifest.json` 记的则是它们的出处：
//! 上游发布标签、发布压缩包的 SHA-256、以及每个文件自己的 SHA-256。构建前会逐个核对，
//! 对不上就拒绝注入 —— 这让发出去的包可追溯。
//!
//! 上游：<https://github.com/adonais/libportable>
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::github_output;
use crate::http;
use crate::log;
use crate::manifest::{self, FileEntry, Manifest, Upstream};
use crate::tools;

pub const UPSTREAM_REPO: &str = "adonais/libportable";
const UPSTREAM_URL: &str = "https://github.com/adonais/libportable";
const RELEASE_ASSET: &str = "portable_bin.7z";

/// 只搬用得到的：每个包都是 win64，32 位那套不进来。
const VENDORED_FILES: &[&str] = &[
    "upcheck64.exe",
    "portable64.dll",
    "portable(example).ini",
    "README",
];

const MANIFEST_COMMENT: &str = "Provenance for the injection binaries in this directory. \
gecko-builder verifies every digest before injecting, and refuses to build on a mismatch. \
Regenerate with: gecko-builder sync-libportable --tag <tag>";

pub struct SyncOptions {
    /// 只报告上游有没有新版本，不动 `bin/`
    pub check_only: bool,
    /// 指定上游标签；不给就取 latest
    pub tag: Option<String>,
    pub seven_z_path: Option<PathBuf>,
    /// 下载与解压的临时目录，默认 `temp_libportable`
    pub workspace: Option<PathBuf>,
    /// 默认仓库根目录下的 `bin/`
    pub bin_dir: Option<PathBuf>,
}

pub fn run(options: &SyncOptions) -> Result<()> {
    // 默认落在仓库里的 bin/，不是 CWD 里就地新建一个：在任意子目录跑一次
    // sync-libportable 就会生出一份只有一半记录的清单，之后 --check 永远报有新版本。
    let bin_dir = options
        .bin_dir
        .clone()
        .unwrap_or_else(crate::builder::default_bin_dir);
    let release = fetch_release(options.tag.as_deref())?;
    let asset = http::find_asset(&release, RELEASE_ASSET)?;
    let release_tag = http::require_str(&release, "tag_name", "release")?.to_string();
    let upstream_digest = http::asset_digest(asset).unwrap_or_default();

    if options.check_only {
        return check(&release, &release_tag, &upstream_digest, &bin_dir);
    }
    sync(
        &release,
        asset,
        &release_tag,
        &upstream_digest,
        options,
        &bin_dir,
    )
}

fn fetch_release(tag: Option<&str>) -> Result<serde_json::Value> {
    let url = match tag {
        Some(tag) => format!("https://api.github.com/repos/{UPSTREAM_REPO}/releases/tags/{tag}"),
        None => format!("https://api.github.com/repos/{UPSTREAM_REPO}/releases/latest"),
    };
    http::request_json(&url)
}

fn check(
    release: &serde_json::Value,
    release_tag: &str,
    upstream_digest: &str,
    bin_dir: &Path,
) -> Result<()> {
    let manifest = manifest::load_or_default(bin_dir);
    let current_tag = manifest
        .upstream
        .release_tag
        .clone()
        .unwrap_or_else(|| "(none)".to_string());
    let current_digest = manifest.upstream.asset_sha256.clone().unwrap_or_default();

    // 上游没公布 digest 时只比标签：那是唯一能比的东西。
    let up_to_date = current_tag == release_tag
        && (upstream_digest.is_empty() || upstream_digest == current_digest);

    log::info(format!("Vendored libportable: {current_tag}"));
    log::info(format!(
        "Latest upstream:      {release_tag} (published {})",
        http::optional_str(release, "published_at")
    ));

    github_output::write(&[
        (
            "update_available",
            if up_to_date { "false" } else { "true" }.to_string(),
        ),
        ("current_tag", current_tag.clone()),
        ("latest_tag", release_tag.to_string()),
        (
            "release_url",
            release
                .get("html_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(UPSTREAM_URL)
                .to_string(),
        ),
        (
            "published_at",
            http::optional_str(release, "published_at").to_string(),
        ),
    ]);

    if up_to_date {
        log::info("Up to date.");
    } else {
        log::warn(format!(
            "A newer libportable release is available: {current_tag} -> {release_tag}"
        ));
        log::warn(format!(
            "Run: gecko-builder sync-libportable --tag {release_tag}"
        ));
    }
    Ok(())
}

fn sync(
    release: &serde_json::Value,
    asset: &serde_json::Value,
    release_tag: &str,
    upstream_digest: &str,
    options: &SyncOptions,
    bin_dir: &Path,
) -> Result<()> {
    // 暂存目录跟着 bin/ 的父目录走（也就是仓库根），同样不依赖 CWD。
    let workspace = options.workspace.clone().unwrap_or_else(|| {
        bin_dir
            .parent()
            .map(|parent| parent.join("temp_libportable"))
            .unwrap_or_else(|| PathBuf::from("temp_libportable"))
    });
    fs::create_dir_all(&workspace).with_context(|| format!("creating {}", workspace.display()))?;

    let archive = workspace.join(RELEASE_ASSET);
    log::info(format!("Downloading {UPSTREAM_REPO} {release_tag} ..."));
    let url = http::require_str(asset, "browser_download_url", RELEASE_ASSET)?;
    http::download_file(url, &archive, 3)?;

    let actual_digest = tools::file_digest(&archive, "sha256")?;
    if upstream_digest.is_empty() {
        log::warn(format!(
            "Upstream published no digest for {RELEASE_ASSET}; recording the downloaded digest instead."
        ));
    } else if actual_digest != upstream_digest {
        bail!(
            "{RELEASE_ASSET} SHA-256 mismatch.\n  expected {upstream_digest}\n  actual   {actual_digest}"
        );
    }

    let extract_dir = workspace.join("extracted");
    let _ = fs::remove_dir_all(&extract_dir);
    let seven_zip = tools::resolve_seven_zip(options.seven_z_path.as_deref())?;
    tools::run_seven_zip(
        &seven_zip,
        &[
            "x".to_string(),
            archive.display().to_string(),
            format!("-o{}", extract_dir.display()),
            "-y".to_string(),
        ],
        None,
        "Extraction",
    )?;

    fs::create_dir_all(bin_dir).with_context(|| format!("creating {}", bin_dir.display()))?;
    let mut files: BTreeMap<String, FileEntry> = BTreeMap::new();
    for name in VENDORED_FILES {
        let source = find_file(&extract_dir, name).ok_or_else(|| {
            anyhow!(
                "{name:?} not found in {RELEASE_ASSET} ({release_tag}) under {}",
                extract_dir.display()
            )
        })?;
        let target = bin_dir.join(name);
        fs::copy(&source, &target)
            .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
        let sha256 = tools::file_digest(&target, "sha256")?;
        let size = fs::metadata(&target)
            .with_context(|| format!("reading {}", target.display()))?
            .len();
        log::info(format!("Vendored {name:<22} {size:>9} bytes  {sha256}"));
        files.insert(
            name.to_string(),
            FileEntry {
                sha256,
                size: Some(size),
            },
        );
    }

    let manifest = Manifest {
        comment: Some(MANIFEST_COMMENT.to_string()),
        upstream: Upstream {
            project: Some("libportable".to_string()),
            repository: Some(UPSTREAM_URL.to_string()),
            release_tag: Some(release_tag.to_string()),
            release_url: Some(
                release
                    .get("html_url")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(UPSTREAM_URL)
                    .to_string(),
            ),
            published_at: Some(http::optional_str(release, "published_at").to_string()),
            asset: Some(RELEASE_ASSET.to_string()),
            asset_sha256: Some(actual_digest),
            synced_at: Some(chrono::Local::now().format("%Y-%m-%d").to_string()),
        },
        files,
    };
    let path = manifest.write(bin_dir)?;
    log::info(format!("Wrote {}", path.display()));
    log::info(format!(
        "Vendored libportable {release_tag}. Review the diff, then commit bin/."
    ));
    github_output::write(&[("synced_tag", release_tag.to_string())]);
    Ok(())
}

/// 上游压缩包里这些文件在多层目录下，按文件名递归找第一个。
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().and_then(|candidate| candidate.to_str()) == Some(name) {
                return Some(path);
            }
        }
    }
    None
}
