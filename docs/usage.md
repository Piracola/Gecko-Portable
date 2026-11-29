# 本地使用与构建流程

面向维护者。普通用户请直接从 [Releases](https://github.com/Piracola/Gecko-Portable/releases) 相关的浏览器成品仓库下载。

## 前置依赖

| 依赖 | 说明 |
| --- | --- |
| Rust 工具链 | `cargo build --release` 出 `target\release\gecko-builder.exe` |
| 7-Zip | 需要能调用 `7z`，或用 `--seven-z-path` 指定 |

## 常用命令

```powershell
cargo build --release
$exe = ".\target\release\gecko-builder.exe"

# 解析最新版本和下载地址，并校验 bin/ 里的注入二进制，不下载、不打包（最快的冒烟检查）
& $exe check --browser firefox --marker last_version.txt

# 完整构建
& $exe build --browser firefox --auto-version `
  --portable "..\Firefox Portable\portable" `
  --launcher "..\Firefox Portable\开始.bat"

# 构建中文版 Firefox
& $exe build --browser firefox --auto-version --lang zh-CN `
  --portable "..\Firefox Portable\portable"
```

## 参数说明

`check` 和 `build` 两个子命令参数分开，`build` 独有的在后面标注。

| 参数 | 作用 |
| --- | --- |
| `--browser` | 浏览器标识：`firefox`、`floorp`、`zen` |
| `--auto-version` | 自动解析最新版本和安装包地址（仅 `build`；`check` 一直在解析） |
| `--version` / `--url` | 手动指定版本号和安装包地址 |
| `--lang` | Firefox 安装包语言，默认 `en-US`，可用 `zh-CN` 等 |
| `--portable` | 浏览器仓库里存放 `portable.ini` 的目录（仅 `build`） |
| `--launcher` | 要打进成品的启动脚本（仅 `build`） |
| `--marker` | 出包记录 `last_version.txt`：`check` 只读，`build` 成功后写入 |
| `--bin-dir` | 注入二进制目录，默认是本仓库的 `bin/` |
| `--workspace` | 构建工作目录，默认当前目录 |
| `--seven-z-path` | `7z.exe` 路径 |
| `--keep-temp` | 保留 `temp_build/`，方便排查（仅 `build`） |
| `--smoke-test-timeout` | 便携性实测的等待秒数，默认 120（仅 `build`） |
| `--skip-smoke-test` | 跳过便携性实测（仅调试用） |
| `--allow-injection-warning` | 注入返回非 0 时继续（仅调试用） |

最后两个参数会跳过安全网，正式构建不要使用。

## 构建流程

`gecko-builder build` 的完整流程，带 ✅ 的是会让构建直接失败的校验点：

| 步骤 | 说明 |
| --- | --- |
| 1. 解析版本 | Firefox 查 Mozilla `firefox_versions.json`，Floorp / Zen 查 GitHub Releases API |
| 2. ✅ 校验注入二进制 | 对照 `bin/manifest.json` 逐个核对 SHA-256，不符就拒绝构建 |
| 3. 下载安装包 | 带重试，写入临时文件后再改名，避免半截文件被当成完整下载 |
| 4. ✅ 校验安装包 | Firefox 比对官方 `SHA512SUMS`，Floorp / Zen 比对 GitHub 发布的 asset digest |
| 5. 解包 | 用 7-Zip 解开安装包，定位浏览器主目录 |
| 6. 注入便携化 | 复制 `portable.ini` 和 `portable64.dll`，运行 `upcheck.exe -dll` |
| 7. 移除自我更新 | 删掉 `updater.exe` 等更新器文件，写 `distribution/policies.json` 的 `DisableAppUpdate` |
| 8. ✅ 校验注入结果 | 读取 `mozglue.dll` 的 PE 导入表，确认 `portable64.dll` 真的被写了进去 |
| 9. ✅ 校验加固 | 策略里 `DisableAppUpdate` 为 true，更新器文件一个不剩 |
| 10. 复制启动脚本 | 使用浏览器仓库自带的 `开始.bat` |
| 11. ✅ 便携性实测 | 无头启动一次，确认用户数据写进了便携目录而不是 `%APPDATA%`，且程序目录没有被写 |
| 12. 打包 | 生成 `<Browser>_<版本>.7z` 和同名 `.sha256` 校验文件 |

第 11 步是整套流程里最重要的一环。注入工具返回 0 只代表「导入表改写成功」，不代表浏览器真的便携。这一步会把成品复制一份、实际启动，然后检查配置文件里 `PortableDataPath` 指定的目录是否真的产生了用户数据。**未注入的浏览器不会创建这个目录**，所以这个检查能真正拦住「注入静默失效」这类最伤用户的问题。

同一步还会对比启动前后的程序目录文件指纹。便携层挂在程序目录里的 `mozglue.dll` 上，任何往程序目录写东西的进程都可能把它冲掉——这正是 2026-11 Floorp 那次事故的成因。不变量与失效机理见 [portability.md](./portability.md)。

## 校验与溯源

| 环节 | 保障方式 |
| --- | --- |
| 官方安装包 | 与上游公布的哈希逐字节比对，不符直接终止 |
| 注入二进制 | `bin/manifest.json` 记录上游仓库、release 标签、归档 SHA-256 和逐文件 SHA-256，每次构建都重新核对 |
| 构建器版本 | 每次构建都把用的引擎包标签写进发行说明，事后可以精确复现 |
| 成品 | 发行说明里附 SHA-256，并随包上传 `.sha256` 文件 |

### bin/ 目录

`bin/` 存放注入用的二进制，全部来自 [adonais/libportable](https://github.com/adonais/libportable) 的正式发布：

```text
bin/
├── manifest.json              来源与哈希清单
├── upcheck64.exe              注入器
├── portable64.dll             便携化运行时（会随成品一起分发）
├── portable(example).ini      上游配置模板（浏览器仓库没提供配置时兜底）
├── README                     上游说明文档（随成品分发）
└── LICENSE-libportable.txt    上游许可证（随成品分发）
```

### 同步上游

仓库里有每周运行的 [Sync libportable](../.github/workflows/sync-libportable.yml) 工作流：发现上游新版本会**自动下载、校验、更新 `bin/` 并提交推送**，同时关闭相关 issue。成品是否真的便携，仍由各浏览器仓库构建时的注入校验 + 无头实测把关。

本地也可手动同步：

```powershell
# 查看是否有新版本
& $exe sync-libportable --check

# 同步到指定版本（会重新下载、校验、更新 bin/ 和 manifest.json）
& $exe sync-libportable --tag v9.0.12
```

自动同步后，主仓库的每日检查（`watch-upstream.yml`）会发现「便携化组件版本」这一段变了，从而派发三个浏览器仓库重建；也可以手动触发一次，提前确认便携性校验通过。

## 构建产物

```text
Firefox_153.0.7z          成品压缩包
Firefox_153.0.7z.sha256   校验文件
```

在 GitHub Actions 中还会写出这些输出变量：

| 输出变量 | 含义 |
| --- | --- |
| `resolved_version` / `resolved_url` | 解析到的版本和安装包地址 |
| `browser_display` | 浏览器显示名，用于 Release 标题 |
| `artifact_name` / `artifact_path` | 成品压缩包文件名 |
| `artifact_sha256` | 成品的 SHA-256 |
| `checksum_path` | `.sha256` 校验文件名 |
| `libportable_version` | 本次使用的 libportable 版本 |

## 常见问题

### 找不到 7-Zip

确认能直接运行 `7z`，或手动指定：`--seven-z-path "C:\Program Files\7-Zip\7z.exe"`。

### 注入二进制哈希不符

说明 `bin/` 里的文件和 `manifest.json` 对不上。如果是你主动更新了上游版本，请用 `gecko-builder sync-libportable --tag <版本>` 重新生成清单，而不是手工改哈希。

### 便携性实测失败

成品启动后没有在便携目录产生用户数据，说明这个包不便携，不应该发布。常见原因是浏览器大版本更新后 libportable 的 hook 失效，需要等上游更新。排查时可以加 `--keep-temp` 保留中间文件。

### 用户报「用着用着就不便携了」

先查两件事：

1. 程序目录里 `mozglue.dll` 的导入表还有没有 `portable64.dll`；
2. `%APPDATA%\<浏览器名>`（如 `%APPDATA%\Floorp`）是不是最近才出现的。

两个都命中，说明便携层被上游的自我更新覆盖掉了——这正是加固步骤存在的原因。处理方式是把程序目录整个换成本次构建的产物，保留 `Profiles\`。机理见 [portability.md](./portability.md)。

如果加固步骤真的删错了东西导致浏览器起不来，日志里那行 `Removed app-update tooling: …` 会列出删掉的每一条，对一遍就知道是不是删过头了；不要靠加白名单绕过，先把误删的名字从 `APP_UPDATE_TOOLING` / `APP_UPDATE_DIRS` 里去掉。

### GitHub API 限流

匿名调用 GitHub API 每小时只有 60 次配额。CI 里工作流已经自动传入 `GITHUB_TOKEN`；本地调试如果撞到限流：

```powershell
$env:GITHUB_TOKEN = (gh auth token)
```
