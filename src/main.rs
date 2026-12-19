#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_snake_case)]

mod config;
mod detect;
mod dialogs;
mod fswatch;
mod installer;
mod log;
mod model;
mod ops;
mod scanner;
mod ui;
mod watcher;
mod clipboard;

// 引用库目标，确保 build.rs 通过 winres 注入的 Win32 资源链接指令随 rlib 传播到二进制。
use war3_plugin_manager as _;

use winapi::shared::minwindef::DWORD;
use winapi::shared::windef::HWND;
use winapi::um::errhandlingapi::GetLastError;
use winapi::um::handleapi::CloseHandle;
use winapi::um::synchapi::CreateMutexW;
use winapi::um::winuser::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
use std::ptr::null_mut;

/// ERROR_ALREADY_EXISTS (0xB7 = 183)，winapi-0.3 未稳定导出，此处硬编码。
const ERROR_ALREADY_EXISTS: DWORD = 183;

/// 单实例守护：若已有实例运行，返回 true（新实例应退出）；否则持有互斥体并返回 false。
fn single_instance_guard() -> bool {
    let name = "War3PluginManager_SingleInstance_Mutex\0";
    let wide: Vec<u16> = name.encode_utf16().collect();
    let h_mutex = unsafe { CreateMutexW(null_mut(), 0, wide.as_ptr()) };
    if h_mutex.is_null() {
        return false;
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_ALREADY_EXISTS {
        // 已有实例持有互斥体，新实例关闭自己的句柄后退出。
        unsafe { CloseHandle(h_mutex) };
        return true;
    }
    // 将互斥体句柄泄漏，随主进程退出由系统自动释放，保证主程序运行期单实例始终有效。
    std::mem::forget(h_mutex);
    false
}

/// 激活已有的主窗口（还原最小化并置顶）。
fn activate_existing_window() {
    let title = "魔兽插件管理器\0";
    let wide: Vec<u16> = title.encode_utf16().collect();
    unsafe {
        let hwnd: HWND = FindWindowW(null_mut(), wide.as_ptr());
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

fn main() {
    if single_instance_guard() {
        activate_existing_window();
        return;
    }
    ui::run();
}
