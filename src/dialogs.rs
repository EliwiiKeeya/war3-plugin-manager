//! 带“以后不再提示”勾选框的系统任务对话框。
//!
//! 直接调用 `TaskDialogIndirect`（comctl32 v6，Win7 起可用），
//! 相比 NWG 的 `modal_message`：
//! 1. 支持勾选框（#19）；
//! 2. 指定 `TDF_POSITION_RELATIVE_TO_WINDOW` 并在弹出前把主窗口提到前台，
//!    避免只听到提示音却看不到窗口（#19 的窗口被遮挡问题）。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use winapi::shared::minwindef::{BOOL, FALSE, TRUE, UINT};
use winapi::shared::windef::HWND;
use winapi::um::commctrl::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TDCBF_NO_BUTTON, TDCBF_YES_BUTTON,
    TDN_CREATED, TDF_POSITION_RELATIVE_TO_WINDOW, TDF_SIZE_TO_CONTENT,
    TDF_VERIFICATION_FLAG_CHECKED, TD_INFORMATION_ICON, TD_WARNING_ICON,
};
use winapi::um::processthreadsapi::GetCurrentThreadId;
use winapi::um::winuser::{
    AttachThreadInput, BringWindowToTop, FlashWindowEx, FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG,
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SetForegroundWindow, SetWindowPos,
    ShowWindow, SWP_NOSIZE, SWP_NOMOVE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW, HWND_TOPMOST,
};

/// 任务对话框回调：创建时把对话框本身提到最前。
/// 仅对 owner 调 SetForegroundWindow 不足以保证对话框可见（#19），
/// 必须在 TDN_CREATED 拿到对话框自己的 HWND 后再置顶一次。
unsafe extern "system" fn dialog_callback(
    hwnd: HWND,
    msg: u32,
    _wparam: usize,
    _lparam: isize,
    _ref_data: isize,
) -> i32 {
    if msg == TDN_CREATED {
        // Win7 的前台锁定会让后台进程的 SetForegroundWindow 静默失败。
        // 临时附着当前前台线程的输入队列，使本线程获得前台激活资格。
        let foreground = GetForegroundWindow();
        let foreground_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, ptr::null_mut())
        };
        let current_thread = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, TRUE) != 0;

        ShowWindow(hwnd, SW_SHOW);
        BringWindowToTop(hwnd);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(hwnd);

        if attached {
            AttachThreadInput(current_thread, foreground_thread, FALSE);
        }
    }
    0 // S_OK
}
pub struct ConfirmResult {
    /// 用户点击“是”。
    pub confirmed: bool,
    /// 用户关闭对话框（X / Esc），本次不做选择。
    pub cancelled: bool,
    /// 勾选框是否被勾选（“以后不再提示”）。
    pub dont_ask_again: bool,
}

fn wide(text: &str) -> Vec<u16> {
    let mut v: Vec<u16> = OsStr::new(text).encode_wide().collect();
    v.push(0);
    v
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }

        // 先附着到前台线程的输入队列，使本线程获得前台激活资格。
        // Win7 的前台锁定会让后台进程的 SetForegroundWindow 静默失败。
        let foreground = GetForegroundWindow();
        let foreground_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, ptr::null_mut())
        };
        let current_thread = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, TRUE) != 0;

        ShowWindow(hwnd, SW_SHOW);
        BringWindowToTop(hwnd);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(hwnd);

        if attached {
            AttachThreadInput(current_thread, foreground_thread, FALSE);
        }

        // 若仍无法获得前台，闪烁任务栏图标提醒用户，避免“只听到提示音却看不到窗口”。
        if GetForegroundWindow() != hwnd {
            let mut fi: FLASHWINFO = std::mem::zeroed();
            fi.cbSize = std::mem::size_of::<FLASHWINFO>() as UINT;
            fi.hwnd = hwnd;
            fi.dwFlags = FLASHW_ALL | FLASHW_TIMERNOFG;
            fi.uCount = 3;
            fi.dwTimeout = 0;
            let _ = FlashWindowEx(&mut fi);
        }
    }
}

