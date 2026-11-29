# Rust 构建引擎

`crates/gecko-builder/` 是 `build.py` 的 Rust 版：同一套流程（解析版本 → 校验注入二进制
→ 下载 → 解包 → 注入 → 加固 → 导入表校验 → 加固校验 → 启动实测 → 打包），同一个 CLI 契约，同一批
`GITHUB_OUTPUT` 变量。

**当前状态：两条路径并存。** 三个浏览器仓库的可复用工作流仍然调用 `python build.py`，
Rust 引擎先在本地和对照验收里跑，等对照门禁全绿、引擎包发布流程就绪之后再切换。

## 为什么要有它

不是为了性能，也不是为了少装一次 Python，而是为了两件具体的事：

1. **出包门禁变成可测的代码。** 原先「是否需要重建」是工作流里一段 PowerShell：
   `last_version.txt` 只记浏览器版本号，libportable 自己升级时子仓库会一直判定
   「没变化」，新组件到不了用户手里。这段逻辑现在在 `check` 子命令里，有单元测试。
2. **为图形构建器留路。** 只要引擎还是一个 Python 脚本，本机 GUI 就得依赖用户装
   Python；编译成单个 exe 之后，GUI 才能像 ChromiumPortable 那样连引擎一起发出去。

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
```

| Python | Rust |
| --- | --- |
| `python build.py --browser X --auto-version --check-only` | `gecko-builder check --browser X` |
| `python build.py --browser X --auto-version --portable D --launcher F` | `gecko-builder build --browser X --auto-version --portable D --launcher F` |
| `--workspace / --bin-dir / --seven-z-path / --keep-temp / --skip-smoke-test / --smoke-test-timeout / --allow-injection-warning` | 同名同义 |

`check` 与 `--check-only` 做的事一样（解析版本 + 校验 `bin/manifest.json`，因为门禁要比较的三个事实里
有一个就是便携化组件版本），只是 `check` 会按事件名判断这次要不要出包。`build` 多一个 `--marker`，构建成功后
写入出包记录。

`distribution/policies.json` 的字节数由两侧严格对齐（键按字母序、纯 LF、末尾一个换行）：Python 用
`json.dumps(..., indent=2, sort_keys=True)` 加显式 `newline="\n"`，Rust 用 `serde_json` 的 pretty 输出。
这条对齐是给迁移验收的「解包后逐文件对照」用的，别单独改一侧。

## 门禁契约

`last_version.txt` 的内容是 `浏览器版本|便携化组件版本|加固版本`，例如 `12.21.3|v9.0.10|h1`。第三段是引擎里
`HARDENING_REVISION` 的值，改了防自我更新加固的做法就要 +1。

- 定时任务：三个事实都没变 → `should_build=false`（`build_reason=no_update`）；
  任一变了，或记录还不存在 → 构建（`update` / `first_run`）。
- 手动触发、push、`workflow_dispatch`：一律构建，`build_reason` 就是事件名。
- 旧格式（只有版本号，或只有前两段）会被判定为需要重建一次，把记录升成新格式。
- 记录**在构建成功后**才写：构建失败时旧记录不动，下一次定时任务自然重试。

`check` 输出的 `GITHUB_OUTPUT`：`should_build`、`build_reason`、`marker`、
`libportable_version`、`hardening_revision`，另有 `resolved_version` / `resolved_url` / `browser_display`。
`build` 沿用既有的一整组：`resolved_*`、`version`、`url`、`browser_display`、
`libportable_version`、`artifact_path`、`artifact_name`、`artifact_sha256`、
`checksum_path`。这些名字是三个子仓库 workflow 的真实依赖，迁移时一个都没改。

## 验收

`crates/gecko-builder/tests/fixtures/golden.json` 是**用 Python 版现算**出来的对照记录，
不是手写的期望值：注入二进制的导入表、默认 `开始.bat` 的字节与 SHA-256。再生方式是

    python tools/regen_golden.py

它调用 Python 版的 `pe_imported_dlls` 与 `BrowserBuilder.generate_launcher` 现算。`bin/` 一换
（`tools/sync_libportable.py` 每日同步 libportable）这份记录就过期，`engine-ci` 的导入表对照会红，
所以同步脚本写完 `manifest.json` 之后会自动重算一次——**别手动改 golden.json**，改了就说明有人在
绕过对照。

`cargo test` 覆盖：导入表逐字节对照、默认启动器逐字节对照、`bin/manifest.json` 校验
（含被篡改时必须拒绝）、门禁判断矩阵（定时/手动/旧格式/libportable 升级/加固升级）、
加固（更新器剥离、策略合并、程序目录指纹差分）、SHA512SUMS 查找、安装包 URL、路径工具。

`cargo fmt --check` + `cargo clippy --all-targets --locked -- -D warnings` + `cargo test --locked`
由 `.github/workflows/engine-ci.yml` 在 push 与 PR 时跑。

## 与 Python 版的三处有意差异

1. **默认 `开始.bat` 的行尾。** Python 的 `Path.write_text()` 在 Windows 上会把 `\n`
   再翻译一次，写出来的是 `\r\r\n`（每行多一个 CR，全文件 20 处）。Rust 版按源码本意
   写 `\r\n`。差别只有这些 CR，已由 `python_sha256` / `python_extra_cr` 两个字段在
   golden 里钉住。注意这只影响**没有随包提供启动器**时的兜底路径，三个浏览器仓库都会
   传 `--launcher 开始.bat`。
2. **出包记录的写入时机。** Python 版在构建前就把 `last_version.txt` 写好，
   构建失败也不会退还；Rust 版改到构建成功之后。
3. **`.sha256` 的行尾。** Python 的 `write_text()` 在 Windows 上写出 CRLF，Rust 写 LF。
   校验工具两种都吃，但发布资产的字节不同，逐文件对照时不要把它算成回归。

## 切换（还没做）

先记住两件事，照抄命令会踩：

- **`check` 只读记录，不写。** 写 `last_version.txt` 的是 `build`（`builder.rs` 里构建成功之后）。
  所以门禁那一步不能整个换成 `check`——否则记录永远停在旧值，定时任务天天判成需要重建。
  正确切法：`check --marker last_version.txt` 只负责判断，写记录留给 `build --marker …`。
- **`check` 不收 `--auto-version` / `--portable`。** 它是「解析版本 + 校验 bin/ + 判定」三合一，
  把 `build-portable.yml` 里那行 `python build.py --auto-version …` 原样改名会直接报未知参数。

步骤：

1. 新增 `release-engine.yml`：打 tag 时构建引擎包挂 Release。**包内必须带 `bin/`**——引擎只在
   exe 同级的 `bin/` 或 `CARGO_MANIFEST_DIR/../../bin` 找注入二进制，缺了整个构建直接失败。
   同时出 windows 包（构建用）和 linux 包（`watch-upstream.yml` 判定用，省掉每条腿各编译一次）。
2. `build-portable.yml` 里删掉 `checkout Gecko-Portable` + `setup-python` + `pip install` 三步，
   改成从 Release 下载引擎包并校验 `.sha256`，`python builder/build.py …` 换成 `gecko-builder.exe …`。
   同时要改的还有：门禁那一步（见上）、`python-version` 输入（变成死输入）、
   `builder_sha`（现在靠 `git -C builder rev-parse HEAD`，换成引擎包后没有 git 仓库，
   发行说明里那条提交链接要改指引擎 tag）、以及 `steps.resolve.outputs.*` 那 8 处引用
   （`check` 一步同时产出 `resolve` 与 `version-check` 两组变量，必须统一指到一个 step）。
3. `builder-ref` 的默认值现在是 `main`（分支名）。切包时三个子仓库都没显式传它，
   **要连同默认值一起改**，否则会去下载 tag `main` 的资产，404。
4. 三个子仓库把 `builder-ref` 指向引擎 tag，并行跑一两天，逐条对照解包后的目录树
   （压缩包本身字节必然不同，比的是解开后的树）。`distribution/policies.json` 与默认
   `开始.bat` 的字节差异必须为零，那一层已经由 golden 钉住。
5. 对照零差异之后再删 `build.py`、`tools/sync_libportable.py`（同步工具要继续的话只留提取逻辑）、
   `requirements.txt`。注意删之前得先给三处找替代：`validate.yml`（语法 + 版本解析自检）、
   `sync-libportable.yml`（每日同步）、`tools/regen_golden.py`（直接 `import build` 算对照记录）。
   还要把 README / `docs/usage.md` / `docs/extend.md` 里的 Python 命令换掉。
