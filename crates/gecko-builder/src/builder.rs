use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use crate::browsers::{self, Browser};
use crate::gate::{self, Marker};
use crate::github_output;
use crate::http;
use crate::log;
use crate::manifest;
use crate::pe;
use crate::tools;

pub struct Options {
    pub browser: String,
    pub version: Option<String>,
    pub url: Option<String>,
    pub lang: String,
    pub auto_version: bool,
    pub portable: Option<PathBuf>,
    pub bin_dir: Option<PathBuf>,
    pub launcher: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
    pub seven_z_path: Option<PathBuf>,
    pub keep_temp: bool,
    pub skip_smoke_test: bool,
    pub smoke_test_timeout: u64,
    pub allow_injection_warning: bool,
    pub marker: Option<PathBuf>,
}

pub struct CheckOptions {
    pub browser: String,
    pub version: Option<String>,
    pub url: Option<String>,
    pub lang: String,
    pub marker: Option<PathBuf>,
    pub event_name: Option<String>,
    pub force: bool,
    pub bin_dir: Option<PathBuf>,
    pub seven_z_path: Option<PathBuf>,
}

pub struct Builder {
    options: Options,
    browser: &'static Browser,
    version: Option<String>,
    url: Option<String>,
    portable_dir: Option<PathBuf>,
    bin_dir: PathBuf,
    workspace: PathBuf,
    temp_dir: PathBuf,
    output_dir: PathBuf,
    installer_name: String,
    expected_installer_digest: Option<(String, String)>,
    libportable_version: String,
    seven_zip: Option<PathBuf>,
}

fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    tools::normalize_path(&joined)
}

/// `bin/` 的默认位置：先看可执行文件旁边（万一有人把 `bin/` 和 exe 放一起），
/// 再回落到 cargo 布局。仓库里的常规用法是显式传 `--bin-dir`，这里只是兜底。
pub fn default_bin_dir() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin"));
            candidates.push(dir.join("..").join("bin"));
        }
    }
    let cargo_layout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("bin");
    candidates.push(cargo_layout.clone());

    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .unwrap_or(cargo_layout)
}

fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// 程序目录的文件指纹：名字 → (大小, 修改时间)。
///
/// 便携层挂在程序目录里的某个模块上，所以「运行时不写程序目录」不是洁癖，
/// 而是便携性能否长期成立的前提。smoke test 用它在启动前后做对照。
pub fn snapshot_files(root: &Path) -> HashMap<String, (u64, u128)> {
    let mut snapshot = HashMap::new();
    for path in collect_files(root) {
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|delta| delta.as_nanos())
            .unwrap_or(0);
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_lowercase();
        snapshot.insert(relative, (metadata.len(), modified));
    }
    snapshot
}

pub fn diff_snapshot(
    before: &HashMap<String, (u64, u128)>,
    after: &HashMap<String, (u64, u128)>,
) -> Vec<String> {
    let mut changes: Vec<String> = after
        .keys()
        .filter(|name| !before.contains_key(*name))
        .map(|name| format!("added: {name}"))
        .collect();
    changes.extend(
        before
            .keys()
            .filter(|name| !after.contains_key(*name))
            .map(|name| format!("removed: {name}")),
    );
    changes.extend(
        before
            .iter()
            .filter(|(name, fingerprint)| {
                after.get(*name).is_some_and(|other| other != *fingerprint)
            })
            .map(|(name, _)| format!("modified: {name}")),
    );
    changes.sort();
    changes
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for file in collect_files(source) {
        let relative = file
            .strip_prefix(source)
            .with_context(|| format!("relativising {}", file.display()))?;
        let destination = target.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&file, &destination).with_context(|| format!("copying {}", file.display()))?;
    }
    Ok(())
}

fn collect_directory_names(dir: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return names;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            names.insert(name.to_string());
        }
    }
    names
}

fn stop_process(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .output();

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
}

/// Firefox 的 SHA512SUMS 是一行一条「摘要  相对路径」，找我们要的那一条。
pub fn parse_sums(text: &str, wanted: &str) -> Option<String> {
    for line in text.lines() {
        let Some((digest, name)) = line.split_once("  ") else {
            continue;
        };
        if name.trim() == wanted {
            return Some(digest.trim().to_string());
        }
    }
    None
}

pub fn firefox_installer_url(version: &str, lang: &str) -> String {
    format!(
        "https://download-installer.cdn.mozilla.net/pub/firefox/releases/{version}/win64/{lang}/\
         Firefox%20Setup%20{version}.exe"
    )
}

