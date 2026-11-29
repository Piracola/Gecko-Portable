//! 金标准对照：期望值全部由 Python 版 build.py 现算并记录在 fixtures/golden.json，
//! 迁移后的实现必须与该记录逐字节一致。
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use gecko_builder::{browsers, builder, gate, manifest, pe, tools};
use serde::Deserialize;

#[derive(Deserialize)]
struct Golden {
    pe_imports: BTreeMap<String, PeCase>,
    launchers: BTreeMap<String, LauncherCase>,
}

#[derive(Deserialize)]
struct PeCase {
    sha256: String,
    imports: Vec<String>,
}

#[derive(Deserialize)]
struct LauncherCase {
    text: String,
    sha256: String,
    python_sha256: String,
    python_extra_cr: usize,
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn golden() -> Golden {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden.json");
    let text = fs::read_to_string(&path).expect("reading golden.json");
    serde_json::from_str(&text).expect("parsing golden.json")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-tmp")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("creating scratch dir");
    dir
}

fn digest_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn pe_import_tables_match_the_python_engine() {
    let root = repository_root();
    for (relative, expected) in golden().pe_imports {
        let path = root.join(&relative);
        let bytes = fs::read(&path).expect("reading PE sample");
        assert_eq!(
            digest_hex(&bytes),
            expected.sha256,
            "{relative} changed, the recorded import table is stale"
        );
        assert_eq!(
            pe::imported_dlls(&path).expect("reading imports"),
            expected.imports,
            "{relative} import table differs from the Python engine"
        );
    }
}

#[test]
fn default_launcher_matches_the_python_engine() {
    let golden = golden();
    for browser in browsers::BROWSERS {
        let expected = &golden.launchers[browser.key];
        let content =
            builder::launcher_content(browser.folder_name, browser.display, browser.exe_name);

        assert_eq!(content, expected.text);
        assert_eq!(digest_hex(content.as_bytes()), expected.sha256);

        // 已知偏差：Python 的 write_text 在 Windows 上把 \n 又翻译了一次，写出来的是
        // \r\r\n（每个换行多一个 CR）。Rust 版按源码本意写 \r\n，这里把那条记录钉住，
        // 证明两者的差别只有这些 CR。
        let python_bytes = content.replace("\r\n", "\r\r\n");
        assert_eq!(digest_hex(python_bytes.as_bytes()), expected.python_sha256);
        assert_eq!(content.matches("\r\n").count(), expected.python_extra_cr);
    }
}

#[test]
fn manifest_verifies_the_vendored_binaries() {
    let bin_dir = repository_root().join("bin");
    let verified = manifest::verify(
        &bin_dir,
        &[browsers::INJECTOR_SOURCE_NAME, browsers::PORTABLE_DLL_NAME],
    )
    .expect("verifying the shipped manifest");
    // 数个数会随 libportable 往 bin/ 多塞一个文件就失效，认名字才守得住「清单覆盖了
    // 真正随包发出去的东西」这条意图。`bin/` 里唯一不在清单里的是
    // `LICENSE-libportable.txt`——它随包发出去，但从来没被校验过。
    let mut names = verified.file_names.clone();
    names.sort();
    assert_eq!(
        names,
        [
            "README",
            "portable(example).ini",
            "portable64.dll",
            "upcheck64.exe"
        ]
    );
    assert!(verified.libportable_version.starts_with('v'));
}

#[test]
fn manifest_refuses_a_tampered_binary() {
    let bin_dir = scratch("manifest-tamper").join("bin");
    let source = repository_root().join("bin");
    fs::create_dir_all(&bin_dir).expect("creating bin dir");
    for entry in fs::read_dir(&source).expect("reading bin/") {
        let path = entry.expect("dirent").path();
        if path.is_file() {
            let name = path.file_name().expect("file name");
            fs::copy(&path, bin_dir.join(name)).expect("copying bin file");
        }
    }

    let victim = bin_dir.join(browsers::PORTABLE_DLL_NAME);
    let mut bytes = fs::read(&victim).expect("reading portable64.dll");
    bytes[1024] ^= 0xff;
    fs::write(&victim, bytes).expect("writing tampered dll");

    let error = manifest::verify(
        &bin_dir,
        &[browsers::INJECTOR_SOURCE_NAME, browsers::PORTABLE_DLL_NAME],
    )
    .expect_err("a tampered binary must be refused");
    assert!(
        error.to_string().contains("SHA-256 mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn gate_skips_only_when_all_facts_are_unchanged() {
    let current = gate::Marker::new("158.0", "v9.0.10", "h1");
    let dir = scratch("gate");
    let marker_path = dir.join("last_version.txt");

    let decision = gate::decide("schedule", Some(&marker_path), &current).expect("deciding");
    assert!(decision.should_build);
    assert_eq!(decision.reason, "first_run");

    gate::write(&marker_path, &current).expect("writing marker");
    assert_eq!(
        fs::read_to_string(&marker_path).expect("reading marker"),
        "158.0|v9.0.10|h1"
    );

    let decision = gate::decide("schedule", Some(&marker_path), &current).expect("deciding");
    assert!(!decision.should_build);
    assert_eq!(decision.reason, "no_update");

    let bumped = gate::Marker::new("158.0", "v9.0.11", "h1");
    let decision = gate::decide("schedule", Some(&marker_path), &bumped).expect("deciding");
    assert!(decision.should_build, "a libportable bump must rebuild");
    assert_eq!(decision.reason, "update");

    let hardened = gate::Marker::new("158.0", "v9.0.10", "h2");
    let decision = gate::decide("schedule", Some(&marker_path), &hardened).expect("deciding");
    assert!(
        decision.should_build,
        "a hardening bump must rebuild, or shipped packages never receive it"
    );
    assert_eq!(decision.reason, "update");
}

#[test]
fn gate_rebuilds_on_manual_runs_and_legacy_markers() {
    let current = gate::Marker::new("158.0", "v9.0.10", "h1");
    let dir = scratch("gate-legacy");
    let marker_path = dir.join("last_version.txt");

    for event in ["workflow_dispatch", "push", "repository_dispatch"] {
        let decision = gate::decide(event, Some(&marker_path), &current).expect("deciding");
        assert!(decision.should_build, "{event} must always build");
        assert_eq!(decision.reason, event);
    }

    for legacy in ["158.0", "158.0|v9.0.10"] {
        fs::write(&marker_path, legacy).expect("writing a legacy marker");
        let decision = gate::decide("schedule", Some(&marker_path), &current).expect("deciding");
        assert!(
            decision.should_build,
            "a legacy marker ({legacy}) must be upgraded once"
        );
        assert_eq!(decision.reason, "update");
    }

    let decision = gate::decide("schedule", None, &current).expect("deciding");
    assert!(decision.should_build);
    assert_eq!(decision.reason, "first_run");
}

#[test]
fn marker_parsing_keeps_unknown_components_apart() {
    assert_eq!(
        gate::Marker::parse("158.0|v9.0.10|h1"),
        gate::Marker::new("158.0", "v9.0.10", "h1")
    );
    assert_eq!(
        gate::Marker::parse(" 158.0|v9.0.10|h1 \r\n"),
        gate::Marker::new("158.0", "v9.0.10", "h1")
    );
    assert_eq!(
        gate::Marker::parse("158.0|v9.0.10"),
        gate::Marker::new("158.0", "v9.0.10", "")
    );
    assert_eq!(
        gate::Marker::parse("\u{feff}158.0"),
        gate::Marker::new("158.0", "", "")
    );
    assert_ne!(
        gate::Marker::parse("158.0"),
        gate::Marker::new("158.0", "v9.0.10", "h1")
    );
    assert_eq!(
        gate::Marker::new("158.0", "v9.0.10", "h1").encode(),
        "158.0|v9.0.10|h1"
    );
}

#[test]
fn firefox_sums_lookup_picks_the_requested_language() {
    let text = "aaaa  win64/en-US/Firefox Setup 158.0.exe\n\
                bbbb  win64/zh-CN/Firefox Setup 158.0.exe\n";
    assert_eq!(
        builder::parse_sums(text, "win64/zh-CN/Firefox Setup 158.0.exe"),
        Some("bbbb".to_string())
    );
    assert_eq!(
        builder::parse_sums(text, "win64/ja/Firefox Setup 158.0.exe"),
        None
    );
}

#[test]
fn firefox_installer_url_is_stable() {
    assert_eq!(
        builder::firefox_installer_url("158.0", "zh-CN"),
        "https://download-installer.cdn.mozilla.net/pub/firefox/releases/158.0/win64/zh-CN/\
         Firefox%20Setup%20158.0.exe"
    );
}

#[test]
fn path_helpers_normalise_and_detect_content() {
    assert_eq!(
        tools::normalize_path(Path::new("C:/a/b/../c/./d")),
        PathBuf::from("C:/a/c/d")
    );

    let dir = scratch("profile");
    assert!(!tools::dir_has_files(&dir));
    fs::create_dir_all(dir.join("nested")).expect("creating nested dir");
    assert!(!tools::dir_has_files(&dir));
    fs::write(dir.join("nested/prefs.js"), b"//").expect("writing a file");
    assert!(tools::dir_has_files(&dir));
}

#[test]
fn browser_table_matches_the_python_engine() {
    let keys: Vec<&str> = browsers::BROWSERS
        .iter()
        .map(|browser| browser.key)
        .collect();
    assert_eq!(keys, vec!["firefox", "floorp", "zen"]);
    assert_eq!(
        browsers::lookup("Firefox").expect("case-insensitive").key,
        "firefox"
    );
    assert!(browsers::lookup("chrome").is_err());
    assert!(browsers::is_blocked_config_file("UpCheck64.EXE"));
    assert!(!browsers::is_blocked_config_file("portable.ini"));
}

#[test]
fn github_release_channels_match_the_python_engine() {
    // 与 build.py 的 GITHUB_RELEASES 一致：仓库和资产名写错就解析不到安装包，
    // 也拿不到 digest（Floorp / Zen 的安装包校验全靠它）。
    let floorp = browsers::lookup("floorp").expect("floorp");
    assert_eq!(
        browsers::github_release(floorp),
        Some((
            "Floorp-Projects/Floorp",
            "floorp-windows-x86_64.installer.exe"
        ))
    );
    let zen = browsers::lookup("zen").expect("zen");
    assert_eq!(
        browsers::github_release(zen),
        Some(("zen-browser/desktop", "zen.installer.exe"))
    );
    // Firefox 走 Mozilla 的 CDN，没有 GitHub 渠道。
    assert_eq!(
        browsers::github_release(browsers::lookup("firefox").unwrap()),
        None
    );
}

#[test]
fn hardening_strips_app_update_tooling() {
    let dir = scratch("harden");
    fs::write(dir.join("updater.exe"), b"stub").expect("writing updater");
    fs::write(dir.join("precomplete"), b"remove \"xul.dll\"").expect("writing precomplete");
    fs::write(dir.join("mozglue.dll"), b"carrier").expect("writing carrier");
    fs::create_dir_all(dir.join("uninstall")).expect("creating uninstall");
    fs::write(dir.join("uninstall/helper.exe"), b"stub").expect("writing helper");

    let removed = builder::strip_app_update_tooling(&dir).expect("stripping");

    assert!(!dir.join("updater.exe").exists());
    assert!(!dir.join("precomplete").exists());
    assert!(!dir.join("uninstall").exists());
    assert!(
        dir.join("mozglue.dll").exists(),
        "the injection carrier must survive"
    );
    assert!(removed.iter().any(|name| name == "updater.exe"));
    assert!(removed.iter().any(|name| name == "uninstall/"));
    assert!(builder::app_update_leftovers(&dir).is_empty());

    fs::write(dir.join("updater.exe"), b"stub").expect("writing updater again");
    assert_eq!(
        builder::app_update_leftovers(&dir),
        vec!["updater.exe".to_string()]
    );
}

#[test]
fn policies_keep_vendor_entries_and_disable_app_update() {
    let text = builder::policies_with_app_update_disabled(None);
    assert!(builder::app_update_disabled(&text));
    assert!(text.ends_with('\n'));
    // 逐字节钉住：Python 侧用 json.dumps(indent=2, sort_keys=True) + 显式 LF 写同一个
    // 文件，两条路径的产物要能逐文件对照，差一个字节就算迁移失败。
    assert_eq!(
        text,
        "{\n  \"policies\": {\n    \"DisableAppUpdate\": true\n  }\n}\n"
    );

    // 上游 policy 文件常带 BOM，读的时候必须剥掉，否则整份 vendor 策略会被静默丢弃。
    let bom = "\u{feff}{\"policies\":{\"DisableTelemetry\":true}}";
    let merged_bom = builder::policies_with_app_update_disabled(Some(bom));
    assert!(
        merged_bom.contains("DisableTelemetry"),
        "a BOM must not swallow vendor entries: {merged_bom}"
    );

    let vendor = r#"{"policies":{"DisableTelemetry":true,"DisableAppUpdate":false}}"#;
    let merged = builder::policies_with_app_update_disabled(Some(vendor));
    assert!(builder::app_update_disabled(&merged));
    assert!(
        merged.contains("DisableTelemetry"),
        "vendor entries must survive: {merged}"
    );

    let broken = builder::policies_with_app_update_disabled(Some("not json"));
    assert!(builder::app_update_disabled(&broken));

    assert!(!builder::app_update_disabled(r#"{"policies":{}}"#));
    assert!(!builder::app_update_disabled(""));
}

#[test]
fn program_directory_snapshot_notices_every_kind_of_write() {
    let dir = scratch("snapshot");
    fs::write(dir.join("keep.dll"), b"one").expect("writing keep");
    fs::write(dir.join("gone.dll"), b"two").expect("writing gone");
    fs::write(dir.join("edit.dll"), b"three").expect("writing edit");
    let before = builder::snapshot_files(&dir);

    fs::write(dir.join("added.dll"), b"four").expect("writing added");
    fs::remove_file(dir.join("gone.dll")).expect("removing gone");
    fs::write(dir.join("edit.dll"), b"three-and-a-bit").expect("rewriting edit");

    let changes = builder::diff_snapshot(&before, &builder::snapshot_files(&dir));
    assert!(
        changes.contains(&"added: added.dll".to_string()),
        "{changes:?}"
    );
    assert!(
        changes.contains(&"removed: gone.dll".to_string()),
        "{changes:?}"
    );
    assert!(
        changes.contains(&"modified: edit.dll".to_string()),
        "{changes:?}"
    );
    assert!(!changes.iter().any(|line| line.contains("keep.dll")));
}

/// 加固清单与加固版本号是**手抄两份**（`build.py` 的一份和 `browsers.rs` 的一份），
/// 没有任何机制保证它们相等。这里把期望值写死：改任何一侧，这个测试都会红，
/// 逼着改的人同时看一眼另一侧。清单内容本身记在 docs/portability.md。
#[test]
fn hardening_list_and_revision_are_pinned() {
    assert_eq!(
        browsers::APP_UPDATE_TOOLING,
        [
            "updater.exe",
            "updater.ini",
            "update-settings.ini",
            "precomplete",
            "removed-files",
            "maintenanceservice.exe",
            "maintenanceservice_installer.exe",
            "update_telemetry.json",
        ]
    );
    assert_eq!(
        browsers::APP_UPDATE_DIRS,
        ["uninstall", "updates", "tobedeleted"]
    );
    assert_eq!(browsers::HARDENING_REVISION, "h1");
    assert_eq!(browsers::POLICIES_RELPATH, "distribution/policies.json");
}
