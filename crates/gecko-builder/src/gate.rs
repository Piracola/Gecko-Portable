//! 出包门禁：`last_version.txt` 里记的是「浏览器版本|便携化组件版本|加固版本」三个事实。
//! 只看浏览器版本号的话，libportable 自己升级、或者引擎改了防自我更新加固的做法时，
//! 子仓库会一直判定「没变化」，修好的东西就永远到不了用户手里。
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::log;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub version: String,
    pub libportable: String,
    pub hardening: String,
}

impl Marker {
    pub fn new(version: &str, libportable: &str, hardening: &str) -> Self {
        Marker {
            version: version.trim().to_string(),
            libportable: libportable.trim().to_string(),
            hardening: hardening.trim().to_string(),
        }
    }

    /// 兼容旧格式：`版本|组件` 与只有版本号的记录，缺的那几段按「未知」处理，
    /// 因此会判定为需要重建一次，把记录升成新格式。
    pub fn parse(text: &str) -> Self {
        let text = text.trim_start_matches('\u{feff}').trim();
        let mut parts = text.split('|');
        let version = parts.next().unwrap_or_default();
        let libportable = parts.next().unwrap_or_default();
        let hardening = parts.next().unwrap_or_default();
        if parts.next().is_some() {
            log::warn(format!(
                "last_version.txt has more than three fields; ignoring the extras: {text}"
            ));
        }
        Marker::new(version, libportable, hardening)
    }

    pub fn encode(&self) -> String {
        format!("{}|{}|{}", self.version, self.libportable, self.hardening)
    }
}

pub struct Decision {
    pub should_build: bool,
    pub reason: String,
}

impl Decision {
    fn build(reason: &str) -> Self {
        Decision {
            should_build: true,
            reason: reason.to_string(),
        }
    }
}

/// 定时任务只在三个事实都没变时跳过；手动触发和 push 一律重建。
pub fn decide(event_name: &str, marker_path: Option<&Path>, current: &Marker) -> Result<Decision> {
    if event_name != "schedule" {
        return Ok(Decision::build(event_name));
    }

    let Some(path) = marker_path else {
        return Ok(Decision::build("first_run"));
    };
    if !path.exists() {
        return Ok(Decision::build("first_run"));
    }

    let previous = match fs::read_to_string(path) {
        Ok(text) => Marker::parse(&text),
        Err(error) => {
            // 读不出来（权限、编码）不能当成「没变化」悄悄跳过，也不能当成空记录悄悄重建：
            // 说清楚再按重建处理。
            log::warn(format!(
                "Could not read build record {}: {error}; treating it as missing",
                path.display()
            ));
            Marker::parse("")
        }
    };
    if previous == *current {
        Ok(Decision {
            should_build: false,
            reason: "no_update".to_string(),
        })
    } else {
        Ok(Decision::build("update"))
    }
}

/// 构建成功后才写记录：失败时旧记录保持不变，下一次定时任务自然重试。
pub fn write(path: &Path, marker: &Marker) -> Result<()> {
    fs::write(path, marker.encode()).with_context(|| format!("writing marker {}", path.display()))
}