/// 没有随包提供启动器时生成的默认 开始.bat（内容与 Python 版逐字节一致）。
pub fn launcher_content(folder: &str, display: &str, exe: &str) -> String {
    format!(
        "@echo off\r\n\
         chcp 65001 >nul\r\n\
         setlocal\r\n\
         \r\n\
         set \"target=%~dp0{folder}\\{exe}\"\r\n\
         set \"lnk=%~dp0{display}.lnk\"\r\n\
         \r\n\
         if not exist \"%target%\" (\r\n\
         \x20   echo [错误] 未找到 %target%\r\n\
         \x20   pause & exit /b 1\r\n\
         )\r\n\
         \r\n\
         powershell -NoP -EP Bypass -C \"$w=New-Object -ComObject WScript.Shell;$s=$w.CreateShortcut('%lnk%');$s.TargetPath='%target%';$s.WorkingDirectory='%~dp0{folder}';$s.Description='{display} 便携版';$s.Save()\" 2>nul\r\n\
         \r\n\
         if %errorlevel% neq 0 (\r\n\
         \x20   echo [错误] 创建快捷方式失败\r\n\
         \x20   pause & exit /b 1\r\n\
         )\r\n\
         \r\n\
         echo [成功] 快捷方式已创建: %lnk%\r\n"
    )
}

/// 删掉产物里所有能改写程序目录的更新器，返回删掉的名字（用于日志）。
pub fn strip_app_update_tooling(core_dir: &Path) -> Result<Vec<String>> {
    let mut removed: Vec<String> = Vec::new();
    for name in browsers::APP_UPDATE_TOOLING {
        let path = core_dir.join(name);
        if path.is_file() {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            removed.push((*name).to_string());
        } else if path.is_dir() {
            fs::remove_dir_all(&path).with_context(|| format!("removing {}", path.display()))?;
            removed.push(format!("{name}/"));
        }
    }
    for name in browsers::APP_UPDATE_DIRS {
        let path = core_dir.join(name);
        // 同名文件也要处理：`app_update_leftovers` 用的是 exists()，两边标准必须一致。
        if path.is_dir() {
            fs::remove_dir_all(&path).with_context(|| format!("removing {}", path.display()))?;
            removed.push(format!("{name}/"));
        } else if path.is_file() {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            removed.push((*name).to_string());
        }
    }
    Ok(removed)
}

/// 还留在产物里的更新器（verify 用）。
pub fn app_update_leftovers(core_dir: &Path) -> Vec<String> {
    let mut leftovers: Vec<String> = browsers::APP_UPDATE_TOOLING
        .iter()
        .filter(|name| core_dir.join(name).exists())
        .map(|name| (*name).to_string())
        .collect();
    leftovers.extend(
        browsers::APP_UPDATE_DIRS
            .iter()
            .filter(|name| core_dir.join(name).exists())
            .map(|name| format!("{name}/")),
    );
    leftovers
}

/// 生成 policies.json：保留上游已有的策略项，只把 DisableAppUpdate 置为 true。
///
/// 输出与 Python 版逐字节一致：键按字母序（serde_json 的 Map 天然有序，副作用正好是
/// 想要的），纯 LF，末尾一个换行。两条路径的产物会被逐文件对照，差一个字节就算失败。
pub fn policies_with_app_update_disabled(existing: Option<&str>) -> String {
    let mut policies = existing
        .map(|text| text.trim_start_matches('\u{feff}').trim_start())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| match value {
            serde_json::Value::Object(mut root) => {
                let nested_is_object =
                    matches!(root.get("policies"), Some(serde_json::Value::Object(_)));
                if nested_is_object {
                    match root.remove("policies") {
                        Some(serde_json::Value::Object(inner)) => Some(inner),
                        _ => None,
                    }
                } else {
                    // `policies` 不存在或不是对象：Python 的 `dict(existing)` 会把整个根
                    // 并进来（连那个坏掉的 `policies` 键一起），别在这里静默丢掉。
                    Some(root)
                }
            }
            _ => None,
        })
        .unwrap_or_default();

    policies.insert(
        "DisableAppUpdate".to_string(),
        serde_json::Value::Bool(true),
    );

    let mut root = serde_json::Map::new();
    root.insert("policies".to_string(), serde_json::Value::Object(policies));
    let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .unwrap_or_else(|_| "{\"policies\":{\"DisableAppUpdate\":true}}".to_string());
    text.push('\n');
    text
}

