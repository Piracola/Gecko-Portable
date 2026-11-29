//! `bin/manifest.json`：记录注入二进制的上游来源与每个文件的 SHA-256。
//! 每次构建前都按这份清单核对字节，对不上就拒绝注入。
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::log;
use crate::tools;

pub const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub upstream: Upstream,
    #[serde(default)]
    pub files: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Upstream {
    #[serde(default)]
    pub release_tag: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FileEntry {
    pub sha256: String,
    #[serde(default)]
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
