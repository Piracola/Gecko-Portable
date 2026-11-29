use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use gecko_builder::{browsers, builder, log, sync};

#[derive(Parser)]
#[command(
    name = "gecko-builder",
    about = "Build portable Firefox-family browser packages with libportable.",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 解析版本、校验注入二进制，并判断这次是否需要出包
    Check(CheckArgs),
    /// 下载 → 解包 → 注入 → 校验 → 启动实测 → 打包
    Build(BuildArgs),
    /// 把上游 libportable 的注入二进制搬进 bin/，并记下来源
    SyncLibportable(SyncArgs),
}

fn browser_values() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(browsers::BROWSERS.iter().map(|browser| browser.key))
}

#[derive(Args)]
struct CheckArgs {
    #[arg(long, value_parser = browser_values())]
    browser: String,
    #[arg(long, help = "浏览器版本；不给就用 --auto-version 的行为解析最新版")]
    version: Option<String>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long, default_value = browsers::DEFAULT_FIREFOX_LANG)]
    lang: String,
    /// 记录「浏览器版本|便携化组件版本|加固版本」的文件；定时任务据此跳过
    #[arg(long)]
    marker: Option<PathBuf>,
    /// 触发事件名，默认取 GITHUB_EVENT_NAME；非 schedule 一律重建
    #[arg(long)]
    event_name: Option<String>,
    /// 不论记录如何都判定需要构建
    #[arg(long)]
    force: bool,
    #[arg(long)]
    bin_dir: Option<PathBuf>,
    #[arg(long)]
    seven_z_path: Option<PathBuf>,
}

#[derive(Args)]
struct BuildArgs {
    #[arg(long, value_parser = browser_values())]
    browser: String,
    #[arg(long)]
    version: Option<String>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    auto_version: bool,
    #[arg(long, default_value = browsers::DEFAULT_FIREFOX_LANG)]
    lang: String,
    /// 该浏览器仓库的 portable 配置目录（构建时必填）
    #[arg(long)]
    portable: PathBuf,
    #[arg(long, help = "随包发出的启动器；不给就生成默认的 开始.bat")]
    launcher: Option<PathBuf>,
    #[arg(long, help = "构建工作目录，默认当前目录")]
    workspace: Option<PathBuf>,
    #[arg(long, help = "注入二进制所在目录，默认仓库里的 bin/")]
    bin_dir: Option<PathBuf>,
    #[arg(long)]
    seven_z_path: Option<PathBuf>,
    #[arg(long)]
    keep_temp: bool,
    #[arg(long, help = "跳过构建后的便携性实测（仅调试用）")]
    skip_smoke_test: bool,
    #[arg(long, default_value_t = 120)]
    smoke_test_timeout: u64,
    #[arg(long, help = "注入器返回非零时继续（仅调试用）")]
    allow_injection_warning: bool,
    /// 构建成功后写入的出包记录
    #[arg(long)]
    marker: Option<PathBuf>,
}

#[derive(Args)]
struct SyncArgs {
    /// 只报告上游有没有新版本，不动 bin/
    #[arg(long)]
    check: bool,
    /// 指定上游标签，默认 latest
    #[arg(long)]
    tag: Option<String>,
    #[arg(long)]
    seven_z_path: Option<PathBuf>,
    /// 下载与解压的临时目录，默认 temp_libportable
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// 注入二进制所在目录，默认仓库里的 bin/
    #[arg(long)]
    bin_dir: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Check(args) => builder::check(builder::CheckOptions {
            browser: args.browser,
            version: args.version,
            url: args.url,
            lang: args.lang,
            marker: args.marker,
            event_name: args.event_name,
            force: args.force,
            bin_dir: args.bin_dir,
            seven_z_path: args.seven_z_path,
        }),
        Command::Build(args) => builder::build(builder::Options {
            browser: args.browser,
            version: args.version,
            url: args.url,
            lang: args.lang,
            auto_version: args.auto_version,
            portable: Some(args.portable),
            bin_dir: args.bin_dir,
            launcher: args.launcher,
            workspace: args.workspace,
            seven_z_path: args.seven_z_path,
            keep_temp: args.keep_temp,
            skip_smoke_test: args.skip_smoke_test,
            smoke_test_timeout: args.smoke_test_timeout,
            allow_injection_warning: args.allow_injection_warning,
            marker: args.marker,
        }),
        Command::SyncLibportable(args) => sync::run(&sync::SyncOptions {
            check_only: args.check,
            tag: args.tag,
            seven_z_path: args.seven_z_path,
            workspace: args.workspace,
            bin_dir: args.bin_dir,
        }),
    };

    if let Err(error) = result {
        log::error(format!("Build failed: {error:#}"));
        std::process::exit(1);
    }
}