/// 策略文本里是否真的禁用了应用更新。
pub fn app_update_disabled(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| {
            value
                .get("policies")
                .and_then(|policies| policies.get("DisableAppUpdate"))
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

pub fn build(options: Options) -> Result<()> {
    let mut builder = Builder::new(options)?;
    let result = builder.build();
    builder.cleanup();
    result
}

/// 只有两个都空缺时才去解析最新版。
fn auto_version_requested(version: &Option<String>, url: &Option<String>) -> bool {
    version.is_none() && url.is_none()
}

pub fn check(options: CheckOptions) -> Result<()> {
    // 用户给了版本或地址就别再解析最新版：`check` 的 help 一直是这么写的，
    // 硬写 auto_version=true 会把传进来的值扔掉，门禁比较的版本号也跟用户看到的对不上。
    let auto_version = auto_version_requested(&options.version, &options.url);
    let mut builder = Builder::new(Options {
        browser: options.browser,
        version: options.version,
        url: options.url,
        lang: options.lang,
        auto_version,
        portable: None,
        bin_dir: options.bin_dir,
        launcher: None,
        workspace: None,
        seven_z_path: options.seven_z_path,
        keep_temp: false,
        skip_smoke_test: true,
        smoke_test_timeout: 0,
        allow_injection_warning: false,
        marker: None,
    })?;

    builder.resolve_version_and_url()?;
    builder.verify_toolchain()?;

    let version = builder.version.clone().unwrap_or_default();
    let marker = Marker::new(
        &version,
        &builder.libportable_version,
        browsers::HARDENING_REVISION,
    );
    let event_name = options
        .event_name
        .clone()
        .or_else(|| std::env::var("GITHUB_EVENT_NAME").ok())
        .unwrap_or_else(|| "workflow_dispatch".to_string());

    let decision = if options.force {
        gate::Decision {
            should_build: true,
            reason: "forced".to_string(),
        }
    } else {
        gate::decide(&event_name, options.marker.as_deref(), &marker)?
    };

    if decision.should_build {
        log::info(format!(
            "Build required ({}): {}",
            decision.reason,
            marker.encode()
        ));
    } else {
        log::info(format!(
            "Nothing to build ({}): {}",
            decision.reason,
            marker.encode()
        ));
    }

    github_output::write(&[
        ("should_build", decision.should_build.to_string()),
        ("build_reason", decision.reason.clone()),
        ("marker", marker.encode()),
    ]);

    Ok(())
}

impl Builder {
    pub fn new(options: Options) -> Result<Self> {
        let browser = browsers::lookup(&options.browser)?;

        if options.lang != browsers::DEFAULT_FIREFOX_LANG && !browser.supports_lang {
            log::warn(format!(
                "--lang is only meaningful for Firefox; ignoring {:?} for {}",
                options.lang, browser.key
            ));
        }

        let portable_dir = match &options.portable {
            Some(path) => {
                let resolved = absolute(path);
                if !resolved.is_dir() {
                    bail!(
                        "Portable config directory not found: {}",
                        resolved.display()
                    );
                }
                Some(resolved)
            }
            None => None,
        };

        let workspace = absolute(
            options
                .workspace
                .clone()
                .unwrap_or_else(|| PathBuf::from("."))
                .as_path(),
        );
        let bin_dir = absolute(
            options
                .bin_dir
                .clone()
                .unwrap_or_else(default_bin_dir)
                .as_path(),
        );
        let temp_dir = workspace.join("temp_build");
        let output_dir = workspace.join("output");

        Ok(Builder {
            installer_name: format!("{}_installer.exe", browser.key),
            version: options.version.clone(),
            url: options.url.clone(),
            browser,
            options,
            portable_dir,
            bin_dir,
            workspace,
            temp_dir,
            output_dir,
            expected_installer_digest: None,
            libportable_version: "unknown".to_string(),
            seven_zip: None,
        })
    }

    fn build(&mut self) -> Result<()> {
        self.resolve_version_and_url()?;
        self.verify_toolchain()?;
        let installer = self.download()?;
        let core_dir = self.extract(&installer)?;
        self.inject(&core_dir)?;
        self.harden(&core_dir)?;
        self.verify_injection(&core_dir)?;
        self.verify_hardening(&core_dir)?;
        self.generate_launcher()?;
        self.smoke_test()?;
        self.create_archive()?;

        let version = self.version.clone().unwrap_or_default();
        log::info(format!(
            "Build finished: {} {} (libportable {}, hardening {})",
            self.browser.display,
            version,
            self.libportable_version,
            browsers::HARDENING_REVISION
        ));

        if let Some(path) = self.options.marker.clone() {
            gate::write(
                &path,
                &Marker::new(
                    &version,
                    &self.libportable_version,
                    browsers::HARDENING_REVISION,
                ),
            )?;
        }
        Ok(())
    }

    fn seven_zip(&mut self) -> Result<PathBuf> {
        if self.seven_zip.is_none() {
            let found = tools::resolve_seven_zip(self.options.seven_z_path.as_deref())?;
            log::info(format!("Using 7-Zip: {}", found.display()));
            self.seven_zip = Some(found);
        }
        Ok(self.seven_zip.clone().expect("resolved above"))
    }

    fn resolve_version_and_url(&mut self) -> Result<()> {
        if self.options.auto_version {
            // 认浏览器名，不认「有没有 GitHub 渠道」：加第四个浏览器时漏配渠道要当场报错，
            // 而不是悄悄拿 Firefox 的 CDN 地址去构建。
            let (version, url) = match self.browser.key {
                "firefox" => self.resolve_firefox()?,
                _ => {
                    let (repository, asset_name) = browsers::github_release(self.browser)
                        .ok_or_else(|| {
                            anyhow!("Browser {} has no GitHub release channel", self.browser.key)
                        })?;
                    self.resolve_github_release(repository, asset_name)?
                }
            };
            self.version = Some(version);
            self.url = Some(url);
        }

        let (Some(version), Some(url)) = (self.version.clone(), self.url.clone()) else {
            bail!("Version and URL must be provided, or use --auto-version.");
        };

        log::info(format!("Resolved version: {version}"));
        log::info(format!("Resolved URL: {url}"));

        github_output::write(&[
            ("resolved_version", version.clone()),
            ("resolved_url", url.clone()),
            ("version", version.clone()),
            ("url", url.clone()),
            ("browser_display", self.browser.display.to_string()),
        ]);
        Ok(())
    }

    fn resolve_firefox(&mut self) -> Result<(String, String)> {
        let data =
            http::request_json("https://product-details.mozilla.org/1.0/firefox_versions.json")?;
        let version = http::require_str(&data, "LATEST_FIREFOX_VERSION", "firefox_versions.json")?
            .to_string();
        let url = firefox_installer_url(&version, &self.options.lang);
        Ok((version, url))
    }

    fn resolve_github_release(
        &mut self,
        repository: &str,
        asset_name: &str,
    ) -> Result<(String, String)> {
        let release = http::request_json(&format!(
            "https://api.github.com/repos/{repository}/releases/latest"
        ))?;
        let version = http::require_str(&release, "tag_name", repository)?.to_string();
        let asset = http::find_asset(&release, asset_name)?;
        let url = http::require_str(asset, "browser_download_url", asset_name)?.to_string();

        match http::asset_digest(asset) {
            Some(digest) => self.expected_installer_digest = Some(("sha256".to_string(), digest)),
            None => log::warn(format!(
                "Release asset {asset_name} has no published digest; skipping installer verification"
            )),
        }

        Ok((version, url))
    }

    fn firefox_expected_digest(&self, version: &str) -> Result<(String, String)> {
        let sums_url = format!(
            "https://download-installer.cdn.mozilla.net/pub/firefox/releases/{version}/SHA512SUMS"
        );
        let wanted = format!("win64/{}/Firefox Setup {version}.exe", self.options.lang);
        let text = http::request_text(&sums_url)?;
        match parse_sums(&text, &wanted) {
            Some(digest) => Ok(("sha512".to_string(), digest)),
            None => bail!(
                "No SHA512 entry for {wanted:?} in {sums_url}. Check that the language code {:?} is valid for this release.",
                self.options.lang
            ),
        }
    }

    /// 按版本回查 release，拿到这个安装包已公布的 digest。
    ///
    /// 工作流把 `--version/--url` 显式传进来（解析和构建分两步，避免两步之间上游发新版），
    /// 那样走不到 auto-version 的解析路径，digest 就空着——Floorp / Zen 的安装包因此从来
    /// 没被校验过。这里按 tag 再查一次，只取 digest，不改版本和地址。
    ///
    /// 查不到 tag、或者 release 里没有这个地址的 asset，直接报错：那说明版本号或渠道配置
    /// 错了，和 Firefox「SHA512SUMS 里没有这一条」同一档。只有 asset 在、上游却没公布
    /// digest 时才告警放行。
    fn github_expected_digest(&self, version: &str, url: &str) -> Result<Option<(String, String)>> {
        let Some((repository, _asset_name)) = browsers::github_release(self.browser) else {
            bail!(
                "Browser {} has no GitHub release channel; cannot verify the installer",
                self.browser.key
            );
        };
        let endpoint = format!("https://api.github.com/repos/{repository}/releases/tags/{version}");
        let release = http::request_json(&endpoint)?;

        let assets = release.get("assets").and_then(serde_json::Value::as_array);
        for asset in assets.into_iter().flatten() {
            let candidate = asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if candidate != url {
                continue;
            }
            return match http::asset_digest(asset) {
                Some(digest) => Ok(Some(("sha256".to_string(), digest))),
                None => {
                    log::warn(format!(
                        "Release asset for {version} has no published digest; integrity NOT verified"
                    ));
                    Ok(None)
                }
            };
        }

        bail!(
            "Release {version} of {repository} has no asset at {url}. \
             Check that --version matches the release tag and --url points at that release."
        )
    }

    fn verify_toolchain(&mut self) -> Result<()> {
        let verified = manifest::verify(
            &self.bin_dir,
            &[browsers::INJECTOR_SOURCE_NAME, browsers::PORTABLE_DLL_NAME],
        )?;
        self.libportable_version = verified.libportable_version.clone();
        github_output::write(&[
            ("libportable_version", verified.libportable_version),
            (
                "hardening_revision",
                browsers::HARDENING_REVISION.to_string(),
            ),
        ]);
        Ok(())
    }

    fn download(&mut self) -> Result<PathBuf> {
        fs::create_dir_all(&self.temp_dir)
            .with_context(|| format!("creating {}", self.temp_dir.display()))?;
        let installer_path = self.temp_dir.join(&self.installer_name);

        if self.browser.key == "firefox" {
            let version = self.version.clone().unwrap_or_default();
            let digest = self.firefox_expected_digest(&version)?;
            self.expected_installer_digest = Some(digest);
        } else if self.expected_installer_digest.is_none() {
            // auto-version 那条路径在解析时已经把 digest 记下了；这里只管
            // 「工作流显式给了 --version/--url」的情况。
            if let (Some(version), Some(url)) = (self.version.clone(), self.url.clone()) {
                self.expected_installer_digest = self.github_expected_digest(&version, &url)?;
            }
        }

        let reusable = fs::metadata(&installer_path)
            .map(|meta| meta.len() > 0)
            .unwrap_or(false);
        if reusable {
            log::info(format!(
                "Installer already present, reusing: {}",
                installer_path.display()
            ));
        } else {
            let url = self.url.clone().unwrap_or_default();
            log::info(format!("Downloading {url} ..."));
            http::download_file(&url, &installer_path, 3)?;
            let size = fs::metadata(&installer_path)?.len();
            log::info(format!(
                "Downloaded {} ({size} bytes)",
                installer_path.display()
            ));
        }

        self.verify_installer(&installer_path)?;
        Ok(installer_path)
    }

    fn verify_installer(&self, installer_path: &Path) -> Result<()> {
        let Some((algorithm, expected)) = &self.expected_installer_digest else {
            log::warn("No published digest available for this installer; integrity NOT verified.");
            return Ok(());
        };

        let actual = tools::file_digest(installer_path, algorithm)?;
        if &actual != expected {
            fs::remove_file(installer_path).ok();
            bail!(
                "Installer {} mismatch — refusing to build.\n  expected {expected}\n  actual   {actual}\n\
                 The download does not match the digest published upstream.",
                algorithm.to_uppercase()
            );
        }

        log::info(format!(
            "Installer {} verified against the upstream digest.",
            algorithm.to_uppercase()
        ));
        Ok(())
    }

    fn extract(&mut self, installer_path: &Path) -> Result<PathBuf> {
        let extract_dir = self.temp_dir.join("extracted");
        if extract_dir.exists() {
            fs::remove_dir_all(&extract_dir)
                .with_context(|| format!("clearing {}", extract_dir.display()))?;
        }
        fs::create_dir_all(&extract_dir)?;

        log::info(format!("Extracting {} ...", installer_path.display()));
        let seven_zip = self.seven_zip()?;
        tools::run_seven_zip(
            &seven_zip,
            &[
                "x".to_string(),
                installer_path.display().to_string(),
                format!("-o{}", extract_dir.display()),
                "-y".to_string(),
            ],
            None,
            "Extraction",
        )?;

        tools::remove_named_files(&extract_dir, "setup.exe");

        if self.output_dir.exists() {
            fs::remove_dir_all(&self.output_dir)
                .with_context(|| format!("clearing {}", self.output_dir.display()))?;
        }
        fs::create_dir_all(&self.output_dir)?;

        let source_core = self.find_core_dir(&extract_dir)?;
        let target_core = self.output_dir.join(self.browser.folder_name);
        log::info(format!(
            "Moving browser files: {} -> {}",
            source_core.display(),
            target_core.display()
        ));
        fs::rename(&source_core, &target_core).with_context(|| {
            format!(
                "moving {} to {}",
                source_core.display(),
                target_core.display()
            )
        })?;

        if !target_core.join(self.browser.exe_name).exists() {
            bail!(
                "{} not found in the extracted files: {}",
                self.browser.exe_name,
                target_core.display()
            );
        }
        Ok(target_core)
    }

    fn find_core_dir(&self, extract_dir: &Path) -> Result<PathBuf> {
        let direct = extract_dir.join("core");
        if direct.join(self.browser.exe_name).exists() {
            return Ok(direct);
        }

        let wanted = self.browser.exe_name.to_lowercase();
        let found = collect_files(extract_dir)
            .into_iter()
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_lowercase() == wanted)
            })
            .and_then(|path| path.parent().map(Path::to_path_buf));

        found.ok_or_else(|| {
            anyhow!(
                "Could not locate {} in the extracted installer.",
                self.browser.exe_name
            )
        })
    }

    fn inject(&mut self, core_dir: &Path) -> Result<()> {
        log::info("Injecting portable runtime ...");
        let portable_dir = self
            .portable_dir
            .clone()
            .ok_or_else(|| anyhow!("--portable is required when building"))?;

        let mut copied = 0;
        // 只取顶层文件：Python 版用的是 `portable_path.glob("*")` 再筛 is_file()。
        // 递归会把子目录里的同名文件拍平到程序根目录，悄悄覆盖掉别的东西。
        let mut entries: Vec<PathBuf> = fs::read_dir(&portable_dir)
            .with_context(|| format!("reading {}", portable_dir.display()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect();
        entries.sort();
        for item in entries {
            let Some(name) = item.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if browsers::is_blocked_config_file(name) {
                continue;
            }
            fs::copy(&item, core_dir.join(name))
                .with_context(|| format!("copying {}", item.display()))?;
            copied += 1;
        }
        log::info(format!(
            "Copied {copied} configuration file(s) from {}",
            portable_dir.display()
        ));

        fs::copy(
            self.bin_dir.join(browsers::PORTABLE_DLL_NAME),
            core_dir.join(browsers::PORTABLE_DLL_NAME),
        )
        .context("copying the portable runtime")?;

        // 成品要再分发 libportable 的运行时，它的文档和许可跟着走。
        for name in [
            browsers::UPSTREAM_README_NAME,
            browsers::UPSTREAM_LICENSE_NAME,
        ] {
            let source = self.bin_dir.join(name);
            if source.exists() {
                fs::copy(&source, core_dir.join(name))
                    .with_context(|| format!("copying {}", source.display()))?;
            }
        }

        let injector = core_dir.join(browsers::INJECTOR_RUN_NAME);
        fs::copy(self.bin_dir.join(browsers::INJECTOR_SOURCE_NAME), &injector)
            .context("copying the injector")?;

        log::info(format!("Running injection: {} -dll", injector.display()));
        let output = Command::new(&injector)
            .arg("-dll")
            .current_dir(core_dir)
            .output()
            .with_context(|| format!("running {}", injector.display()))?;

        if output.status.success() {
            log::info("Injection reported success.");
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let message = if stderr.is_empty() { stdout } else { stderr };
            let message = if message.is_empty() {
                format!("return code {}", output.status.code().unwrap_or(-1))
            } else {
                message
            };

            if self.options.allow_injection_warning {
                log::warn(format!(
                    "Injection reported a problem (continuing because of --allow-injection-warning): {message}"
                ));
            } else {
                bail!("Injection failed: {message}");
            }
        }

        self.cleanup_injection_tools(core_dir);
        self.ensure_portable_ini(core_dir)
    }

    fn cleanup_injection_tools(&self, core_dir: &Path) {
        let Ok(entries) = fs::read_dir(core_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            let unwanted = (name.starts_with("upcheck") && name.ends_with(".exe"))
                || (name.starts_with("setdll") && name.ends_with(".exe"))
                || name == "portable32.dll";
            if unwanted && fs::remove_file(&path).is_err() {
                log::warn(format!("Could not remove {}", path.display()));
            }
        }
    }

    fn ensure_portable_ini(&self, core_dir: &Path) -> Result<()> {
        let target = core_dir.join("portable.ini");
        if target.exists() {
            return Ok(());
        }

        for fallback in [
            core_dir.join(browsers::EXAMPLE_INI_NAME),
            self.bin_dir.join(browsers::EXAMPLE_INI_NAME),
        ] {
            if fallback.exists() {
                log::warn(format!(
                    "No portable.ini supplied; falling back to {}",
                    fallback.display()
                ));
                fs::copy(&fallback, &target)?;
                return Ok(());
            }
        }

        bail!("No portable.ini found in the portable directory and no example available.")
    }

    /// 把「自我更新」从产物里彻底拿掉。
    ///
    /// 便携层挂在 mozglue.dll 的导入表上，谁替换那个文件，谁就顺手把便携化也拿走了：
    /// 下一次启动用户数据会静默写回 %APPDATA%。上游更新器正是这样的行动者，所以这里
    /// 删更新器本体，而不是只请求浏览器别去更新——策略能被改，文件不存在没有绕过面。
    fn harden(&self, core_dir: &Path) -> Result<()> {
        let removed = strip_app_update_tooling(core_dir)?;
        log::info(format!(
            "Removed app-update tooling: {}",
            if removed.is_empty() {
                "(nothing to remove)".to_string()
            } else {
                removed.join(", ")
            }
        ));

        let target = core_dir.join(browsers::POLICIES_RELPATH);
        let existing = match fs::read_to_string(&target) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                // 读不出来就当没有会静默丢掉上游自带的策略项，宁可先喊一声。
                log::warn(format!(
                    "Could not read {} ({error}); rewriting it without the vendor entries.",
                    target.display()
                ));
                None
            }
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            &target,
            policies_with_app_update_disabled(existing.as_deref()),
        )
        .with_context(|| format!("writing {}", target.display()))?;
        log::info(format!(
            "Wrote {} (DisableAppUpdate).",
            browsers::POLICIES_RELPATH
        ));
        Ok(())
    }

    /// 断言加固的两半真的都在。
    fn verify_hardening(&self, core_dir: &Path) -> Result<()> {
        let target = core_dir.join(browsers::POLICIES_RELPATH);
        if !target.is_file() {
            bail!(
                "{} is missing; app updates would stay enabled.",
                browsers::POLICIES_RELPATH
            );
        }
        let text =
            fs::read_to_string(&target).with_context(|| format!("reading {}", target.display()))?;
        if !app_update_disabled(&text) {
            bail!(
                "{} does not disable app updates.",
                browsers::POLICIES_RELPATH
            );
        }

        let leftovers = app_update_leftovers(core_dir);
        if !leftovers.is_empty() {
            bail!(
                "App-update tooling survived hardening: {}\n\
                 An updater inside the package would replace the injected module and break portability.",
                leftovers.join(", ")
            );
        }

        log::info("Verified: app-update tooling absent, DisableAppUpdate policy present.");
        Ok(())
    }

    fn verify_injection(&self, core_dir: &Path) -> Result<()> {
        if !core_dir.join(browsers::PORTABLE_DLL_NAME).exists() {
            bail!(
                "{} is missing from {}",
                browsers::PORTABLE_DLL_NAME,
                core_dir.display()
            );
        }

        let wanted = browsers::PORTABLE_DLL_NAME.to_lowercase();
        let mut checked: HashSet<PathBuf> = HashSet::new();
        let mut carriers: Vec<String> = Vec::new();

        let scan = |path: &Path, carriers: &mut Vec<String>, checked: &mut HashSet<PathBuf>| {
            if checked.contains(path) || !path.is_file() {
                return;
            }
            checked.insert(path.to_path_buf());
            let imports_runtime = pe::imported_dlls(path)
                .map(|names| names.iter().any(|name| name.to_lowercase() == wanted))
                .unwrap_or(false);
            if imports_runtime {
                if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                    carriers.push(name.to_string());
                }
            }
        };

        scan(
            &core_dir.join(browsers::INJECTION_CARRIER),
            &mut carriers,
            &mut checked,
        );
        scan(
            &core_dir.join(self.browser.exe_name),
            &mut carriers,
            &mut checked,
        );

        if carriers.is_empty() {
            let mut candidates: Vec<PathBuf> = fs::read_dir(core_dir)
                .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
                .unwrap_or_default();
            candidates.sort();
            for candidate in candidates {
                let is_pe = candidate
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("exe")
                            || extension.eq_ignore_ascii_case("dll")
                    });
                let small_enough = fs::metadata(&candidate)
                    .map(|meta| meta.len() <= browsers::MAX_PE_SCAN_BYTES)
                    .unwrap_or(false);
                if is_pe && small_enough {
                    scan(&candidate, &mut carriers, &mut checked);
                }
            }
        }

        if carriers.is_empty() {
            let name = core_dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            bail!(
                "No module in {name} imports {}; the package would not be portable.\n\
                 Expected {} to be patched by the injector.",
                browsers::PORTABLE_DLL_NAME,
                browsers::INJECTION_CARRIER
            );
        }

        log::info(format!(
            "Verified: {} import(s) {}.",
            carriers.join(", "),
            browsers::PORTABLE_DLL_NAME
        ));
        Ok(())
    }

    /// portable.ini 里 portableDataPath 指向的目录，相对浏览器目录。
    fn portable_data_path(&self, core_dir: &Path) -> PathBuf {
        let mut configured = browsers::DEFAULT_PROFILE_PATH.to_string();

        if let Ok(text) = fs::read_to_string(core_dir.join("portable.ini")) {
            for raw in text.lines() {
                let line = raw.trim();
                if line.starts_with(';') {
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                if key.trim().eq_ignore_ascii_case("portabledatapath") && !value.trim().is_empty() {
                    configured = value.trim().to_string();
                    break;
                }
            }
        }

        tools::normalize_path(&core_dir.join(configured))
    }

    fn smoke_test(&mut self) -> Result<()> {
        if self.options.skip_smoke_test {
            log::warn(
                "Smoke test skipped (--skip-smoke-test); portability was NOT verified at runtime.",
            );
            return Ok(());
        }

        let stage = self.temp_dir.join("smoketest");
        if stage.exists() {
            fs::remove_dir_all(&stage)?;
        }
        copy_tree(&self.output_dir, &stage)?;

        let core_dir = stage.join(self.browser.folder_name);
        let exe_path = core_dir.join(self.browser.exe_name);
        let profile_dir = self.portable_data_path(&core_dir);

        let appdata = std::env::var("APPDATA")
            .ok()
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let before = appdata
            .as_ref()
            .map(|path| collect_directory_names(path))
            .unwrap_or_default();
        let program_dir_before = snapshot_files(&core_dir);

        log::info(format!(
            "Smoke test: launching {} headless (expecting a profile at {}) ...",
            self.browser.exe_name,
            profile_dir.display()
        ));

        let mut child = Command::new(&exe_path)
            .args(["-headless", "-no-remote", "about:blank"])
            .current_dir(&core_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("launching {}", exe_path.display()))?;

        let mut created = false;
        let deadline = Instant::now() + Duration::from_secs(self.options.smoke_test_timeout);
        while Instant::now() < deadline {
            if profile_dir.is_dir() && tools::dir_has_files(&profile_dir) {
                created = true;
                break;
            }
            if child.try_wait().ok().flatten().is_some() && profile_dir.is_dir() {
                created = tools::dir_has_files(&profile_dir);
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }

        stop_process(&mut child);

        let after = appdata
            .as_ref()
            .map(|path| collect_directory_names(path))
            .unwrap_or_default();
        let appeared: Vec<String> = after.difference(&before).cloned().collect();

        if !created {
            let detail = if appeared.is_empty() {
                String::new()
            } else {
                format!(
                    " New %APPDATA% entries during the run: {}.",
                    appeared.join(", ")
                )
            };
            bail!(
                "Smoke test failed: no profile appeared at {} within {}s.\n\
                 The portable runtime is not redirecting user data, so this package is not portable.{detail}",
                profile_dir.display(),
                self.options.smoke_test_timeout
            );
        }

        if !appeared.is_empty() {
            log::warn(format!(
                "Smoke test: new %APPDATA% entries appeared during the run: {}",
                appeared.join(", ")
            ));
        }

        let mutated = diff_snapshot(&program_dir_before, &snapshot_files(&core_dir));
        if !mutated.is_empty() {
            bail!(
                "Smoke test failed: the browser wrote into its own program directory:\n  {}\n\
                 The portable hook lives in that directory, so any writer there can break portability.",
                mutated.join("\n  ")
            );
        }

        log::info(format!(
            "Smoke test passed: profile data went to {} and the program directory stayed unchanged.",
            profile_dir.display()
        ));

        fs::remove_dir_all(&stage).ok();
        Ok(())
    }

    fn generate_launcher(&self) -> Result<()> {
        if let Some(launcher) = &self.options.launcher {
            if launcher.exists() {
                log::info(format!(
                    "Using launcher from the browser repository: {}",
                    launcher.display()
                ));
                let name = launcher.file_name().unwrap_or_default();
                fs::copy(launcher, self.output_dir.join(name))
                    .with_context(|| format!("copying {}", launcher.display()))?;
                return Ok(());
            }
        }

        log::info("No launcher supplied; generating a default 开始.bat");
        let content = launcher_content(
            self.browser.folder_name,
            self.browser.display,
            self.browser.exe_name,
        );

        fs::write(self.output_dir.join("开始.bat"), content)
            .context("writing the default launcher")?;
        Ok(())
    }

    fn create_archive(&self) -> Result<PathBuf> {
        let version = self.version.clone().unwrap_or_default();
        let archive_name = format!("{}_{version}.7z", self.browser.display);
        let archive_path = self.workspace.join(&archive_name);
        fs::remove_file(&archive_path).ok();

        log::info(format!("Creating archive {archive_name} ..."));
        let seven_zip = self
            .seven_zip
            .clone()
            .ok_or_else(|| anyhow!("7-Zip was never resolved"))?;
        tools::run_seven_zip(
            &seven_zip,
            &[
                "a".to_string(),
                archive_path.display().to_string(),
                "*".to_string(),
                "-mx9".to_string(),
            ],
            Some(&self.output_dir),
            "Archiving",
        )?;

        let digest = tools::file_digest(&archive_path, "sha256")?;
        let checksum_name = format!("{archive_name}.sha256");
        fs::write(
            self.workspace.join(&checksum_name),
            format!("{digest}  {archive_name}\n"),
        )
        .context("writing the checksum file")?;

        let size_mb = fs::metadata(&archive_path)?.len() as f64 / (1024.0 * 1024.0);
        log::info(format!(
            "Archive created: {} ({size_mb:.1} MiB)",
            archive_path.display()
        ));
        log::info(format!("SHA-256: {digest}"));

        github_output::write(&[
            ("artifact_path", archive_name.clone()),
            ("artifact_name", archive_name.clone()),
            ("artifact_sha256", digest.clone()),
            ("checksum_path", checksum_name),
            ("version", version),
        ]);

        Ok(archive_path)
    }

    fn cleanup(&self) {
        if self.options.keep_temp {
            log::info(format!(
                "Keeping temporary directory: {}",
                self.temp_dir.display()
            ));
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.temp_dir) {
            if self.temp_dir.exists() {
                log::warn(format!(
                    "Could not clean up {}: {error}",
                    self.temp_dir.display()
                ));
            }
        }
    }
}
