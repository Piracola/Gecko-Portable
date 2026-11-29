//! GITHUB_OUTPUT 契约：变量名是三个子仓库 workflow 的真实依赖，一个都不能改。
use std::fs::OpenOptions;
use std::io::Write;

use crate::log;

pub fn write(pairs: &[(&str, String)]) {
    let Ok(target) = std::env::var("GITHUB_OUTPUT") else {
        return;
    };
    let handle = OpenOptions::new().create(true).append(true).open(&target);
    let mut handle = match handle {
        Ok(handle) => handle,
        Err(error) => {
            // 静默返回会让 workflow 拿到空变量：产物做了，发布步骤却找不到文件。
            // 这里报一条，至少日志里有痕迹。
            log::warn(format!(
                "Could not open GITHUB_OUTPUT ({target}): {error}; the workflow will see empty outputs"
            ));
            return;
        }
    };
    for (key, value) in pairs {
        if let Err(error) = writeln!(handle, "{key}={value}") {
            log::warn(format!("Could not write {key} to GITHUB_OUTPUT: {error}"));
        }
    }
}
