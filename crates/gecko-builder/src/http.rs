use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::blocking::{Client, Response};
use serde_json::Value;

use crate::log;

const USER_AGENT: &str = "Gecko-Portable builder";
const MAX_ATTEMPTS: u32 = 3;

/// 可以被重试的失败（连接中断、超时、5xx/429/408，以及「下下来是空的」这种
/// 服务端偶发问题）。其余错误重试只是把清晰的报错推迟。
#[derive(Debug)]
pub struct TransientError(pub String);

impl std::fmt::Display for TransientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for TransientError {}

fn is_retryable(error: &anyhow::Error) -> bool {
    for cause in error.chain() {
        if cause.is::<TransientError>() {
            return true;
        }
        if let Some(response_error) = cause.downcast_ref::<reqwest::Error>() {
            return match response_error.status() {
                None => true,
                Some(status) => {
                    let code = status.as_u16();
                    code == 408 || code == 429 || code >= 500
                }
            };
        }
    }
    false
}

pub fn retry<T>(
    what: &str,
    attempts: u32,
    mut delay: f64,
    action: impl Fn() -> Result<T>,
) -> Result<T> {
    for attempt in 1..=attempts {
        match action() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if attempt == attempts || !is_retryable(&error) {
                    return Err(error);
                }
                log::warn(format!(
                    "{what} failed (attempt {attempt}/{attempts}): {error:#}; retrying in {delay:.0}s"
                ));
                std::thread::sleep(Duration::from_secs_f64(delay));
                delay *= 2.0;
            }
        }
    }
    unreachable!("retry loop always returns")
}

fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let built = Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .context("building the HTTP client")?;
    let _ = CLIENT.set(built);
    Ok(CLIENT.get().expect("client was just set"))
}

fn token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
}

fn send(url: &str, timeout: u64) -> Result<Response> {
    let mut request = client()?.get(url).timeout(Duration::from_secs(timeout));
    // 匿名访问 api.github.com 的额度是每 IP 每小时 60 次，CI runner 是共享 IP。
    if url.starts_with("https://api.github.com/") {
        if let Some(token) = token() {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
    }
    let response = request.send()?;
    Ok(response.error_for_status()?)
}

pub fn request_text(url: &str) -> Result<String> {
    retry(&format!("GET {url}"), MAX_ATTEMPTS, 5.0, || {
        Ok(send(url, 60)?.text()?)
    })
}

pub fn request_json(url: &str) -> Result<Value> {
    log::info(format!("Fetching metadata: {url}"));
    let body = request_text(url)?;
    serde_json::from_str(&body).with_context(|| format!("parsing JSON from {url}"))
}

pub fn download_file(url: &str, target: &Path, attempts: u32) -> Result<PathBuf> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid download target: {}", target.display()))?;
    let part = target.with_file_name(format!("{file_name}.part"));

    retry(&format!("Download {url}"), attempts, 5.0, || {
        if part.exists() {
            fs::remove_file(&part).ok();
        }
        let mut response = send(url, 1800)?;
        let mut handle =
            File::create(&part).with_context(|| format!("creating {}", part.display()))?;
        std::io::copy(&mut response, &mut handle)?;
        handle.sync_all().ok();
        drop(handle);

        let empty = fs::metadata(&part)
            .map(|meta| meta.len() == 0)
            .unwrap_or(true);
        if empty {
            return Err(anyhow!(TransientError(
                "downloaded file is empty".to_string()
            )));
        }
        Ok(())
    })?;

    fs::rename(&part, target).with_context(|| format!("moving {} into place", part.display()))?;
    Ok(target.to_path_buf())
}

pub fn require_str<'a>(value: &'a Value, key: &str, source: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("{source} has no string field {key:?}"))
}

pub fn optional_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// GitHub Release 资产上的 `sha256:<hex>` 摘要；上游没发布摘要时返回 None。
pub fn asset_digest(asset: &Value) -> Option<String> {
    let digest = asset.get("digest").and_then(Value::as_str).unwrap_or("");
    digest.strip_prefix("sha256:").map(str::to_string)
}

pub fn find_asset<'a>(release: &'a Value, name: &str) -> Result<&'a Value> {
    let assets = release.get("assets").and_then(Value::as_array);
    if let Some(assets) = assets {
        if let Some(asset) = assets
            .iter()
            .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name))
        {
            return Ok(asset);
        }
        let available = assets
            .iter()
            .map(|asset| optional_str(asset, "name").to_string())
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "Release {} has no {name:?}. Available: {available}",
            optional_str(release, "tag_name")
        );
    }
    bail!(
        "Release {} has no assets at all",
        optional_str(release, "tag_name")
    )
}
