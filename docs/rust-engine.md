# Rust 构建引擎

`crates/gecko-builder/` 是全部构建逻辑的唯一实现：解析版本 → 校验注入二进制 → 下载 → 解包 →
注入 → 加固 → 导入表校验 → 加固校验 → 启动实测 → 打包，外加 `sync-libportable`（同步 `bin/`）。
原先的 `build.py`、`tools/sync_libportable.py`、`tools/regen_golden.py` 已全部删除，仓库里没有 Python。

## 为什么当初要迁

不是为了性能，是为了两件具体的事：

1. **出包门禁变成可测的代码。** 原先「是否需要重建」是工作流里一段 PowerShell，
   `last_version.txt` 只记浏览器版本号，libportable 自己升级时子仓库会一直判定「没变化」，
   新组件到不了用户手里。这段逻辑现在在 `check` 子命令里，有单元测试。
2. **为图形构建器留路。** 引擎编译成单个 exe 之后，本机 GUI 才能像 ChromiumPortable 那样
   连引擎一起发出去，不用让用户装 Python。

## 引擎怎么下发

打 `engine-v*` 标签即触发 `.github/workflows/release-engine.yml`，产出两个包：

| 包 | 用途 |
| --- | --- |
| `gecko-builder-windows-x64.zip` | 三个浏览器仓库的构建 |
| `gecko-builder-linux-x64.zip` | `watch-upstream.yml` 的每日判定（省掉每条腿各编译一次） |

包里**只有引擎本身，不带 `bin/`**。`bin/` 是数据（libportable 随时可能升级），跟着仓库提交走：
消费方 `actions/checkout` 出 `bin/`，再用 `--bin-dir` 指过去。把它塞进引擎包，就得为了一个 DLL
重新发一次引擎，版本和数据的节奏会互相拖。

两个包都附 `.zip.sha256`，消费方校验后再用。

## 怎么跑

```powershell
# 依赖：Rust 工具链、7-Zip（system PATH 或 --seven-z-path）
cargo build --release

# 冒烟检查：解析版本 + 校验 bin/，并判断这次要不要出包
.\target\release\gecko-builder.exe check --browser firefox --marker last_version.txt

# 完整构建
.\target\release\gecko-builder.exe build --browser firefox --auto-version `
  --portable "..\Firefox Portable\portable" `
  --launcher "..\Firefox Portable\开始.bat"

# 同步注入二进制
.\target\release\gecko-builder.exe sync-libportable --check
.\target\release\gecko-builder.exe sync-libportable --tag v9.0.12
```

`check` 是「解析版本 + 校验 `bin/manifest.json` + 判定要不要出包」三合一：门禁要比较的三个事实里
有一个就是便携化组件版本，所以它绕不开 `bin/`。**`check` 不写记录**，写 `last_version.txt` 的是
`build`（构建成功之后）。`check` 也不收 `--auto-version` / `--portable`——版本解析它一直做。

## 门禁契约

`last_version.txt` 的内容是 `浏览器版本|便携化组件版本|加固版本`，例如 `12.21.3|v9.0.12|h1`。第三段是
`HARDENING_REVISION`，改了防自我更新加固的做法就要 +1。

- 定时任务：三个事实都没变 → `should_build=false`（`build_reason=no_update`）；
  任一变了，或记录还不存在 → 构建（`update` / `first_run`）。
- 手动触发、push、`workflow_dispatch`：一律构建，`build_reason` 就是事件名。
- 旧格式（只有版本号，或只有前两段）会被判定为需要重建一次，把记录升成新格式。
- 记录**在构建成功后**才写：构建失败时旧记录不动，下一次定时任务自然重试。

`check` 输出的 `GITHUB_OUTPUT`：`should_build`、`build_reason`、`marker`、
`libportable_version`、`hardening_revision`，另有 `resolved_version` / `resolved_url` / `browser_display`。
`build` 沿用既有的一整组：`resolved_*`、`version`、`url`、`browser_display`、
`libportable_version`、`artifact_path`、`artifact_name`、`artifact_sha256`、
`checksum_path`。这些名字是三个子仓库 workflow 的真实依赖。

## 验收

`crates/gecko-builder/tests/fixtures/golden.json` 是 Python 版还在时**现算**出来的对照记录，
现在**冻结**为历史证据：默认 `开始.bat` 的字节与 SHA-256 仍按它逐字节核对（含 Python 侧多出来的
那些 CR）。注入二进制的导入表不再对照——`bin/` 随 libportable 升级就会变，而记录已无从再生；
改为直接解析 `bin/` 里的真实 PE，守住解析器没坏。**别手动改 golden.json**，改了就说明有人在绕过对照。

`cargo test` 覆盖：默认启动器逐字节对照、`bin/manifest.json` 校验（含被篡改时必须拒绝）、
PE 解析冒烟、门禁判断矩阵（定时/手动/旧格式/libportable 升级/加固升级）、加固（更新器剥离、
策略合并、程序目录指纹差分）、SHA512SUMS 查找、安装包 URL、GitHub 渠道表、路径工具。

`cargo fmt --check` + `cargo clippy --all-targets --locked -- -D warnings` + `cargo test` + 三个浏览器的
版本解析，由 `.github/workflows/engine-ci.yml` 在 push 与 PR 时跑（ubuntu 跑纯逻辑并打一次 API，
windows 做发布构建）。

## 与已删除的 Python 版的行为差异

这些差异保留下来是因为它们都是**修正**，记在这儿免得有人拿旧日志对不上：

1. **默认 `开始.bat` 的行尾。** Python 的 `Path.write_text()` 在 Windows 上把 `\n` 又翻译一次，
   写出 `\r\r\n`；Rust 按源码本意写 `\r\n`。差别只有那些 CR，已由 `python_sha256` /
   `python_extra_cr` 两个字段在 golden 里钉住。只影响**没有随包提供启动器**时的兜底路径，
   三个浏览器仓库都会传 `--launcher 开始.bat`。
2. **出包记录的写入时机。** 旧版在构建前就把 `last_version.txt` 写好，构建失败也不退还；
   现在改到构建成功之后。
3. **`.sha256` 的行尾。** 旧版在 Windows 上写 CRLF，现在写 LF。校验工具两种都吃。

## 改引擎时的注意

- 引擎包是**消费方钉版本**的（`builder-ref` 默认 `engine-v1`）。改了 `build-portable.yml`
  或引擎行为，要么重打 `engine-v*`，要么把默认值一起改——否则子仓库跑的还是老代码。
  重打同名标签是允许的（`git push -f origin engine-v1`），但那样就失去「钉住就不变」的意义，
  只在修紧急 bug 时这么干。
- `sync-libportable` 会重写 `bin/manifest.json`：字段名、来源信息、每个文件的摘要都与旧 Python 版一致，
  只有 `files` 里的**键序**不同（serde 的 `BTreeMap` 按字母序，旧的按 `VENDORED_FILES` 顺序）。
  所以第一次真同步会产生一次纯重排 diff，那不是回归。`_comment` 里的重建命令已改成
  `gecko-builder sync-libportable --tag <tag>`。
