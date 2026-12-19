//! 轻量目录变更监听。
//!
//! 内部用一个后台线程 + `FindFirstChangeNotificationW` 等待目录变化，
//! 线程只负责把 `dirty` 标志置位；UI 线程仍通过定时器调用 `take_dirty()`
//! 并执行实际扫描，因此不涉及跨线程更新控件。
//!
//! 相比固定间隔轮询文件时间戳，目录变更通知能在文件下载完成（写入/改名）
//! 的瞬间唤醒扫描，玩家下载后无需等待固定周期。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use winapi::shared::minwindef::{DWORD, FALSE};
use winapi::shared::winerror::WAIT_TIMEOUT;
use winapi::um::fileapi::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use winapi::um::handleapi::INVALID_HANDLE_VALUE;
use winapi::um::synchapi::WaitForMultipleObjects;
use winapi::um::winbase::WAIT_OBJECT_0;
use winapi::um::winnt::{HANDLE, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE};

const WATCH_MASK: DWORD = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
const WAIT_FAILED: DWORD = 0xFFFF_FFFF;

struct Shared {
    stop: AtomicBool,
    dirty: AtomicBool,
}

pub struct FsWatcher {
    shared: Arc<Shared>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FsWatcher {
    pub fn new() -> Self {
        FsWatcher {
            shared: Arc::new(Shared {
                stop: AtomicBool::new(false),
                dirty: AtomicBool::new(true),
            }),
            handle: None,
        }
    }

    /// 启动/重启监听。dirs 为已经展开的实际目录。
    pub fn start(&mut self, dirs: Vec<PathBuf>) {
        self.stop();
        let shared = self.shared.clone();
        self.handle = Some(thread::spawn(move || run_watcher(shared, dirs)));
    }

    /// 取走“有目录发生变化”标志。返回 true 表示应当立即重新扫描。
    pub fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::SeqCst)
    }

    /// 通知后台线程退出并回收。
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            // 线程每次等待最多 200ms，退出很快。
            let _ = h.join();
        }
        self.shared.stop.store(false, Ordering::SeqCst);
    }
}

impl Drop for FsWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wide(path: &PathBuf) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut v: Vec<u16> = path.as_os_str().encode_wide().collect();
    v.push(0);
    v
}

fn run_watcher(shared: Arc<Shared>, dirs: Vec<PathBuf>) {
    // 有效目录的通知句柄。
    let mut handles: Vec<HANDLE> = Vec::new();

    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        let w = wide(dir);
        let h = unsafe { FindFirstChangeNotificationW(w.as_ptr(), FALSE, WATCH_MASK) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            continue;
        }
        handles.push(h);
    }

    if handles.is_empty() {
        // 目录可能尚未创建（例如下载目录被移动）。UI 的低频全量扫描会兜底。
        return;
    }

    let mut alive = vec![true; handles.len()];

    while !shared.stop.load(Ordering::SeqCst) {
        let wait = unsafe {
            WaitForMultipleObjects(handles.len() as DWORD, handles.as_ptr(), FALSE, 200)
        };

        if wait == WAIT_TIMEOUT {
            continue;
        }
        if wait == WAIT_FAILED {
            break;
        }

        let index = wait.wrapping_sub(WAIT_OBJECT_0) as usize;
        if index >= handles.len() || !alive[index] {
            continue;
        }

        shared.dirty.store(true, Ordering::SeqCst);
        // 继续监听该目录；若 FindNext 失败（目录被删除）则关闭并标记失效。
        if unsafe { FindNextChangeNotification(handles[index]) } == 0 {
            unsafe { FindCloseChangeNotification(handles[index]) };
            alive[index] = false;
        }
    }

    for (i, h) in handles.iter().enumerate() {
        if alive[i] {
            unsafe { FindCloseChangeNotification(*h) };
        }
    }
}
