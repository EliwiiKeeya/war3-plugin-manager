use crate::config;
use std::io::Write;
use std::sync::{Mutex, MutexGuard};

/// 界面日志最多保留的行数，避免长时间运行占用过多内存。
const MAX_LINES: usize = 1000;

#[derive(Default)]
struct LogBuffer {
    lines: Vec<String>,
    /// 每次追加/清空递增，界面据此判断是否需要重绘日志面板。
    version: u64,
}

static BUFFER: Mutex<LogBuffer> = Mutex::new(LogBuffer {
    lines: Vec::new(),
    version: 0,
});

fn lock() -> MutexGuard<'static, LogBuffer> {
    // 日志锁只保护内存缓冲，即使某次写入 panic 也不影响后续记录。
    BUFFER.lock().unwrap_or_else(|e| e.into_inner())
}

/// 写入一条操作日志：同时追加到内存缓冲（底部日志面板）和磁盘文件。
pub fn append(line: &str) {
    let entry = format!("{}: {}", config::now_display().replace('-', "/"), line);

    {
        let mut buf = lock();
        buf.lines.push(entry.clone());
        if buf.lines.len() > MAX_LINES {
            let overflow = buf.lines.len() - MAX_LINES;
            buf.lines.drain(..overflow);
        }
        buf.version += 1;
    }

    let _ = std::fs::create_dir_all(config::app_dir());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config::log_path())
    {
        let _ = write!(file, "{}\r\n", entry);
    }
}

/// 当前日志版本号；与上一次绘制时的版本不同才需要刷新界面。
pub fn version() -> u64 {
    lock().version
}

/// 取当前内存中的日志副本（最新的在最后）。
pub fn snapshot() -> Vec<String> {
    lock().lines.clone()
}

/// 清空界面日志缓冲，不删除磁盘上的历史日志。
pub fn clear() {
    let mut buf = lock();
    buf.lines.clear();
    buf.version += 1;
}

pub fn open_in_notepad() {
    let _ = std::fs::create_dir_all(config::app_dir());
    let _ = std::process::Command::new("notepad.exe")
        .arg(config::log_path())
        .spawn();
}
