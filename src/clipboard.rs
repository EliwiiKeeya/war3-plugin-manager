//! 剪贴板文件复制/粘贴（CF_HDROP 格式）。
//!
//! 资源管理器可识别 CF_HDROP 格式的文件列表，因此把插件路径以该格式
//! 写入剪贴板后，用户可在目标文件夹直接 Ctrl+V 粘贴；粘贴方向同理。
//! 所有 winapi 调用失败都返回中文错误信息，打开剪贴板时带重试以容忍
//! 其他程序短暂占用剪贴板的情况。

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use winapi::shared::minwindef::{BOOL, DWORD};
use winapi::shared::windef::POINT;
use winapi::um::shellapi::{DragQueryFileW, HDROP};

/// winapi 0.3 未导出该结构体，按 Win32 头本地定义（须 repr(C) 保证内存布局）。
#[repr(C)]
struct DROPFILES {
    pFiles: DWORD,
    pt: POINT,
    fNC: BOOL,
    fWide: BOOL,
}
use winapi::um::winbase::{GlobalAlloc, GlobalFree, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use winapi::um::winnt::HANDLE;
use winapi::um::winuser::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData, CF_HDROP,
};

/// 打开剪贴板，失败时重试若干次（其他程序可能短暂占用）。
fn open_clipboard() -> Result<(), String> {
    for _ in 0..3 {
        // 传 NULL 表示与当前任务关联，无需窗口句柄。
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    Err("打开剪贴板失败，可能被其他程序占用".to_string())
}

/// 把一组文件路径以 CF_HDROP 格式写入剪贴板（资源管理器可粘贴）。
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("没有可复制的文件".to_string());
    }

    // 构造宽字符文件列表：每个路径以 0 结尾，整个列表再以一个 0 结尾（双 null）。
    let mut file_list: Vec<u16> = Vec::new();
    for p in paths {
        file_list.extend(p.as_os_str().encode_wide());
        file_list.push(0);
    }
    file_list.push(0);

    let dropfiles_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = dropfiles_size + file_list.len() * std::mem::size_of::<u16>();

    unsafe {
        // GMEM_MOVEABLE 是剪贴板 SetClipboardData 的要求。
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, total_bytes);
        if hglobal.is_null() {
            return Err("分配剪贴板内存失败".to_string());
        }

        let locked = GlobalLock(hglobal);
        if locked.is_null() {
            GlobalFree(hglobal);
            return Err("锁定剪贴板内存失败".to_string());
        }

        // 写 DROPFILES 头：文件列表紧跟在结构体之后，使用宽字符。
        let mut drop: DROPFILES = std::mem::zeroed();
        drop.pFiles = dropfiles_size as u32;
        drop.pt = POINT { x: 0, y: 0 };
        drop.fNC = 0;
        drop.fWide = 1;
        ptr::write(locked as *mut DROPFILES, drop);

        // 紧跟其后写入宽字符路径列表。
        let data = (locked as *mut u8).add(dropfiles_size) as *mut u16;
        ptr::copy_nonoverlapping(file_list.as_ptr(), data, file_list.len());

        GlobalUnlock(hglobal);

        open_clipboard()?;
        EmptyClipboard();

        // 成功后内存所有权移交给系统，不再释放；失败则自行释放。
        let ok = SetClipboardData(CF_HDROP, hglobal as HANDLE);
        CloseClipboard();

        if ok.is_null() {
            GlobalFree(hglobal);
            return Err("写入剪贴板失败".to_string());
        }
    }

    Ok(())
}

/// 从剪贴板读取 CF_HDROP 文件列表。没有文件时返回 Ok(空 Vec)。
pub fn paste_files() -> Result<Vec<PathBuf>, String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            return Ok(Vec::new());
        }

        open_clipboard()?;

        let handle = GetClipboardData(CF_HDROP);
        if handle.is_null() {
            CloseClipboard();
            return Ok(Vec::new());
        }

        let hdrop = handle as HDROP;

        // iFile = 0xFFFFFFFF 时返回文件数量。
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, ptr::null_mut(), 0);
        let mut paths = Vec::with_capacity(count as usize);

        for i in 0..count {
            // 先传 NULL 缓冲区取得所需长度（不含结尾 null）。
            let len = DragQueryFileW(hdrop, i, ptr::null_mut(), 0);
            let mut buf = vec![0u16; (len + 1) as usize];
            DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..end]);
            paths.push(PathBuf::from(s));
        }

        CloseClipboard();
        Ok(paths)
    }
}
