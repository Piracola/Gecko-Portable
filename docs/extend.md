# 新增浏览器支持

Firefox 系（Gecko）的浏览器基本都能直接接入。前提是：

1. 基于现代 Gecko，进程会加载 `mozglue.dll`（注入载体）
2. 有可用的 Windows x64 安装包，且能被 7-Zip 解开
3. 允许在许可证范围内重新分发「注入后的」成品

## 接入步骤

在 `crates/gecko-builder/src/browsers.rs` 里补两处：

1. **`BROWSERS` 表**：加上可执行文件名、成品目录名、显示名。

```rust
Browser {
    key: "waterfox",
    display: "Waterfox",
    exe_name: "waterfox.exe",
    folder_name: "Waterfox",
    supports_lang: false,
    ..Browser::DEFAULTS
},
```

2. **解析渠道**：已有两条路，按上游选一条。

- Firefox 走 Mozilla 官方版本表 + CDN 安装包（含多语言），路径在 `builder.rs` 的 `resolve_firefox`。
- Floorp / Zen 走 GitHub Releases + 指定 asset 文件名：在 `browsers.rs` 的 `github_release()` 里
  加一个 `"waterfox" => ("BrowserWorks/Waterfox", "waterfox-setup.exe")` 映射即可，顺带就拿到了
  release 里公布的 asset digest（安装包校验靠它）。

若上游是第三种情况（可预测的下载 URL、自建 feed），仿照 `resolve_firefox` 新写一个分支——但
`resolve_version_and_url` 里必须**按 `browser.key` 认浏览器**，不要用「有没有 GitHub 渠道」来判断，
否则新浏览器漏配渠道时会静默拿 Firefox 的地址去构建。

## 新建浏览器仓库

浏览器专属配置不要塞进本仓库。新建一个仓库，放进三样东西：

```text
portable/portable.ini     便携化配置（可从兄弟仓库复制后微调）
开始.bat                  创建快捷方式的启动脚本
.github/workflows/*.yml   调用可复用工作流
```

工作流示例：

```yaml
jobs:
  build:
    permissions:
      contents: write
      actions: write
    uses: Piracola/Gecko-Portable/.github/workflows/build-portable.yml@main
    with:
      browser: waterfox
      release-notes-url: 'https://github.com/BrowserWorks/Waterfox/releases/tag/{version}'
```

| 输入参数 | 默认值 | 说明 |
| --- | --- | --- |
| `browser` | 必填 | `BROWSERS` 里的标识 |
| `lang` | `en-US` | 安装包语言（仅 `supports_lang` 的浏览器有效） |
| `release-notes-url` | 空 | 上游发行说明地址，`{version}` 会被替换成版本号 |
| `builder-ref` | `engine-v1` | 引擎包所挂的 Release 标签 |
| `keep-workflow-runs` | `10` | 保留的历史运行记录条数 |

想要完全可复现的构建，把 `builder-ref` 钉在一个引擎标签上（默认就是）：

```yaml
    with:
      browser: waterfox
      builder-ref: engine-v1
```

（可复用工作流内部拿不到自身所在的提交，`github.job_workflow_sha` 在这个场景下是空的，所以要显式传一次。
`uses:` 仍然指 `@main`：那是工作流定义，`builder-ref` 决定用哪一版引擎二进制。）

## 验收清单

新浏览器上线前至少确认：

- [ ] `gecko-builder check` 能解析出正确的版本和安装包 URL（它同时会校验 `bin/manifest.json`）
- [ ] 安装包能被 7-Zip 解开，且能找到 `exe_name`
- [ ] 注入后 PE 导入表校验通过
- [ ] 加固校验通过：**这个浏览器的更新器文件名确认会被删掉**（抄一份目录清单，看 `updater*.exe`、
      `update-settings.ini`、`precomplete`、`uninstall/` 之类有没有漏网的；漏了就补进
      `APP_UPDATE_TOOLING` / `APP_UPDATE_DIRS`）
- [ ] 删完更新器后浏览器能正常启动（这就是加固步骤之后那一次实测的意义）
- [ ] 便携性实测通过（`Profiles/` 有数据，`%APPDATA%` 没被写入，程序目录启动前后无改动）
- [ ] 若上游公布了哈希，已接入安装包校验
- [ ] 已写好 `portable.ini` 与 `开始.bat`
- [ ] 已在 `engine-ci.yml` 的版本解析循环里加上新标识

注意加固清单是**跨浏览器共用**的：删掉 `updater.exe` 对 Firefox / Floorp / Zen 都是对的，但如果你接入的浏览器把
同名文件用在别处，就会误删。加固之后那次实测能兜住「删到起不来」，**兜不住「起得来、用几分钟才崩」**——它一看到
`Profiles\` 有数据就收工了。所以新浏览器第一次接入时，别只看构建绿灯，自己开一会儿用一下。机理见
[portability.md](./portability.md)。

## 候选浏览器清单

哪些 Gecko 衍生浏览器值得接入、难度如何，见 [gecko-browsers.md](./gecko-browsers.md)。
