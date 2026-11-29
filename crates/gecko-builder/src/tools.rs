use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256, Sha512};

pub fn file_digest(path: &Path, algorithm: &str) -> Result<String> {
    let handle = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut reader = std::io::BufReader::new(handle);
    match algorithm {
        "sha256" => {
            let mut hasher = Sha256::new();
            std::io::copy(&mut reader, &mut hasher)?;
            Ok(hex::encode(hasher.finalize()))
        }
        "sha512" => {
            let mut hasher = Sha512::new();
            std::io::copy(&mut reader, &mut hasher)?;
            Ok(hex::encode(hasher.finalize()))
        }
        other => bail!("Unsupported digest algorithm: {other}"),
    }
}

/// Python 里 `shutil.which("7z")` 的等价物：按 PATH 顺序找第一个可执行文件。
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in [format!("{name}.exe"), name.to_string()] {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

pub fn resolve_seven_zip(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if path.exists() {
            return Ok(path.to_path_buf());
        }
        bail!("7-Zip not found at the given path: {}", path.display());
    }

    if let Some(found) = which("7z") {
        return Ok(found);
    }

    for candidate in [
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
    ] {
        let path = Path::new(candidate);
        if path.exists() {
            return Ok(path.to_path_buf());
        }
    }

    bail!("7-Zip not found. Install it, put 7z on PATH, or pass --seven-z-path.")
}

pub fn run_seven_zip(exe: &Path, args: &[String], cwd: Option<&Path>, what: &str) -> Result<()> {
    let mut command = Command::new(exe);
    command.args(args);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }

    let output = command
        .output()
        .with_context(|| format!("running {what}: {}", exe.display()))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    bail!(
        "{what} failed (exit {}): {detail}",
        output.status.code().unwrap_or(-1)
    )
}

/// 删除目录树中所有叫这个名字的文件；Windows 上 Python 的 `rglob` 不区分大小写，
/// 这里跟着不区分。
pub fn remove_named_files(root: &Path, filename: &str) -> usize {
    let mut removed = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(filename))
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

pub fn dir_has_files(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                return true;
            }
        }
    }
    false
}

/// 词法展开 `.` 与 `..`（Python `Path.resolve()` 在路径还不存在时的等价行为）。
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}
