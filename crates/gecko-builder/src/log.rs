//! 日志格式与 Python 版逐字符一致（`%(asctime)s - %(levelname)s - %(message)s`），
//! 新旧引擎的 Actions 日志可以直接对读。
use chrono::Local;

fn stamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S,%3f").to_string()
}

pub fn info(message: impl AsRef<str>) {
    println!("{} - INFO - {}", stamp(), message.as_ref());
}

pub fn warn(message: impl AsRef<str>) {
    println!("{} - WARNING - {}", stamp(), message.as_ref());
}

pub fn error(message: impl AsRef<str>) {
    eprintln!("{} - ERROR - {}", stamp(), message.as_ref());
}
