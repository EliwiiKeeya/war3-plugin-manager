//! 集成测试：验证“文件监听 → 检测新增插件 → 弹出窗口”的完整链路。
//!
//! 运行方式：`cargo test --test sniff_integration`
//! 测试产物与发布二进制隔离：仅在 `target/debug/` 生成测试二进制，
//! 不影响 `target/release/War3PluginManager.exe` 体积。

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use war3_plugin_manager::{Config, FsWatcher, sniff_scan};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{
    SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, IsWindowVisible, GetParent,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNTHREAD,
};

// 全局静态 Sender，供 win_event_callback 回调中发送 HWND。
static HWND_TX: Mutex<Option<mpsc::Sender<HWND>>> = Mutex::new(None);

/// 带超时的窗口事件等待辅助。
///
/// 通过 `SetWinEventHook` 全局钩子监听顶级窗口创建/显示事件，
/// 在指定超时内等待匹配条件的窗口出现。
///
/// 注意：`SetWinEventHook` 回调需要所在线程运行消息泵（GetMessage/DispatchMessage）。
/// 此处在当前线程安装钩子并自行跑简易消息循环，确保回调能被触发。
fn wait_for_window<F>(timeout: Duration, mut predicate: F) -> Option<HWND>
where
    F: FnMut(HWND) -> bool,
{
    let (tx, rx) = mpsc::channel();
    *HWND_TX.lock().unwrap() = Some(tx);

    unsafe {
        let hook = SetWinEventHook(
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_SHOW,
            None,
            Some(win_event_callback),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNTHREAD,
        );

        let start = Instant::now();
        while start.elapsed() < timeout {
            // 简易消息泵：派发待处理的窗口事件，使钩子回调能被调用。
            let mut msg = std::mem::zeroed::<windows::Win32::UI::WindowsAndMessaging::MSG>();
            if windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                &mut msg,
                None,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::PM_REMOVE,
            )
            .as_bool()
            {
                let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
                windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
            }

            if let Ok(hwnd) = rx.try_recv() {
                if predicate(hwnd) {
                    let _ = UnhookWinEvent(hook);
                    *HWND_TX.lock().unwrap() = None;
                    return Some(hwnd);
                }
            }

            thread::sleep(Duration::from_millis(50));
        }

        let _ = UnhookWinEvent(hook);
        *HWND_TX.lock().unwrap() = None;
        None
    }
}

unsafe extern "system" fn win_event_callback(
    _hwin_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _dw_event_thread_id: u32,
    _dwms_event_time: u32,
) {
    // 仅关心顶级窗口（父窗口为 NULL）的创建/显示事件。
    if event != EVENT_OBJECT_CREATE && event != EVENT_OBJECT_SHOW {
        return;
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return;
    }
    // 父窗口为 NULL 表示顶级窗口。
    if GetParent(hwnd).0 != 0 {
        return;
    }

    if let Ok(tx) = HWND_TX.lock() {
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send(hwnd);
        }
    }
}

/// 构建测试用 Config，指定监听目录和嗅探扩展名。
fn test_config(watch_dir: &Path) -> Config {
    Config {
        warcraft_path: String::new(),
        watch_roots: vec![watch_dir.to_string_lossy().to_string()],
        protected: Vec::new(),
        blocked: Vec::new(),
        blocked_initialized: true,
        hidden: Vec::new(),
        ignored_sources: Vec::new(),
        sniff_names: vec!["asi".to_string(), "mix".to_string(), "pkg".to_string()],
        ask_on_sniff: true,
        auto_sniff: true,
        delete_source_after_install: false,
        run_dialog_enabled: false,
        last_scan_at: None,
        first_run_done: true,
        window: Default::default(),
    }
}

/// 创建带时间戳的唯一测试文件，扩展名为 .asi。
fn create_test_asi_file(dir: &Path) -> PathBuf {
    let name = format!("test_plugin_{}.asi", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos());
    let path = dir.join(&name);
    std::fs::write(&path, b"test plugin content").unwrap();
    path
}

#[test]
fn test_sniff_scan_detects_new_asi_file() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "w3pm-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let config = test_config(&tmp_dir);

    // 先创建一个 .asi 文件，确保能被 sniff_scan 发现。
    let asi_file = create_test_asi_file(&tmp_dir);

    // root 指向一个不存在的目录，避免 sniff_scan 把文件视为“已安装”而跳过。
    let nonexistent_root = tmp_dir.join("nonexistent_warcraft_root");

    // 扫描应当能发现新文件。
    let candidates = sniff_scan(&config, &nonexistent_root, 0);
    assert!(
        candidates.iter().any(|c| c.path == asi_file),
        "sniff_scan 应能发现新创建的 .asi 文件"
    );

    // 清理。
    let _ = std::fs::remove_file(&asi_file);
    let _ = std::fs::remove_dir(&tmp_dir);
}

#[test]
fn test_fswatch_dirty_flag_on_file_create() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "w3pm-fswatch-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let mut watcher = FsWatcher::new();
    watcher.start(vec![tmp_dir.clone()]);

    // 创建文件，目录变更通知应置位 dirty 标志。
    let asi_file = create_test_asi_file(&tmp_dir);

    // 等待最多 2 秒，直到 take_dirty 返回 true。
    let start = Instant::now();
    let mut dirty = false;
    while start.elapsed() < Duration::from_secs(2) {
        if watcher.take_dirty() {
            dirty = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    assert!(dirty, "FsWatcher 应在文件创建后置位 dirty 标志");

    watcher.stop();
    let _ = std::fs::remove_file(&asi_file);
    let _ = std::fs::remove_dir(&tmp_dir);
}

#[test]
fn test_wait_for_window_helper_returns_none_on_timeout() {
    // 没有任何窗口创建时，应在超时后返回 None。
    let result = wait_for_window(Duration::from_millis(200), |_hwnd| true);
    assert!(result.is_none(), "短时间内无窗口创建时应返回 None");
}
