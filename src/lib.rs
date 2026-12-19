//! 库入口：将生产代码中的监听/扫描逻辑暴露为 pub 接口，供集成测试调用。
//! main.rs 保持薄封装，仅负责启动 UI。

pub use crate::config::Config;
pub use crate::dialogs::confirm_with_checkbox;
pub use crate::fswatch::FsWatcher;
pub use crate::scanner::scan as scan_plugins;
pub use crate::watcher::{scan as sniff_scan, Candidate};

pub mod config;
pub mod dialogs;
pub mod fswatch;
pub mod model;
pub mod scanner;
pub mod watcher;
