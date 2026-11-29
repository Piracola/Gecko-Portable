//! `bin/manifest.json`：记录注入二进制的上游来源与每个文件的 SHA-256。
//! 每次构建前都按这份清单核对字节，对不上就拒绝注入。
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::log;
use crate::tools;

pub const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Manifest {
    #[serde(default, rename = "_comment", skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Upstream::is_empty")]
    pub upstream: Upstream,
    #[serde(default)]
    pub files: BTreeMap<String, FileEntry>,
}

impl Manifest {
    pub fn write(&self, bin_dir: &Path) -> Result<PathBuf> {
        fs::create_dir_all(bin_dir).with_context(|| format!("creating {}", bin_dir.display()))?;
        let path = bin_dir.join(MANIFEST_NAME);
        let text = serde_json::to_string_pretty(self)?;
        fs::write(&path, format!("{text}\n"))
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Upstream {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<String>,
}

impl Upstream {
    fn is_empty(&self) -> bool {
        self.release_tag.is_none() && self.asset_sha256.is_none() && self.project.is_none()
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct FileEntry {
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug)]
pub struct Verified {
    pub libportable_version: String,
    pub file_count: usize,
    /// 清单里被逐个校验过的文件名，按名字排序（BTreeMap 的顺序）。
    pub file_names: Vec<String>,
}

pub fn load(bin_dir: &Path) -> Result<Manifest> {
    let path = bin_dir.join(MANIFEST_NAME);
    if !path.exists() {
        bail!("Binary manifest not found: {}", path.display());
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("Binary manifest is not valid JSON: {}", path.display()))
}

/// 没有清单时按空处理：`sync-libportable --check` 要能在还没 vendor 过的仓库里跑。
pub fn load_or_default(bin_dir: &Path) -> Manifest {
    match load(bin_dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            log::warn(format!("Treating the manifest as empty: {error}"));
            Manifest::default()
        }
    }
}

pub fn verify(bin_dir: &Path, required: &[&str]) -> Result<Verified> {
    let manifest = load(bin_dir)?;
    let libportable_version = manifest
        .upstream
        .release_tag
        .clone()
        .unwrap_or_else(|| "unknown".to_string());

    if manifest.files.is_empty() {
        bail!(
            "Binary manifest lists no files: {}",
            bin_dir.join(MANIFEST_NAME).display()
        );
    }

    for (name, expected) in &manifest.files {
        let path = bin_dir.join(name);
        if !path.exists() {
            bail!(
                "Binary listed in the manifest is missing: {}",
                path.display()
            );
        }

        let actual_size = fs::metadata(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        if let Some(size) = expected.size {
            if actual_size != size {
                bail!("{name}: size mismatch (expected {size}, got {actual_size})");
            }
        }

        let actual = tools::file_digest(&path, "sha256")?;
        if actual != expected.sha256 {
            bail!(
                "{name}: SHA-256 mismatch.\n  expected {}\n  actual   {actual}\n\
                 The vendored binary does not match the manifest; refusing to inject it.",
                expected.sha256
            );
        }
    }

    for name in required {
        if !bin_dir.join(name).exists() {
            bail!(
                "Required injection binary missing from {}: {name}",
                bin_dir.display()
            );
        }
    }

    log::info(format!(
        "Verified {} injection binaries against the manifest (libportable {libportable_version}).",
        manifest.files.len()
    ));

    Ok(Verified {
        libportable_version,
        file_count: manifest.files.len(),
        file_names: manifest.files.keys().cloned().collect(),
    })
}