/// 显示“是/否 + 不再提示”对话框。
///
/// `main_instruction` 为加粗主标题，`content` 为正文，`verification` 为勾选框文字。
pub fn confirm_with_checkbox(
    parent_hwnd: HWND,
    title: &str,
    main_instruction: &str,
    content: &str,
    verification: &str,
    default_checked: bool,
) -> Option<ConfirmResult> {
    let w_title = wide(title);
    let w_main = wide(main_instruction);
    let w_content = wide(content);
    let w_verify = wide(verification);

    let mut flags: u32 = TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT;
    if default_checked {
        flags |= TDF_VERIFICATION_FLAG_CHECKED;
    }

    let mut config: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as UINT;
    config.hwndParent = parent_hwnd;
    config.dwFlags = flags;
    config.dwCommonButtons = TDCBF_YES_BUTTON | TDCBF_NO_BUTTON;
    config.pszWindowTitle = w_title.as_ptr();
    // pszMainIcon 是 union 的第二个成员（PCWSTR）。
    unsafe { *config.u1.pszMainIcon_mut() = TD_INFORMATION_ICON };
    config.pszMainInstruction = w_main.as_ptr();
    config.pszContent = w_content.as_ptr();
    config.pszVerificationText = w_verify.as_ptr();
    config.nDefaultButton = 6; // IDYES
    config.pfCallback = Some(dialog_callback);

    bring_to_front(parent_hwnd);

    let mut button: i32 = 0;
    let mut checked: BOOL = 0;
    let hr = unsafe {
        TaskDialogIndirect(
            &config,
            &mut button,
            ptr::null_mut(),
            &mut checked,
        )
    };

    if hr < 0 {
        return None;
    }

    Some(ConfirmResult {
        confirmed: button == 6, // IDYES
        cancelled: button == 2, // IDCANCEL（X / Esc）
        dont_ask_again: checked != 0,
    })
}

/// 任务对话框自定义按钮结果。
pub enum CustomButtonResult {
    /// 第一个按钮（默认 ID 1001）。
    First,
    /// 第二个按钮（默认 ID 1002）。
    Second,
    /// 第三个按钮（默认 ID 1003）。
    Third,
    /// 用户关闭对话框（X / Esc）。
    Cancelled,
}

/// 显示带三个自定义文本按钮的任务对话框。
/// 按钮顺序：first / second / third（从左到右）。
pub fn confirm_three_buttons(
    parent_hwnd: HWND,
    title: &str,
    main_instruction: &str,
    content: &str,
    first: &str,
    second: &str,
    third: &str,
) -> Option<CustomButtonResult> {
    let w_title = wide(title);
    let w_main = wide(main_instruction);
    let w_content = wide(content);
    let w_first = wide(first);
    let w_second = wide(second);
    let w_third = wide(third);

    let flags: u32 = TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT;

    // 自定义按钮：ID 1001/1002/1003。
    let buttons: [winapi::um::commctrl::TASKDIALOG_BUTTON; 3] = [
        winapi::um::commctrl::TASKDIALOG_BUTTON {
            nButtonID: 1001,
            pszButtonText: w_first.as_ptr(),
        },
        winapi::um::commctrl::TASKDIALOG_BUTTON {
            nButtonID: 1002,
            pszButtonText: w_second.as_ptr(),
        },
        winapi::um::commctrl::TASKDIALOG_BUTTON {
            nButtonID: 1003,
            pszButtonText: w_third.as_ptr(),
        },
    ];

    let mut config: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as UINT;
    config.hwndParent = parent_hwnd;
    config.dwFlags = flags;
    config.dwCommonButtons = TDCBF_NO_BUTTON; // 不使用系统内置按钮
    config.pszWindowTitle = w_title.as_ptr();
    unsafe { *config.u1.pszMainIcon_mut() = TD_WARNING_ICON };
    config.pszMainInstruction = w_main.as_ptr();
    config.pszContent = w_content.as_ptr();
    config.pButtons = buttons.as_ptr();
    config.cButtons = buttons.len() as UINT;
    config.nDefaultButton = 1001;
    config.pfCallback = Some(dialog_callback);

    bring_to_front(parent_hwnd);

    let mut button: i32 = 0;
    let hr = unsafe {
        TaskDialogIndirect(
            &config,
            &mut button,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };

    if hr < 0 {
        return None;
    }

    match button {
        1001 => Some(CustomButtonResult::First),
        1002 => Some(CustomButtonResult::Second),
        1003 => Some(CustomButtonResult::Third),
        _ => Some(CustomButtonResult::Cancelled),
    }
}

/// 首次启动找到魔兽目录时使用的“是否使用此目录”对话框。
pub fn confirm_directory(parent_hwnd: HWND, path: &str) -> bool {
    let w_title = wide("找到魔兽争霸 III");
    let w_main = wide("已探测到魔兽争霸 III 安装目录");
    let content = format!("{}\n\n是否使用这个目录管理插件？", path);
    let w_content = wide(&content);

    let mut config: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as UINT;
    config.hwndParent = parent_hwnd;
    config.dwFlags = TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT;
    config.dwCommonButtons = TDCBF_YES_BUTTON | TDCBF_NO_BUTTON;
    config.pszWindowTitle = w_title.as_ptr();
    unsafe { *config.u1.pszMainIcon_mut() = TD_WARNING_ICON };
    config.pszMainInstruction = w_main.as_ptr();
    config.pszContent = w_content.as_ptr();
    config.nDefaultButton = 6;
    config.pfCallback = Some(dialog_callback);

    bring_to_front(parent_hwnd);

    let mut button: i32 = 0;
    let hr = unsafe {
        TaskDialogIndirect(
            &config,
            &mut button,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    hr >= 0 && button == 6
}
