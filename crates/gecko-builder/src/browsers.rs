use anyhow::{bail, Result};

pub const INJECTOR_SOURCE_NAME: &str = "upcheck64.exe";
pub const INJECTOR_RUN_NAME: &str = "upcheck.exe";
pub const PORTABLE_DLL_NAME: &str = "portable64.dll";
pub const EXAMPLE_INI_NAME: &str = "portable(example).ini";
pub const UPSTREAM_README_NAME: &str = "README";
pub const UPSTREAM_LICENSE_NAME: &str = "LICENSE-libportable.txt";

/// libportable 补的是 mozglue.dll——Firefox 系每个进程启动时都会加载它，
/// 所以校验导入表要看这个模块，而不是启动器 exe。
pub const INJECTION_CARRIER: &str = "mozglue.dll";
pub const MAX_PE_SCAN_BYTES: u64 = 64 * 1024 * 1024;

pub const DEFAULT_FIREFOX_LANG: &str = "en-US";
pub const DEFAULT_PROFILE_PATH: &str = "../Profiles";

/// 注入工具由 bin/ 拥有，不该跟着成品发出去。
pub const CONFIG_COPY_BLOCKLIST: &[&str] = &[
    "upcheck.exe",
    "upcheck32.exe",
    "upcheck64.exe",
    "portable32.dll",
    "portable64.dll",
    "setdll.exe",
    "setdll32.exe",
    "setdll64.exe",
    "injectpe.bat",
];

pub struct Browser {
    pub key: &'static str,
    pub display: &'static str,
    pub exe_name: &'static str,
    pub folder_name: &'static str,
    pub supports_lang: bool,
}

pub const BROWSERS: &[Browser] = &[
    Browser {
        key: "firefox",
        display: "Firefox",
        exe_name: "firefox.exe",
        folder_name: "Firefox",
        supports_lang: true,
    },
    Browser {
        key: "floorp",
        display: "Floorp",
        exe_name: "floorp.exe",
        folder_name: "Floorp",
        supports_lang: false,
    },
    Browser {
        key: "zen",
        display: "Zen",
        exe_name: "zen.exe",
        folder_name: "Zen",
        supports_lang: false,
    },
];

pub fn lookup(key: &str) -> Result<&'static Browser> {
    let wanted = key.to_lowercase();
    match BROWSERS.iter().find(|browser| browser.key == wanted) {
        Some(browser) => Ok(browser),
        None => bail!("Unsupported browser: {key}"),
    }
}

/// GitHub 发布渠道：仓库 + Windows 安装包资产名。Firefox 走 Mozilla 的 CDN，不在这里。
pub fn github_release(browser: &Browser) -> Option<(&'static str, &'static str)> {
    match browser.key {
        "floorp" => Some((
            "Floorp-Projects/Floorp",
            "floorp-windows-x86_64.installer.exe",
        )),
        "zen" => Some(("zen-browser/desktop", "zen.installer.exe")),
        _ => None,
    }
}

pub fn is_blocked_config_file(name: &str) -> bool {
    CONFIG_COPY_BLOCKLIST
        .iter()
        .any(|blocked| name.eq_ignore_ascii_case(blocked))
}

/// 便携版的不变量：程序目录在运行时只读。谁能改写它，谁就能把 mozglue.dll 上的
/// 注入点一起冲掉——上游的自我更新器正是这样一个改写者，它整目录替换程序文件，
/// 之后便携化运行时不再被加载，用户数据静默跑回 %APPDATA%。所以这里把更新通道
/// 从产物里物理移除（本表），再让企业策略声明「不更新」（POLICIES_RELPATH）。
/// 策略是体验层（别天天提示有更新），删除才是保障层：文件不存在就没有绕过面。
pub const APP_UPDATE_TOOLING: &[&str] = &[
    "updater.exe",
    "updater.ini",
    "update-settings.ini",
    "precomplete",
    "removed-files",
    "maintenanceservice.exe",
    "maintenanceservice_installer.exe",
    "update_telemetry.json",
];
pub const APP_UPDATE_DIRS: &[&str] = &["uninstall", "updates", "tobedeleted"];

/// 便携化加固的版本号。改了加固内容就要 +1，出包门禁把它当成第三个事实，
/// 否则已发布的旧包永远不会因为加固升级而重建。
pub const HARDENING_REVISION: &str = "h1";
pub const POLICIES_RELPATH: &str = "distribution/policies.json";
