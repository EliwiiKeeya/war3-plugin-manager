#![allow(deprecated)]

use crate::clipboard;
use crate::config::{self, Config};
use crate::detect;
use crate::dialogs;
use crate::fswatch::FsWatcher;
use crate::installer::{self, OnExists};
use crate::log;
use crate::model::{human_size, Plugin, State};
use crate::ops::{self, Undo};
use crate::scanner;
use crate::watcher::{self, Candidate};

use native_windows_gui as nwg;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicPtr, Ordering};
use winapi::shared::minwindef::{LPARAM, UINT, WPARAM};
use winapi::shared::windef::{HDC, HGDIOBJ, HFONT, HMONITOR, HWND, POINT, RECT, SIZE};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;
use winapi::um::commctrl::{
    LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETITEMRECT, LVIR_LABEL, SB_GETRECT,
    SB_SETPARTS, SB_SETTEXTW, SBT_NOBORDERS, SBT_OWNERDRAW,
};
use winapi::um::libloaderapi::{GetModuleHandleW, LoadLibraryW};
use winapi::um::shellapi::ShellExecuteW;
use winapi::um::wingdi::{
    CreateFontW, GetDeviceCaps, GetTextExtentPoint32W, SelectObject,
    SetBkMode, SetTextColor, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, LOGPIXELSX, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use winapi::um::winuser::{
    CreateWindowExW, DrawTextW, EnumDisplayMonitors, FillRect, GetCursorPos, GetMonitorInfoW,
    GetSystemMetrics, GetSysColorBrush, MoveWindow, ReleaseDC, ScreenToClient, SendMessageW,
    SetWindowLongPtrW,
    COLOR_BTNFACE, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, GetDC,
    GetFocus, MONITORINFO, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_SHOWNORMAL, VK_ESCAPE,
    VK_RETURN,
    WM_DRAWITEM, WM_GETFONT, WM_SETFONT, WM_SETTEXT, WS_CHILD, WS_EX_CLIENTEDGE, WS_TABSTOP,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, WS_VISIBLE, WS_VSCROLL,
    GWLP_WNDPROC,
};
use std::ptr::null_mut;

const MIN_WINDOW_W: i32 = 600;
const MIN_WINDOW_H: i32 = 800;

// RichEdit 控件消息与格式常量（winapi-0.3.9 未提供 richedit 模块，此处自定义）。
const EM_SETCHARFORMAT: UINT = 0x0447;
const EM_SETBKGNDCOLOR: UINT = 0x044D;
const EM_SETSEL: UINT = 0x00B1;
const EM_REPLACESEL: UINT = 0x00C2;
const EM_SCROLLCARET: UINT = 0x00B7;
const SCF_SELECTION: UINT = 0x0001;
const CFM_COLOR: UINT = 0x0000_0004;
const CFM_BACKCOLOR: UINT = 0x0000_0400;

/// CHARFORMATW 结构体，用于 EM_SETCHARFORMAT 设置选中文本的字符格式。
#[repr(C)]
struct CHARFORMATW {
    cbSize: UINT,
    dwMask: u32,
    dwEffects: u32,
    yHeight: i32,
    yOffset: i32,
    crTextColor: u32,
    bCharSet: u8,
    bPitchAndFamily: u8,
    szFaceName: [u16; 32],
    crBackColor: u32,
}

/// 顶部栏紧贴菜单栏下方，不再额外留白（#22）。
const TOP_MARGIN: i32 = 4;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

struct AppState {
    config: Config,
    root: PathBuf,
    enabled: Vec<Plugin>,
    disabled: Vec<Plugin>,
    pending: Vec<Candidate>,
    undo: Vec<Undo>,
    last_scan: i64,
    status: String,
    /// 正在弹出嗅探询问框，防止定时器连弹。
    reviewing: bool,
    /// 下载目录变更监听（#18：文件一落地就扫描，不再等固定轮询周期）。
    fs: FsWatcher,
    /// 魔兽根目录变更监听（#26：外部复制/新增插件后列表立即同步）。
    root_fs: FsWatcher,
    /// 上次刷新魔兽根目录列表的 unix 秒，用于低频兜底扫描（#26）。
    last_root_refresh: i64,
    /// 屏蔽规则等设置被二级窗口修改，需要主窗口重新扫描并刷新。
    refresh_requested: bool,
    /// 屏蔽窗口是否仍打开（关闭后由主窗口心跳负责清理 Rc 与事件绑定）。
    blocked_open: bool,
    /// 嗅探设置窗口是否仍打开（关闭后由主窗口心跳负责清理）。
    sniff_open: bool,
    /// 首次启动目录探测是否待执行（事件循环开始后的第一次心跳执行）。
    first_run_pending: bool,
    /// 用户取消了本轮自动询问，在出现真正的新候选前不再自动弹窗。
    auto_review_paused: bool,
    /// 已提示过的候选（路径 + 修改时间），避免扫描窗口重叠导致重复弹窗。
    notified: Vec<(PathBuf, i64)>,
    /// 自动嗅探已见过的文件基线（路径 + 修改时间），用于发现新增/改名文件。
    /// 与 `notified` 分开：首次扫描会静默登记历史文件，但手动嗅探仍需能扫出它们。
    known: Vec<(PathBuf, i64)>,
    /// 是否已完成首次目录扫描（首次扫描时静默登记已存在的历史文件）。
    known_initialized: bool,
}

impl AppState {
    fn new(config: Config, root: PathBuf) -> AppState {
        let last_scan = config.last_scan_at.unwrap_or_else(config::now_unix);
        AppState {
            config,
            root,
            enabled: Vec::new(),
            disabled: Vec::new(),
            pending: Vec::new(),
            undo: Vec::new(),
            last_scan,
            status: String::new(),
            reviewing: false,
            fs: FsWatcher::new(),
            root_fs: FsWatcher::new(),
            last_root_refresh: 0,
            refresh_requested: false,
            blocked_open: false,
            sniff_open: false,
            first_run_pending: false,
            auto_review_paused: false,
            notified: Vec::new(),
            known: Vec::new(),
            known_initialized: false,
        }
    }

    fn reload(&mut self) {
        let all = scanner::scan(&self.root, &self.config);
        let mut enabled = Vec::new();
        let mut disabled = Vec::new();
        for p in all {
            match p.state {
                State::Disabled => disabled.push(p),
                _ => enabled.push(p),
            }
        }
        self.enabled = enabled;
        self.disabled = disabled;
    }

    /// 清理忽略名单中已不存在（文件被删除、移动或重命名）的路径。
    /// 否则同名新文件写入原路径时仍会被 ignored_sources 过滤，无法再次嗅探。
    fn prune_stale_ignored(&mut self) {
        if !watcher::prune_ignored_sources(&mut self.config) {
            return;
        }
        // 已消失路径的去重记录一并清掉，保证同名文件重新出现时能再次进入 pending。
        self.notified.retain(|(p, _)| p.exists());
        let _ = self.config.save();
    }

    fn poll(&mut self) -> usize {
        self.poll_inner(false)
    }

    /// 手动嗅探（工具 → 嗅探插件）：不受历史基线限制，扫描所有未忽略且未安装的插件。
    fn poll_manual(&mut self) -> usize {
        self.poll_inner(true)
    }

    fn poll_inner(&mut self, manual: bool) -> usize {
        // 文件删除/移动/重命名后先清理失效的忽略记录，再扫描新文件。
        self.prune_stale_ignored();
        // 已消失文件的登记记录一并清掉，保证同名文件重新出现时能再次被发现。
        self.notified.retain(|(p, _)| p.exists());
        self.known.retain(|(p, _)| p.exists());
        let now = config::now_unix();
        // 回拨 3 秒用于判断“启动后首轮扫描”哪些是历史文件。
        let since = self.last_scan.saturating_sub(3);
        // 扫描全部匹配文件而非只看修改时间晚于 since 的文件：
        // 资源管理器右键新建后延迟改名、复制模板等场景下修改时间可能早于上次扫描，
        // 只按时间过滤会永久漏检；这里改由 known 集合判断是否为首次见到。
        let found = watcher::scan_all(&self.config, &self.root);
        let first_pass = !self.known_initialized;
        self.known_initialized = true;
        let mut had_new = false;

        for c in found {
            let already_known = self
                .known
                .iter()
                .any(|(p, m)| p == &c.path && *m == c.modified);
            if !already_known {
                // 首次自动扫描时，早于起始时间的历史文件只静默登记到基线，不弹窗打扰。
                if !manual && first_pass && c.modified <= since {
                    had_new = true;
                    self.known.push((c.path.clone(), c.modified));
                    continue;
                }
                self.known.push((c.path.clone(), c.modified));
            } else if !manual {
                continue;
            }

            let already_notified = self
                .notified
                .iter()
                .any(|(p, m)| p == &c.path && *m == c.modified);
            if already_notified {
                continue;
            }

            // 直接加入待安装：现代下载器下载未完成时使用临时扩展名
            //（.crdownload/.tmp/.part/.downloading），完成后原子改名为目标扩展名。
            // 扩展名过滤已在 watcher::scan_all 中完成，此处无需额外 400ms 稳定性检查。
            had_new = true;
            if !self.pending.iter().any(|p| p.path == c.path) {
                self.pending.push(c.clone());
                log::append(&format!("发现新插件：{}", c.path.display()));
                // 出现新候选，恢复自动询问（此前可能被用户取消暂停）。
                self.auto_review_paused = false;
            }
            self.notified.push((c.path.clone(), c.modified));
        }

        self.last_scan = now;
        if self.pending.is_empty() {
            let stale = self
                .config
                .last_scan_at
                .map_or(true, |t| now - t >= 60);
            if had_new || stale {
                self.config.last_scan_at = Some(now);
                let _ = self.config.save();
            }
        }
        self.pending.len()
    }

    /// 重启下载目录监听（启动时、嗅探目录配置变化后调用）。
    fn restart_watch(&mut self) {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for pattern in &self.config.watch_roots {
            for dir in watcher::expand_root(pattern) {
                if dir.is_dir() && !dirs.iter().any(|d| d == &dir) {
                    dirs.push(dir);
                }
            }
        }
        self.fs.start(dirs);
    }

    /// 重启魔兽根目录监听（选择/切换目录后调用）。
    fn restart_root_watch(&mut self) {
        let dirs = if self.root.is_dir() {
            vec![self.root.clone()]
        } else {
            Vec::new()
        };
        self.root_fs.start(dirs);
    }

    /// 兼容旧逻辑保留：poll() 已不再使用 observed 机制（直接依赖扩展名过滤），
    /// 此函数保留为空实现，避免手动嗅探调用报错。
    fn promote_observed_to_pending(&mut self) {
        // no-op: poll() 直接把符合扩展名的文件加入 pending
    }
}

struct Ui {
    window: nwg::Window,
    // 顶部菜单栏：文件(F)
    file_menu: nwg::Menu,
    mi_choose_dir: nwg::MenuItem,
    mi_open_warcraft_dir: nwg::MenuItem,
    mi_refresh: nwg::MenuItem,
    mi_sep_file: nwg::MenuSeparator,
    mi_exit: nwg::MenuItem,
    // 顶部菜单栏：编辑(E)
    edit_menu: nwg::Menu,
    mi_undo: nwg::MenuItem,
    mi_sep_edit: nwg::MenuSeparator,
    mi_copy: nwg::MenuItem,
    mi_paste: nwg::MenuItem,
    mi_sep_edit_delete: nwg::MenuSeparator,
    mi_delete: nwg::MenuItem,
    // 顶部菜单栏：工具(T)
    tools_menu: nwg::Menu,
    mi_sniff: nwg::MenuItem,
    mi_sep_tools: nwg::MenuSeparator,
    mi_open_log: nwg::MenuItem,
    /// 工具(T)：在“运行”对话框中启用 w3p（复选框，默认不启用）。
    mi_run_dialog: nwg::MenuItem,
    // 顶部菜单栏：选项(O)
    options_menu: nwg::Menu,
    mi_auto_sniff: nwg::MenuItem,
    mi_ask_on_sniff: nwg::MenuItem,
    mi_sep_options: nwg::MenuSeparator,
    mi_sniff_names: nwg::MenuItem,
    mi_watch_roots: nwg::MenuItem,
    // 顶部栏
    path_label: nwg::Label,
    choose_btn: nwg::Button,
    open_dir_btn: nwg::Button,
    refresh_btn: nwg::Button,
    // 已启用列表区域
    enabled_title: nwg::Label,
    enabled_list: nwg::ListView,
    enabled_menu: nwg::Menu,
    disable_menu_item: nwg::MenuItem,
    delete_menu_item: nwg::MenuItem,
    open_folder_menu_item: nwg::MenuItem,
    add_btn: nwg::Button,
    disable_btn: nwg::Button,
    blocked_btn: nwg::Button,
    // #29 新增：已启用列表右侧“删除”和“屏蔽”按钮
    delete_btn: nwg::Button,
    block_btn: nwg::Button,
    // 已禁用列表区域
    disabled_title: nwg::Label,
    disabled_list: nwg::ListView,
    disabled_menu: nwg::Menu,
    enable_menu_item: nwg::MenuItem,
    delete_menu_item2: nwg::MenuItem,
    open_folder_menu_item2: nwg::MenuItem,
    enable_btn: nwg::Button,
    // 底部：日志面板（#27）与分段状态栏（#23）
    log_title: nwg::Label,
    clear_log_btn: nwg::Button,
    /// 底部日志面板使用 RichEdit 控件，以支持按行设置字体颜色（[警告] 黄色）。
    log_rich: HWND,
    status_bar: nwg::StatusBar,
    /// 上次绘制日志面板时的日志版本号。
    log_version: Cell<u64>,
    /// 状态栏统计段 / 作者段按文字实际宽度保存，供窗口缩放时重新分段。
    status_stats_w: Cell<i32>,
    status_author_w: Cell<i32>,
    
    timer: nwg::Timer,
    folder_dialog: nwg::FileDialog,
    file_dialog: nwg::FileDialog,
    /// 屏蔽规则二级窗口（#21）。懒创建，关闭时隐藏并清空事件绑定。
    blocked_win: RefCell<Option<Rc<BlockedWindow>>>,
    /// 嗅探文件类型 / 文件夹设置窗口（#11 #14）。同一时刻只保留一个。
    sniff_win: RefCell<Option<Rc<SniffWindow>>>,
}

pub fn run() {
    nwg::init().expect("初始化 UI 失败");
    // 全界面统一宋体 9pt（96 DPI 下 12 像素字高）；按系统 DPI 放大，
    // 否则高缩放比例下自建字体比列表默认字体小一圈。
    let mut font = nwg::Font::default();
    nwg::Font::builder()
        .family("宋体")
        .size(scale_for_dpi(12) as u32)
        .build(&mut font)
        .expect("创建界面字体失败");
    nwg::Font::set_global_default(Some(font));

    let mut cfg = Config::load();
    let root = if cfg.warcraft_path.is_empty() {
        detect::detect_warcraft().unwrap_or_default()
    } else {
        detect::restore_path_casing(&PathBuf::from(&cfg.warcraft_path))
    };
    // 旧配置里可能存的是全小写路径，这里纠正成磁盘实际大小写并写回。
    if !root.as_os_str().is_empty() && root.as_os_str() != cfg.warcraft_path.as_str() {
        cfg.warcraft_path = root.to_string_lossy().to_string();
        let _ = cfg.save();
    }
    let mut window_cfg = cfg.window.clone();
    let saved_window = (window_cfg.x, window_cfg.y, window_cfg.w, window_cfg.h);
    sanitize_window_cfg(&mut window_cfg);
    if saved_window != (window_cfg.x, window_cfg.y, window_cfg.w, window_cfg.h) {
        cfg.window = window_cfg.clone();
        let _ = cfg.save();
    }

    // 启动时自愈：若用户已启用“运行”对话框启用 w3p，校验注册表路径是否与当前
    // exe 一致。用户移动/复制 exe 后，Shell 仍按旧注册表路径查找，这里自动
    // 更新为当前 exe 的真实路径，Win+R 输入 w3p 即可继续启动，对用户透明。
    if cfg.run_dialog_enabled {
        if let Err(e) = heal_run_dialog() {
            log::append(&format!("启动时更新“运行”注册表失败：{}", e));
        }
    }

    // #27 启动即写日志，底部日志面板从第一行就有内容。
    log::append(&format!("魔兽插件管理器 v{} 已启动", APP_VERSION));
    if root.as_os_str().is_empty() {
        log::append("尚未选择魔兽目录，可在「文件 → 选择目录...」中设置");
    } else {
        log::append(&format!("当前魔兽目录：{}", root.display()));
    }

    let state = Rc::new(RefCell::new(AppState::new(cfg, root.clone())));
    state.borrow_mut().reload();

    // 菜单栏勾选项的初始值来自配置，构建菜单时读一次。
    let (auto_sniff, ask_on_sniff) = {
        let st = state.borrow();
        (st.config.auto_sniff, st.config.ask_on_sniff)
    };

    // #20 首次启动且没有有效魔兽目录：扫描各盘符常见安装位置并询问。
    let initial_root = state.borrow().root.clone();
    let need_first_scan = {
        let mut st = state.borrow_mut();
        if !st.config.first_run_done
            && !initial_root.as_os_str().is_empty()
            && detect::is_warcraft_dir(&initial_root)
        {
            // 注册表/常见路径已成功定位，无需再弹盘符扫描询问。
            st.config.first_run_done = true;
            let _ = st.config.save();
            false
        } else {
            !st.config.first_run_done
                && (initial_root.as_os_str().is_empty()
                    || !detect::is_warcraft_dir(&initial_root))
        }
    };

    let mut ui = Ui {
        window: nwg::Window::default(),
        file_menu: nwg::Menu::default(),
        mi_choose_dir: nwg::MenuItem::default(),
        mi_open_warcraft_dir: nwg::MenuItem::default(),
        mi_refresh: nwg::MenuItem::default(),
        mi_sep_file: nwg::MenuSeparator::default(),
        mi_exit: nwg::MenuItem::default(),
        edit_menu: nwg::Menu::default(),
        mi_undo: nwg::MenuItem::default(),
        mi_sep_edit: nwg::MenuSeparator::default(),
        mi_copy: nwg::MenuItem::default(),
        mi_paste: nwg::MenuItem::default(),
        mi_sep_edit_delete: nwg::MenuSeparator::default(),
        mi_delete: nwg::MenuItem::default(),
        tools_menu: nwg::Menu::default(),
        mi_sniff: nwg::MenuItem::default(),
        mi_sep_tools: nwg::MenuSeparator::default(),
        mi_open_log: nwg::MenuItem::default(),
        mi_run_dialog: nwg::MenuItem::default(),
        options_menu: nwg::Menu::default(),
        mi_auto_sniff: nwg::MenuItem::default(),
        mi_ask_on_sniff: nwg::MenuItem::default(),
        mi_sep_options: nwg::MenuSeparator::default(),
        mi_sniff_names: nwg::MenuItem::default(),
        mi_watch_roots: nwg::MenuItem::default(),
        path_label: nwg::Label::default(),
        choose_btn: nwg::Button::default(),
        open_dir_btn: nwg::Button::default(),
        refresh_btn: nwg::Button::default(),
        enabled_title: nwg::Label::default(),
        enabled_list: nwg::ListView::default(),
        enabled_menu: nwg::Menu::default(),
        disable_menu_item: nwg::MenuItem::default(),
        delete_menu_item: nwg::MenuItem::default(),
        open_folder_menu_item: nwg::MenuItem::default(),
        add_btn: nwg::Button::default(),
        disable_btn: nwg::Button::default(),
        blocked_btn: nwg::Button::default(),
        // #29 新增
        delete_btn: nwg::Button::default(),
        block_btn: nwg::Button::default(),
        disabled_title: nwg::Label::default(),
        disabled_list: nwg::ListView::default(),
        disabled_menu: nwg::Menu::default(),
        enable_menu_item: nwg::MenuItem::default(),
        delete_menu_item2: nwg::MenuItem::default(),
        open_folder_menu_item2: nwg::MenuItem::default(),
        enable_btn: nwg::Button::default(),
        log_title: nwg::Label::default(),
        clear_log_btn: nwg::Button::default(),
        log_rich: std::ptr::null_mut(),
        status_bar: nwg::StatusBar::default(),
        log_version: Cell::new(0),
        status_stats_w: Cell::new(350),
        status_author_w: Cell::new(250),
        
        timer: nwg::Timer::default(),
        folder_dialog: nwg::FileDialog::default(),
        file_dialog: nwg::FileDialog::default(),
        blocked_win: RefCell::new(None),
        sniff_win: RefCell::new(None),
    };

    nwg::Window::builder()
        .flags(
            nwg::WindowFlags::WINDOW
                | nwg::WindowFlags::VISIBLE
                | nwg::WindowFlags::RESIZABLE
                | nwg::WindowFlags::MINIMIZE_BOX,
        )
        .accept_files(true)
        .size((window_cfg.w, window_cfg.h))
        .position((window_cfg.x, window_cfg.y))
        .title("魔兽插件管理器")
        .build(&mut ui.window)
        .expect("创建窗口失败");

    // 底部日志面板使用 RichEdit 控件，以支持按行设置字体颜色（[警告] 黄色）。
    // Win7 自带 riched20.dll，显式加载以确保 RichEdit20 类可用。
    let _rich_dll = unsafe { LoadLibraryW(wide("riched20.dll").as_ptr()) };
    let hinst = unsafe { GetModuleHandleW(std::ptr::null_mut()) };
    let parent = ui.window.handle.hwnd().unwrap_or(std::ptr::null_mut());
    let rich = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            wide("RichEdit20W").as_ptr(),
            std::ptr::null_mut(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP
                | ES_AUTOVSCROLL | ES_MULTILINE | ES_READONLY | ES_NOHIDESEL,
            0, 0, 100, 100,
            parent,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        )
    };
    if !rich.is_null() {
        unsafe {
            SendMessageW(rich, EM_SETBKGNDCOLOR, 0, 0x00FF_FFFF as LPARAM); // 白色背景
            SendMessageW(rich, WM_SETFONT, log_font() as WPARAM, 1 as LPARAM);
        }
        ui.log_rich = rich;
    } else {
        log::append("创建 RichEdit 日志面板失败");
    }

    // ===== 顶部菜单栏（popup 默认为 false，parent 为窗口即加入菜单栏） =====
    // 文件(F)
    nwg::Menu::builder()
        .text("文件(F)")
        .parent(&ui.window)
        .build(&mut ui.file_menu)
        .expect("创建菜单失败");
    nwg::MenuItem::builder()
        .text("选择目录...")
        .parent(&ui.file_menu)
        .build(&mut ui.mi_choose_dir)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("打开魔兽目录")
        .parent(&ui.file_menu)
        .build(&mut ui.mi_open_warcraft_dir)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("刷新")
        .parent(&ui.file_menu)
        .build(&mut ui.mi_refresh)
        .expect("创建菜单项失败");
    nwg::MenuSeparator::builder()
        .parent(&ui.file_menu)
        .build(&mut ui.mi_sep_file)
        .expect("创建菜单分隔线失败");
    nwg::MenuItem::builder()
        .text("退出")
        .parent(&ui.file_menu)
        .build(&mut ui.mi_exit)
        .expect("创建菜单项失败");

    // 编辑(E)：快捷键用 \t 右对齐显示；实际按键由 OnKeyPress 手动处理（NWG 1.0.13 无 accelerator）。
    nwg::Menu::builder()
        .text("编辑(E)")
        .parent(&ui.window)
        .build(&mut ui.edit_menu)
        .expect("创建菜单失败");
    nwg::MenuItem::builder()
        .text("撤销\tCtrl+Z")
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_undo)
        .expect("创建菜单项失败");
    nwg::MenuSeparator::builder()
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_sep_edit)
        .expect("创建菜单分隔线失败");
    nwg::MenuItem::builder()
        .text("复制\tCtrl+C")
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_copy)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("粘贴\tCtrl+V")
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_paste)
        .expect("创建菜单项失败");
    nwg::MenuSeparator::builder()
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_sep_edit_delete)
        .expect("创建菜单分隔线失败");
    nwg::MenuItem::builder()
        .text("删除\tDelete")
        .parent(&ui.edit_menu)
        .build(&mut ui.mi_delete)
        .expect("创建菜单项失败");

    // 工具(T)：动作入口（原工具栏按钮迁移至此）。
    nwg::Menu::builder()
        .text("工具(T)")
        .parent(&ui.window)
        .build(&mut ui.tools_menu)
        .expect("创建菜单失败");
    nwg::MenuItem::builder()
        .text("嗅探插件")
        .parent(&ui.tools_menu)
        .build(&mut ui.mi_sniff)
        .expect("创建菜单项失败");
    nwg::MenuSeparator::builder()
        .parent(&ui.tools_menu)
        .build(&mut ui.mi_sep_tools)
        .expect("创建菜单分隔线失败");
    nwg::MenuItem::builder()
        .text("打开日志")
        .parent(&ui.tools_menu)
        .build(&mut ui.mi_open_log)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("在“运行”对话框中启用 w3p")
        .check(state.borrow().config.run_dialog_enabled)
        .parent(&ui.tools_menu)
        .build(&mut ui.mi_run_dialog)
        .expect("创建菜单项失败");

    // 选项(O)：设置开关与嗅探管理入口（#11 #14）。
    nwg::Menu::builder()
        .text("选项(O)")
        .parent(&ui.window)
        .build(&mut ui.options_menu)
        .expect("创建菜单失败");
    nwg::MenuItem::builder()
        .text("自动嗅探插件")
        .check(auto_sniff)
        .parent(&ui.options_menu)
        .build(&mut ui.mi_auto_sniff)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("嗅探到新插件时询问")
        .check(ask_on_sniff)
        .parent(&ui.options_menu)
        .build(&mut ui.mi_ask_on_sniff)
        .expect("创建菜单项失败");
    nwg::MenuSeparator::builder()
        .parent(&ui.options_menu)
        .build(&mut ui.mi_sep_options)
        .expect("创建菜单分隔线失败");
    nwg::MenuItem::builder()
        .text("嗅探文件类型...")
        .parent(&ui.options_menu)
        .build(&mut ui.mi_sniff_names)
        .expect("创建菜单项失败");
    nwg::MenuItem::builder()
        .text("嗅探文件夹...")
        .parent(&ui.options_menu)
        .build(&mut ui.mi_watch_roots)
        .expect("创建菜单项失败");

    // 顶部栏（y 坐标在 apply_layout 里统一计算，这里仅给初值）
    nwg::Label::builder()
        .parent(&ui.window)
        .position((12, 8))
        .size((630, 20))
        .flags(nwg::LabelFlags::VISIBLE | nwg::LabelFlags::ELIPSIS)
        .text(&format!("魔兽目录：{}", root.display()))
        .build(&mut ui.path_label)
        .expect("创建标签失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((650, 4))
        .size((100, 26))
        .text("选择目录...")
        .build(&mut ui.choose_btn)
        .expect("创建按钮失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((800, 4))
        .size((84, 26))
        .text("打开目录")
        .build(&mut ui.open_dir_btn)
        .expect("创建按钮失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((928, 4))
        .size((72, 26))
        .text("刷新")
        .build(&mut ui.refresh_btn)
        .expect("创建按钮失败");


    // 已启用列表区域
    nwg::Label::builder()
        .parent(&ui.window)
        .position((12, 72))
        .size((400, 20))
        .text("已启用（0）")
        .build(&mut ui.enabled_title)
        .expect("创建标签失败");

    nwg::ListView::builder()
        .parent(&ui.window)
        .position((12, 94))
        .size((820, 240))
        .list_style(nwg::ListViewStyle::Detailed)
        .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT | nwg::ListViewExFlags::GRID)
        .build(&mut ui.enabled_list)
        .expect("创建列表失败");

    // 右侧按钮列：添加文件 / 禁用 / 屏蔽管理（从上到下）
    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 94))
        .size((100, 26))
        .text("添加文件...")
        .build(&mut ui.add_btn)
        .expect("创建按钮失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 128))
        .size((100, 26))
        .text("禁用")
        .build(&mut ui.disable_btn)
        .expect("创建按钮失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 162))
        .size((100, 26))
        .text("屏蔽管理...")
        .build(&mut ui.blocked_btn)
        .expect("创建按钮失败");

    // #29 新增：已启用列表右侧“删除”和“屏蔽”按钮
    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 196))
        .size((100, 26))
        .text("删除")
        .build(&mut ui.delete_btn)
        .expect("创建按钮失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 230))
        .size((100, 26))
        .text("屏蔽")
        .build(&mut ui.block_btn)
        .expect("创建按钮失败");

    // 已禁用列表区域
    nwg::Label::builder()
        .parent(&ui.window)
        .position((12, 344))
        .size((400, 20))
        .text("已禁用（0）")
        .build(&mut ui.disabled_title)
        .expect("创建标签失败");

    nwg::ListView::builder()
        .parent(&ui.window)
        .position((12, 366))
        .size((820, 240))
        .list_style(nwg::ListViewStyle::Detailed)
        .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT | nwg::ListViewExFlags::GRID)
        .build(&mut ui.disabled_list)
        .expect("创建列表失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((840, 366))
        .size((100, 26))
        .text("启用")
        .build(&mut ui.enable_btn)
        .expect("创建按钮失败");

    // #27 底部日志面板：标题 + 清除按钮 + 只读滚动文本（参考 eMule 的日志页）
    nwg::Label::builder()
        .parent(&ui.window)
        .position((12, 600))
        .size((80, 18))
        .text("日志")
        .build(&mut ui.log_title)
        .expect("创建日志标题失败");

    nwg::Button::builder()
        .parent(&ui.window)
        .position((900, 598))
        .size((56, 26))
        .text("清除")
        .build(&mut ui.clear_log_btn)
        .expect("创建清除按钮失败");

    // #23 原生分段状态栏：随窗口贴底，分三段显示状态 / 统计 / 作者版本。
    nwg::StatusBar::builder()
        .parent(&ui.window)
        .text("就绪")
        .build(&mut ui.status_bar)
        .expect("创建状态栏失败");
    // 状态栏（deck）字号比正文再小一号，避免底部过于抢眼。
    let mut status_font = nwg::Font::default();
    nwg::Font::builder()
        .family("宋体")
        .size(scale_for_dpi(11) as u32)
        .build(&mut status_font)
        .expect("创建状态栏字体失败");
    ui.status_bar.set_font(Some(&status_font));
    ui.status_bar.set_min_height(scale_for_dpi(18) as u32);

    // 为状态栏作者段安装 owner-draw 子类化（经典 SetWindowLongPtr 方式，Win7 兼容）。
    // WM_DRAWITEM 发送给父窗口，所以要子类化主窗口，而不是状态栏本身。
    // i686 目标下 SetWindowLongPtrW 即 SetWindowLongW，参数为 LONG (i32)。
    if let Some(win_hwnd) = ui.window.handle.hwnd() {
        unsafe {
            let old_proc = SetWindowLongPtrW(
                win_hwnd,
                GWLP_WNDPROC,
                status_subclass_proc as i32,
            );
            // 保存原始窗口过程，以便在 WM_DRAWITEM 之外转发
            ORIGINAL_STATUS_PROC.with(|c| *c.borrow_mut() = Some(old_proc as isize));
        }
    }
    // 保存状态栏句柄，供子类过程识别 WM_DRAWITEM 来源
    if let Some(status_hwnd) = ui.status_bar.handle.hwnd() {
        STATUS_BAR_HWND.with(|c| *c.borrow_mut() = Some(status_hwnd));
    }

    // 列表列定义
    for list in [&ui.enabled_list, &ui.disabled_list] {
        list.set_headers_enabled(true);
        list.insert_column(nwg::InsertListViewColumn {
            index: Some(0),
            text: Some("名称".to_owned()),
            width: Some(300),
            fmt: None,
        });
        list.insert_column(nwg::InsertListViewColumn {
            index: Some(1),
            text: Some("大小".to_owned()),
            width: Some(90),
            fmt: None,
        });
        list.insert_column(nwg::InsertListViewColumn {
            index: Some(2),
            text: Some("相对路径".to_owned()),
            width: Some(370),
            fmt: None,
        });
    }

    // nwg 的 ListView 不读取全局字体，这里显式同步，保证与标签/按钮字号完全一致。
    if let Some(font) = nwg::Font::global_default() {
        for list in [&ui.enabled_list, &ui.disabled_list] {
            if let Some(hwnd) = list.handle.hwnd() {
                unsafe {
                    SendMessageW(hwnd, WM_SETFONT, font.handle as usize, 1);
                    // 列标题是独立的 Header 控件，单独同步一次字体。
                    let header = SendMessageW(hwnd, LVM_GETHEADER, 0, 0);
                    if header != 0 {
                        SendMessageW(header as _, WM_SETFONT, font.handle as usize, 1);
                    }
                }
            }
        }
    }

    // 右键菜单 - 已启用列表（已移除「打开文件」项）
    nwg::Menu::builder()
        .popup(true)
        .parent(&ui.enabled_list)
        .build(&mut ui.enabled_menu)
        .expect("创建右键菜单失败");

    nwg::MenuItem::builder()
        .text("禁用")
        .parent(&ui.enabled_menu)
        .build(&mut ui.disable_menu_item)
        .expect("创建菜单项失败");

    nwg::MenuItem::builder()
        .text("删除\tDelete")
        .parent(&ui.enabled_menu)
        .build(&mut ui.delete_menu_item)
        .expect("创建菜单项失败");

    nwg::MenuItem::builder()
        .text("打开所在文件夹")
        .parent(&ui.enabled_menu)
        .build(&mut ui.open_folder_menu_item)
        .expect("创建菜单项失败");

    // 右键菜单 - 已禁用列表（已移除「打开文件」项）
    nwg::Menu::builder()
        .popup(true)
        .parent(&ui.disabled_list)
        .build(&mut ui.disabled_menu)
        .expect("创建右键菜单失败");

    nwg::MenuItem::builder()
        .text("启用")
        .parent(&ui.disabled_menu)
        .build(&mut ui.enable_menu_item)
        .expect("创建菜单项失败");

    nwg::MenuItem::builder()
        .text("删除\tDelete")
        .parent(&ui.disabled_menu)
        .build(&mut ui.delete_menu_item2)
        .expect("创建菜单项失败");

    nwg::MenuItem::builder()
        .text("打开所在文件夹")
        .parent(&ui.disabled_menu)
        .build(&mut ui.open_folder_menu_item2)
        .expect("创建菜单项失败");

    nwg::FileDialog::builder()
        .title("选择魔兽争霸 III 根目录")
        .action(nwg::FileDialogAction::OpenDirectory)
        .build(&mut ui.folder_dialog)
        .expect("创建目录对话框失败");

    nwg::FileDialog::builder()
        .title("选择要安装的插件")
        .action(nwg::FileDialogAction::Open)
        .multiselect(true)
        .filters("插件(*.asi;*.mix)|所有文件(*.*)")
        .build(&mut ui.file_dialog)
        .expect("创建文件对话框失败");

    // 250ms 轻量心跳：检查目录变更标志、刷新根目录、驱动待安装询问。
    // 真正的嗅探扫描由 fswatch 的目录通知触发（下载落地即刻发生），另有 4 秒兜底。
    nwg::Timer::builder()
        .parent(&ui.window)
        .interval(250)
        .stopped(false)
        .build(&mut ui.timer)
        .expect("创建定时器失败");

    // 初始化自适应布局
    apply_layout(&ui);

    refresh_ui(&ui, &state.borrow());

    // 启动下载目录与魔兽根目录的实时监听
    state.borrow_mut().restart_watch();
    state.borrow_mut().restart_root_watch();

    let window_handle = ui.window.handle;
    state.borrow_mut().first_run_pending = need_first_scan;

    let handler = nwg::full_bind_event_handler(&window_handle, move |evt, evt_data, handle| {
        on_event(&ui, &state, evt, &evt_data, handle);
    });

    // #20 首次启动探测延迟到事件循环开始后的第一次心跳执行，
    // 此时主窗口已完成绘制、事件处理器也已绑定。
    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&handler);
}

/// 根据当前客户区尺寸，显式计算并设置所有控件的位置与大小。
///
/// 相比按百分比缩放，这种写法在最小/最大窗口下都更可预测。
/// NWG 的 `window.size()` 返回 GetClientRect（不含菜单栏），而子控件坐标
/// 同样相对客户区，因此这里**不能**再额外加菜单栏高度，否则顶部会多出一段空白（#22）。
fn apply_layout(ui: &Ui) {
    let (cw, ch) = ui.window.size();
    let w = cw as i32;
    let h = ch as i32;

    let margin = 12;
    let gap = 8;

    // ---- 顶部栏（紧贴菜单栏） ----
    // 按钮尺寸统一为 26 像素高、按文字留白（参考 eMule 的按钮比例）。
    let top_y = TOP_MARGIN;
    let btn_h = 26;
    let refresh_w = 72;
    let open_w = 84;
    let choose_w = 100;

    let refresh_x = w - margin - refresh_w;
    let open_x = refresh_x - gap - open_w;
    let choose_x = open_x - gap - choose_w;
    let label_w = (choose_x - margin - gap).max(120);

    ui.path_label.set_position(margin, top_y + 4);
    ui.path_label.set_size(label_w as u32, 20);
    ui.choose_btn.set_position(choose_x, top_y);
    ui.choose_btn.set_size(choose_w as u32, btn_h as u32);
    ui.open_dir_btn.set_position(open_x, top_y);
    ui.open_dir_btn.set_size(open_w as u32, btn_h as u32);
    ui.refresh_btn.set_position(refresh_x, top_y);
    ui.refresh_btn.set_size(refresh_w as u32, btn_h as u32);

    // ---- 列表区域（工具栏已并入「工具」菜单，顶部留白收紧） ----
    let list_top = top_y + btn_h + 6;
    // 底部从上到下：日志面板（#27） + 原生状态栏（#23）。
    let status_h = status_bar_height(ui);
    let bottom = h - status_h;
    // 日志面板约占列表区剩余高度的 1/4，并限制在 88~150 像素。
    let log_h = ((bottom - list_top) / 4).clamp(88, 150);
    let log_top = bottom - log_h;
    let list_bottom = (log_top - 8).max(list_top + 140);
    let region_h = list_bottom - list_top;
    let title_h = 20;
    let section_gap = 10;
    let list_h = ((region_h - section_gap) / 2 - title_h - 2).max(40);

    let enabled_title_y = list_top;
    let enabled_list_y = enabled_title_y + title_h + 2;
    let disabled_title_y = enabled_list_y + list_h + section_gap;
    let disabled_list_y = disabled_title_y + title_h + 2;

    let side_btn_w = 100;
    let side_btn_h = 26;
    let side_step = 30;
    let side_x = w - margin - side_btn_w;
    let list_w = (side_x - gap - margin).max(200);

    ui.enabled_title.set_position(margin, enabled_title_y);
    ui.enabled_title.set_size(list_w as u32, title_h as u32);
    ui.enabled_list.set_position(margin, enabled_list_y);
    ui.enabled_list.set_size(list_w as u32, list_h as u32);

    // 右侧按钮列：添加文件 / 删除 / 禁用 / 屏蔽 / 屏蔽管理（从上到下）
    ui.add_btn.set_position(side_x, enabled_list_y);
    ui.add_btn.set_size(side_btn_w as u32, side_btn_h as u32);
    ui.delete_btn.set_position(side_x, enabled_list_y + side_step);
    ui.delete_btn
        .set_size(side_btn_w as u32, side_btn_h as u32);
    ui.disable_btn.set_position(side_x, enabled_list_y + side_step * 2);
    ui.disable_btn
        .set_size(side_btn_w as u32, side_btn_h as u32);
    ui.block_btn.set_position(side_x, enabled_list_y + side_step * 3);
    ui.block_btn
        .set_size(side_btn_w as u32, side_btn_h as u32);
    ui.blocked_btn
        .set_position(side_x, enabled_list_y + side_step * 4);
    ui.blocked_btn
        .set_size(side_btn_w as u32, side_btn_h as u32);

    ui.disabled_title.set_position(margin, disabled_title_y);
    ui.disabled_title.set_size(list_w as u32, title_h as u32);
    ui.disabled_list.set_position(margin, disabled_list_y);
    ui.disabled_list.set_size(list_w as u32, list_h as u32);

    ui.enable_btn.set_position(side_x, disabled_list_y);
    ui.enable_btn
        .set_size(side_btn_w as u32, side_btn_h as u32);

    // ---- 底部日志面板 + 状态栏 ----
    ui.log_title.set_position(margin, log_top + 4);
    ui.log_title.set_size(80, 18);

    let clear_w = 56;
    let clear_h = 26;
    ui.clear_log_btn
        .set_position(w - margin - clear_w, log_top);
    ui.clear_log_btn.set_size(clear_w as u32, clear_h as u32);

    let log_box_y = log_top + clear_h;
    unsafe {
        MoveWindow(
            ui.log_rich,
            margin,
            log_box_y,
            (w - margin * 2).max(120),
            (bottom - log_box_y - 4).max(40),
            1,
        );
    }

    // 状态栏分三段：操作状态 / 插件统计 / 作者版本（右对齐段）。
    set_status_parts(ui, w);

    // 屏蔽窗口若已创建，跟随主窗口重排（固定逻辑，不依赖主窗口尺寸）。
    if let Some(bw) = ui.blocked_win.borrow().as_ref() {
        bw.layout();
    }
}

/// 按系统 DPI 换算像素值（以 96 DPI 为基准），让自建字体与系统默认字体同步缩放。
fn scale_for_dpi(value: i32) -> i32 {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return value;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX);
        ReleaseDC(std::ptr::null_mut(), hdc);
        if dpi <= 0 {
            value
        } else {
            (value * dpi + 48) / 96
        }
    }
}

/// 将 Rust 字符串转换为以 \0 结尾的 UTF-16 缓冲区，供 Win32 API 调用使用。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 底部日志面板的字体（进程内复用，不释放）。
static LOG_FONT: AtomicPtr<winapi::ctypes::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 创建日志面板使用的字体（与主界面一致的宋体 9pt）。
fn log_font() -> HFONT {
    let cached = LOG_FONT.load(Ordering::Relaxed);
    if !cached.is_null() {
        return cached as HFONT;
    }
    let face: Vec<u16> = "宋体\0".encode_utf16().collect();
    let font = unsafe {
        CreateFontW(
            scale_for_dpi(12),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH | FF_DONTCARE,
            face.as_ptr(),
        )
    };
    LOG_FONT.store(font as *mut winapi::ctypes::c_void, Ordering::Relaxed);
    font
}

/// 校验保存的窗口位置/尺寸。
///
/// 场景：窗口曾在扩展显示器上关闭，之后扩展屏被拔掉再启动，
/// 保存的坐标落在不存在的显示器上，窗口「看不见」。这里保证标题栏
/// 至少有一部分落在某个显示器工作区内，否则回到主屏居中。
fn sanitize_window_cfg(cfg: &mut config::WindowCfg) {
    let mut primary: RECT = unsafe { std::mem::zeroed() };
    let got = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut primary as *mut RECT as *mut winapi::ctypes::c_void,
            0,
        )
    } != 0;
    if !got || primary.right <= primary.left || primary.bottom <= primary.top {
        primary = RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
        };
    }

    let mut works: Vec<RECT> = Vec::new();
    unsafe extern "system" fn collect(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            (&mut *(data as *mut Vec<RECT>)).push(info.rcWork);
        }
        1
    }
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut works as *mut Vec<RECT> as LPARAM,
        );
    }
    if works.is_empty() {
        works.push(primary);
    }

    fit_window_to_workspaces(cfg, &works, primary);
}

fn rect_intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// 把窗口收进 `works` 中的某个显示器工作区；`primary` 主屏用于兜底居中。
fn fit_window_to_workspaces(cfg: &mut config::WindowCfg, works: &[RECT], primary: RECT) {
    let pw = (primary.right - primary.left).max(1);
    let ph = (primary.bottom - primary.top).max(1);
    let title_h = cfg.h.max(1).min(scale_for_dpi(32).max(24));
    let title = RECT {
        left: cfg.x,
        top: cfg.y,
        right: cfg.x.saturating_add(cfg.w.max(1)),
        bottom: cfg.y.saturating_add(title_h),
    };

    let target = works.iter().find(|w| rect_intersects(&title, w)).copied();
    let Some(target) = target else {
        cfg.w = cfg.w.clamp(MIN_WINDOW_W.min(pw), pw);
        cfg.h = cfg.h.clamp(MIN_WINDOW_H.min(ph), ph);
        cfg.x = primary.left + (pw - cfg.w) / 2;
        cfg.y = primary.top + (ph - cfg.h) / 2;
        return;
    };

    let ww = (target.right - target.left).max(1);
    let wh = (target.bottom - target.top).max(1);
    cfg.w = cfg.w.min(ww).max(MIN_WINDOW_W.min(ww));
    cfg.h = cfg.h.min(wh).max(MIN_WINDOW_H.min(wh));
    cfg.x = cfg.x.clamp(target.left, (target.right - cfg.w).max(target.left));
    cfg.y = cfg.y.clamp(target.top, (target.bottom - cfg.h).max(target.top));
}

/// 取状态栏实际高度；尚未完成首次 WM_SIZE 时退回默认高度。
fn status_bar_height(ui: &Ui) -> i32 {
    let hwnd = match ui.status_bar.handle.hwnd() {
        Some(h) => h,
        None => return scale_for_dpi(18),
    };
    let mut rect = winapi::shared::windef::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { winapi::um::winuser::GetWindowRect(hwnd, &mut rect) } != 0 {
        (rect.bottom - rect.top).max(scale_for_dpi(18))
    } else {
        scale_for_dpi(18)
    }
}

/// 按窗口宽度重设状态栏分段：#23 参考 eMule 的左中右三段式。
fn set_status_parts(ui: &Ui, width: i32) {
    let hwnd = match ui.status_bar.handle.hwnd() {
        Some(h) => h,
        None => return,
    };
    // 按实测文字宽度分栏；窗口过窄时先压缩统计段，保证左侧操作状态可读。
    let min_status = (width / 5).clamp(120, 180);
    let pad = 28;
    let mut stats_w = ui.status_stats_w.get().max(80);
    let mut author_w = ui.status_author_w.get().max(80);
    let avail = (width - min_status).max(240);
    if stats_w + author_w + pad * 2 > avail {
        let text_avail = (avail - pad * 2).max(160);
        let scale = text_avail as f32 / (stats_w + author_w) as f32;
        stats_w = ((stats_w as f32 * scale) as i32).max(80);
        author_w = ((author_w as f32 * scale) as i32).max(80);
    }
    let stats_w = stats_w + pad;
    let author_w = author_w + pad;
    let parts: [i32; 3] = [
        (width - stats_w - author_w).max(100),
        width - author_w,
        -1,
    ];
    unsafe {
        SendMessageW(hwnd, SB_SETPARTS, 3, parts.as_ptr() as isize);
    }
}

/// 用状态栏当前字体量出文本像素宽度，避免高 DPI 下分段文字被截断。
fn measure_status_text(ui: &Ui, text: &str) -> i32 {
    let hwnd = match ui.status_bar.handle.hwnd() {
        Some(h) => h,
        None => return 0,
    };
    unsafe {
        let hdc = GetDC(hwnd);
        if hdc.is_null() {
            return 0;
        }
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
        let old = if font.is_null() {
            std::ptr::null_mut()
        } else {
            SelectObject(hdc, font as HGDIOBJ)
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size: SIZE = std::mem::zeroed();
        let ok = GetTextExtentPoint32W(hdc, wide.as_ptr(), wide.len() as i32, &mut size);
        if !old.is_null() {
            SelectObject(hdc, old);
        }
        ReleaseDC(hwnd, hdc);
        if ok != 0 {
            size.cx
        } else {
            0
        }
    }
}

thread_local! {
    /// 状态栏原始窗口过程（经典子类化保存）。
    static ORIGINAL_STATUS_PROC: RefCell<Option<isize>> = RefCell::new(None);
    /// 状态栏句柄，用于子类过程中识别 WM_DRAWITEM 来源。
    static STATUS_BAR_HWND: RefCell<Option<HWND>> = RefCell::new(None);
}

/// 状态栏子类过程：仅拦截作者段的 WM_DRAWITEM，用于绘制蓝色下划线超链接。
/// 注意：WM_DRAWITEM 发送给父窗口（主窗口），dis.hwndItem 是状态栏句柄，dis.itemID 是分段索引。
unsafe extern "system" fn status_subclass_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if msg == WM_DRAWITEM {
        let dis = &*(lparam as *const winapi::um::winuser::DRAWITEMSTRUCT);
        // 只处理状态栏的作者段（第 3 段，索引 2）
        // 验证 hwndItem 是状态栏句柄
        let status_hwnd = STATUS_BAR_HWND.with(|c| *c.borrow());
        if let Some(status_hwnd) = status_hwnd {
            if dis.hwndItem == status_hwnd && dis.itemID == 2 {
                draw_author_link(dis);
                return 1;
            }
        }
    }
    // 转发给原始窗口过程
    ORIGINAL_STATUS_PROC.with(|c| {
        if let Some(old_proc) = *c.borrow() {
            let proc: unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> isize = std::mem::transmute(old_proc);
            proc(hwnd, msg, wparam, lparam)
        } else {
            0
        }
    })
}

thread_local! {
    /// 状态栏作者段当前文字（owner-draw 时由 WM_DRAWITEM 读取）。
    static AUTHOR_LINK_TEXT: RefCell<String> = RefCell::new(String::new());
}

/// 作者段的下划线字体（进程内复用，不释放）。
static LINK_FONT: AtomicPtr<winapi::ctypes::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 创建蓝色下划线样式所需的下划线字体。
fn link_font() -> HFONT {
    let cached = LINK_FONT.load(Ordering::Relaxed);
    if !cached.is_null() {
        return cached as HFONT;
    }
    let face: Vec<u16> = "宋体\0".encode_utf16().collect();
    let font = unsafe {
        CreateFontW(
            scale_for_dpi(11),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            1, // 下划线
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH | FF_DONTCARE,
            face.as_ptr(),
        )
    };
    LINK_FONT.store(font as *mut winapi::ctypes::c_void, Ordering::Relaxed);
    font
}

/// 把状态栏作者段设为 owner-draw，显示为蓝色带下划线的超链接。
fn set_author_link(ui: &Ui, text: &str) {
    AUTHOR_LINK_TEXT.with(|c| *c.borrow_mut() = text.to_string());
    if let Some(hwnd) = ui.status_bar.handle.hwnd() {
        unsafe {
            SendMessageW(hwnd, SB_SETTEXTW, 2 | SBT_OWNERDRAW | SBT_NOBORDERS, 0);
        }
    }
}

/// 绘制状态栏作者段（WM_DRAWITEM）。
unsafe fn draw_author_link(dis: &winapi::um::winuser::DRAWITEMSTRUCT) {
    let bg = GetSysColorBrush(COLOR_BTNFACE);
    if !bg.is_null() {
        FillRect(dis.hDC, &dis.rcItem, bg);
    }
    SetBkMode(dis.hDC, TRANSPARENT as i32);
    // LINK 蓝：RGB(0, 0, 238)，COLORREF 为 0x00BBGGRR。
    SetTextColor(dis.hDC, 0x00EE_0000);
    let font = link_font();
    let old = if font.is_null() {
        std::ptr::null_mut()
    } else {
        SelectObject(dis.hDC, font as HGDIOBJ)
    };
    let text = AUTHOR_LINK_TEXT.with(|c| c.borrow().clone());
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = dis.rcItem;
    rc.left += 4;
    rc.right -= 2;
    DrawTextW(
        dis.hDC,
        wide.as_ptr(),
        wide.len() as i32,
        &mut rc,
        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    if !old.is_null() {
        SelectObject(dis.hDC, old);
    }
}

/// 当前鼠标是否落在状态栏作者段内（只有这一段是超链接）。
fn status_click_on_author(ui: &Ui) -> bool {
    let hwnd = match ui.status_bar.handle.hwnd() {
        Some(h) => h,
        None => return false,
    };
    let mut part: RECT = unsafe { std::mem::zeroed() };
    let ok = unsafe { SendMessageW(hwnd, SB_GETRECT, 2, &mut part as *mut RECT as LPARAM) };
    if ok == 0 {
        return false;
    }
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut pt) == 0 {
            return false;
        }
        ScreenToClient(hwnd, &mut pt);
    }
    pt.x >= part.left && pt.x < part.right && pt.y >= part.top && pt.y < part.bottom
}

/// 打开项目主页（作者段点击）。
fn open_project_page(ui: &Ui) {
    let url = "https://github.com/EliwiiKeeya/war3-plugin-manager\0";
    let wide: Vec<u16> = url.encode_utf16().collect();
    unsafe {
        ShellExecuteW(
            hwnd_of(&ui.window),
            null_mut(),
            wide.as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL as i32,
        );
    }
}

fn on_event(
    ui: &Ui,
    state: &Rc<RefCell<AppState>>,
    evt: nwg::Event,
    evt_data: &nwg::EventData,
    handle: nwg::ControlHandle,
) {
    match evt {
        nwg::Event::OnWindowClose if handle == ui.window.handle => {
            save_window(ui, state);
            nwg::stop_thread_dispatch();
        }
        // 还原会触发 OnResize；最大化/最小化单独触发，确保布局重算。
        nwg::Event::OnResize if handle == ui.window.handle => {
            apply_layout(ui);
            update_status_bar_text(ui, state);
        }
        nwg::Event::OnWindowMaximize if handle == ui.window.handle => {
            apply_layout(ui);
            update_status_bar_text(ui, state);
        }
        // 最小化时客户区为 0×0，跳过布局；还原时由 OnResize 重新计算。
        nwg::Event::OnWindowMinimize if handle == ui.window.handle => {}
        nwg::Event::OnMinMaxInfo => {
            if let nwg::EventData::OnMinMaxInfo(mmi) = evt_data {
                mmi.set_min_size(MIN_WINDOW_W, MIN_WINDOW_H);
            }
        }
        // Delete / Shift+Delete 在 OnKeyPress 中处理（见 handle_accel）。
        nwg::Event::OnKeyPress => {
            if let nwg::EventData::OnKey(vk) = evt_data {
                handle_accel(*vk, ui, state);
            }
        }
        // 顶部按钮
        nwg::Event::OnButtonClick if handle == ui.choose_btn.handle => choose_root(ui, state),
        nwg::Event::OnButtonClick if handle == ui.open_dir_btn.handle => open_warcraft_dir(ui, state),
        nwg::Event::OnButtonClick if handle == ui.refresh_btn.handle => {
            state.borrow_mut().reload();
            log::append("刷新插件列表");
            set_status(state, "已刷新");
            refresh_ui(ui, &state.borrow());
        }
        nwg::Event::OnButtonClick if handle == ui.add_btn.handle => add_files(ui, state),
        // #29 新增：已启用列表右侧“删除”按钮
        nwg::Event::OnButtonClick if handle == ui.delete_btn.handle => {
            delete_selected(ui, state, false, DeleteScope::Enabled)
        }
        // 日志面板只清界面，不删除磁盘历史日志。
        nwg::Event::OnButtonClick if handle == ui.clear_log_btn.handle => {
            log::clear();
            refresh_log(ui);
        }
        nwg::Event::OnButtonClick if handle == ui.disable_btn.handle => disable_selected(ui, state),
        // #29 新增：已启用列表右侧“屏蔽”按钮
        nwg::Event::OnButtonClick if handle == ui.block_btn.handle => block_selected(ui, state),
        nwg::Event::OnButtonClick if handle == ui.enable_btn.handle => enable_selected(ui, state),
        nwg::Event::OnButtonClick if handle == ui.blocked_btn.handle => {
            open_blocked_manager(ui, state)
        }
        nwg::Event::OnListViewDoubleClick if handle == ui.enabled_list.handle => {
            disable_selected(ui, state)
        }
        nwg::Event::OnListViewDoubleClick if handle == ui.disabled_list.handle => {
            enable_selected(ui, state)
        }
        nwg::Event::OnListViewItemChanged if handle == ui.enabled_list.handle => {}
        nwg::Event::OnListViewItemChanged if handle == ui.disabled_list.handle => {}
        nwg::Event::OnListViewRightClick if handle == ui.enabled_list.handle => {
            if let nwg::EventData::OnListViewItemIndex { row_index, .. } = evt_data {
                if *row_index != usize::MAX {
                    ui.enabled_list.select_item(*row_index as usize, true);
                    ui.enabled_list.set_focus();
                    let mut pt = POINT { x: 0, y: 0 };
                    unsafe { winapi::um::winuser::GetCursorPos(&mut pt) };
                    ui.enabled_menu.popup(pt.x, pt.y);
                }
            }
        }
        nwg::Event::OnListViewRightClick if handle == ui.disabled_list.handle => {
            if let nwg::EventData::OnListViewItemIndex { row_index, .. } = evt_data {
                if *row_index != usize::MAX {
                    ui.disabled_list.select_item(*row_index as usize, true);
                    ui.disabled_list.set_focus();
                    let mut pt = POINT { x: 0, y: 0 };
                    unsafe { winapi::um::winuser::GetCursorPos(&mut pt) };
                    ui.disabled_menu.popup(pt.x, pt.y);
                }
            }
        }
        // 右键菜单（已启用）
        nwg::Event::OnMenuItemSelected if handle == ui.disable_menu_item.handle => {
            disable_selected(ui, state)
        }
        nwg::Event::OnMenuItemSelected if handle == ui.delete_menu_item.handle => {
            delete_selected(ui, state, false, DeleteScope::Enabled)
        }
        nwg::Event::OnMenuItemSelected if handle == ui.open_folder_menu_item.handle => {
            open_selected_folder(ui, &state.borrow().enabled, false)
        }
        // 右键菜单（已禁用）
        nwg::Event::OnMenuItemSelected if handle == ui.enable_menu_item.handle => {
            enable_selected(ui, state)
        }
        nwg::Event::OnMenuItemSelected if handle == ui.delete_menu_item2.handle => {
            delete_selected(ui, state, false, DeleteScope::Disabled)
        }
        nwg::Event::OnMenuItemSelected if handle == ui.open_folder_menu_item2.handle => {
            open_selected_folder(ui, &state.borrow().disabled, true)
        }
        // 顶部菜单栏 - 文件(F)
        nwg::Event::OnMenuItemSelected if handle == ui.mi_choose_dir.handle => choose_root(ui, state),
        nwg::Event::OnMenuItemSelected if handle == ui.mi_open_warcraft_dir.handle => {
            open_warcraft_dir(ui, state)
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_refresh.handle => {
            state.borrow_mut().reload();
            log::append("刷新插件列表");
            set_status(state, "已刷新");
            refresh_ui(ui, &state.borrow());
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_exit.handle => {
            save_window(ui, state);
            nwg::stop_thread_dispatch();
        }
        // 顶部菜单栏 - 编辑(E)
        nwg::Event::OnMenuItemSelected if handle == ui.mi_undo.handle => undo_last(ui, state),
        nwg::Event::OnMenuItemSelected if handle == ui.mi_copy.handle => copy_selected(ui, state),
        nwg::Event::OnMenuItemSelected if handle == ui.mi_paste.handle => paste_from_clipboard(ui, state),
        nwg::Event::OnMenuItemSelected if handle == ui.mi_delete.handle => {
            delete_selected(ui, state, false, DeleteScope::Active)
        }
        // 顶部菜单栏 - 工具(T)
        // 无待安装时=手动全量嗅探；有待安装时=先补扫描再查看。
        nwg::Event::OnMenuItemSelected if handle == ui.mi_sniff.handle => {
            let mut st = state.borrow_mut();
            // 始终先补扫描，捡起心跳尚未捡起的新文件；手动嗅探不受历史基线限制。
            st.last_scan = 0;
            st.poll_manual();
            if st.pending.is_empty() {
                st.status = "已重新嗅探".to_string();
                drop(st);
                refresh_ui(ui, &state.borrow());
                maybe_auto_review(ui, state);
            } else {
                drop(st);
                review_pending(ui, state);
            }
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_watch_roots.handle => {
            open_sniff_editor(ui, state, SniffEditKind::Folders);
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_sniff_names.handle => {
            open_sniff_editor(ui, state, SniffEditKind::Types);
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_open_log.handle => log::open_in_notepad(),
        // 顶部菜单栏 - 工具(T)：在“运行”对话框中启用 w3p（App Paths 注册表，HKCU，无需管理员权限）。
        nwg::Event::OnMenuItemSelected if handle == ui.mi_run_dialog.handle => {
            let new_val = !state.borrow().config.run_dialog_enabled;
            let hwnd = hwnd_of(&ui.window);
            match set_run_dialog(new_val, hwnd) {
                Ok(written) => {
                    let mut st = state.borrow_mut();
                    st.config.run_dialog_enabled = new_val && written;
                    let _ = st.config.save();
                    ui.mi_run_dialog.set_checked(st.config.run_dialog_enabled);
                    if st.config.run_dialog_enabled {
                        if let Ok(exe) = std::env::current_exe() {
                            log::append(&format!(
                                "已在“运行”对话框中启用 w3p：任意位置 Win+R 输入 w3p 即可启动程序（{}）",
                                exe.display()
                            ));
                        } else {
                            log::append("已在“运行”对话框中启用 w3p：任意位置 Win+R 输入 w3p 即可启动程序");
                        }
                    } else if new_val && !written {
                        log::append("用户取消：未更改“运行”对话框中的 w3p 注册表项");
                    } else {
                        log::append("已取消在“运行”对话框中启用 w3p");
                    }
                }
                Err(e) => {
                    log::append(&format!("写入“运行”启用注册表失败：{}", e));
                }
            }
        }
        // 顶部菜单栏 - 选项(O)
        nwg::Event::OnMenuItemSelected if handle == ui.mi_auto_sniff.handle => {
            let new_val;
            {
                let mut st = state.borrow_mut();
                st.config.auto_sniff = !st.config.auto_sniff;
                let _ = st.config.save();
                new_val = st.config.auto_sniff;
            }
            ui.mi_auto_sniff.set_checked(new_val);
            log::append(if new_val {
                "已开启自动嗅探"
            } else {
                "已关闭自动嗅探（仍可通过「工具 → 嗅探插件」手动嗅探）"
            });
            refresh_log(ui);
        }
        nwg::Event::OnMenuItemSelected if handle == ui.mi_ask_on_sniff.handle => {
            let new_val;
            {
                let mut st = state.borrow_mut();
                st.config.ask_on_sniff = !st.config.ask_on_sniff;
                let _ = st.config.save();
                new_val = st.config.ask_on_sniff;
            }
            ui.mi_ask_on_sniff.set_checked(new_val);
        }
        // #28 点击状态栏作者段（@Eliwii_Keeya）打开 GitHub 项目页。
        // WM_LBUTTONDOWN 与 WM_LBUTTONUP 都会映射到 OnMousePress，
        // 只处理按下事件，且需命中作者段，避免一次点击打开两遍。
        nwg::Event::OnMousePress(nwg::MousePressEvent::MousePressLeftDown)
            if handle == ui.status_bar.handle && status_click_on_author(ui) =>
        {
            open_project_page(ui);
        }
        nwg::Event::OnFileDrop => {
            if let nwg::EventData::OnFileDrop(files) = evt_data {
                let paths = files.files();
                install_files(ui, state, &paths);
            }
        }
        nwg::Event::OnTimerTick if handle == ui.timer.handle => {
            on_heartbeat(ui, state);
        }
        // 鼠标移动：左键按下并超过系统拖动阈值时启动 DoDragDrop
        // 不拦截 OnMousePress，避免干扰列表正常左键选择
        nwg::Event::OnMouseMove if handle == ui.enabled_list.handle || handle == ui.disabled_list.handle => {
            let left_down = unsafe { winapi::um::winuser::GetKeyState(winapi::um::winuser::VK_LBUTTON as i32) } < 0;
            let (should_drag, list_hwnd) = DRAG_STATE.with(|s| {
                let mut st = s.borrow_mut();
                if !left_down {
                    st.dragging = false;
                    return (false, 0);
                }
                if !st.dragging {
                    let mut pt = POINT { x: 0, y: 0 };
                    unsafe { winapi::um::winuser::GetCursorPos(&mut pt) };
                    st.dragging = true;
                    st.start_pt = pt;
                    st.list_hwnd = handle.hwnd().map(|h| h as isize).unwrap_or(0);
                    return (false, 0);
                }
                let start = st.start_pt;
                let hwnd = st.list_hwnd;
                drop(st);
                let mut cur = POINT { x: 0, y: 0 };
                unsafe { winapi::um::winuser::GetCursorPos(&mut cur) };
                let exceeded = is_drag_threshold_exceeded(start, cur);
                if exceeded {
                    let mut st2 = s.borrow_mut();
                    st2.dragging = false;
                    (true, hwnd)
                } else {
                    (false, 0)
                }
            });
            if should_drag {
                start_drag_drop(ui, state, list_hwnd);
                let _ = list_hwnd;
            }
        }
        _ => {}
    }
}

fn save_window(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    // window.size() 返回客户区，而启动时 builder.size() 设置的是外框尺寸；
    // 这里用 GetWindowRect 保存外框，避免每次启动窗口都变大一圈。
    let hwnd = hwnd_of(&ui.window);
    let mut rect = winapi::shared::windef::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let (w, h) = if unsafe { winapi::um::winuser::GetWindowRect(hwnd, &mut rect) } != 0 {
        (rect.right - rect.left, rect.bottom - rect.top)
    } else {
        let (w, h) = ui.window.size();
        (w as i32, h as i32)
    };
    let (x, y) = ui.window.position();
    let mut st = state.borrow_mut();
    st.config.window.w = w;
    st.config.window.h = h;
    st.config.window.x = x;
    st.config.window.y = y;
    let _ = st.config.save();
}

/// 在 HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\App Paths\w3p.exe
/// 中写入或删除 App Paths 注册表项，实现 Win+R 输入 w3p 启动程序。
/// 使用 HKCU 根，无需管理员权限。
///
/// 返回 true 表示已成功写入/更新注册表；false 表示用户取消、已是当前路径
/// 或已注册程序存在且用户选择打开目录，均不应更改配置。
fn set_run_dialog(enable: bool, hwnd: HWND) -> Result<bool, String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (app_paths, _) = hkcu.create_subkey(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths",
    ).map_err(|e| format!("打开 App Paths 注册表失败：{}", e))?;

    if !enable {
        app_paths.delete_subkey_all("w3p.exe")
            .map_err(|e| format!("删除 w3p.exe 注册表项失败：{}", e))?;
        return Ok(true);
    }

    let exe = std::env::current_exe().map_err(|e| format!("获取当前 exe 路径失败：{}", e))?;
    let exe_path_str = exe.to_string_lossy().to_string();
    let exe_dir = exe.parent()
        .ok_or_else(|| "获取 exe 目录失败".to_string())?
        .to_string_lossy()
        .to_string();

    // 尝试打开已存在的 w3p.exe 子项，检查是否存在冲突
    match app_paths.open_subkey("w3p.exe") {
        Ok(w3p_key) => {
            // 读取已注册的默认值
            let registered: Option<String> = w3p_key.get_value("").ok();
            if let Some(registered_path) = registered {
                if registered_path != exe_path_str {
                    // 路径不同，检查已注册程序是否仍存在
                    if std::path::Path::new(&registered_path).exists() {
                        // 已注册程序存在，弹窗询问用户如何处理
                        let result = dialogs::confirm_three_buttons(
                            hwnd,
                            "“运行”启用冲突",
                            "“运行”对话框中已注册其他 w3p",
                            &format!(
                                "注册表中已有 w3p 指向：{}\n\n与当前程序不同：{}\n\n已注册程序仍存在，请选择操作：",
                                registered_path,
                                exe_path_str
                            ),
                            "打开目录",
                            "覆盖",
                            "取消",
                        );
                        match result {
                            Some(dialogs::CustomButtonResult::First) => {
                                // 打开目录：打开已注册程序所在目录，不覆盖注册表
                                let dir = std::path::Path::new(&registered_path)
                                    .parent()
                                    .unwrap_or(std::path::Path::new(""))
                                    .to_string_lossy()
                                    .to_string();
                                let _ = std::process::Command::new("explorer.exe")
                                    .arg(&dir)
                                    .spawn();
                                return Ok(false);
                            }
                            Some(dialogs::CustomButtonResult::Second) => {
                                // 覆盖：继续下去写入
                            }
                            _ => {
                                // 取消或关闭对话框：不写入
                                return Ok(false);
                            }
                        }
                    }
                    // 已注册程序不存在，直接覆盖（继续下去写入）
                }
                // 路径相同，无冲突，仍重新写入以确保 Path 值正确
            }
        }
        Err(_) => {
            // w3p.exe 子项不存在，无冲突
        }
    }

    // 写入/覆盖注册表
    let (w3p_key, _) = app_paths.create_subkey("w3p.exe")
        .map_err(|e| format!("创建 w3p.exe 注册表项失败：{}", e))?;
    // "" 表示注册表默认值 (Default)
    w3p_key.set_value("", &exe_path_str)
        .map_err(|e| format!("写入 App Paths 默认值失败：{}", e))?;
    w3p_key.set_value("Path", &exe_dir)
        .map_err(|e| format!("写入 App Paths 路径失败：{}", e))?;
    Ok(true)
}

/// 启动时自愈：比对注册表中 w3p.exe 的路径与当前 exe 路径，不一致则直接覆盖更新。
/// 不弹窗、不询问，以当前运行的 exe 为准。用户移动/复制 exe 后，下次启动即可
/// 自动修复 Win+R 输入 w3p 失效的问题。
///
/// 前置判断：只有 App Paths\w3p.exe 项已存在时才做自愈。若用户在 UI 里已把“快捷启动”
/// 开关关掉（注册表项已删除），此处不自动重建，避免违背用户意愿。
fn heal_run_dialog() -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (app_paths, _) = hkcu.create_subkey(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths",
    ).map_err(|e| format!("打开 App Paths 注册表失败：{}", e))?;

    // 前置判断：注册表项不存在，说明用户未启用快捷启动，跳过自愈。
    // 使用 create_subkey 获取可写句柄（open_subkey 默认只读，会导致写入拒绝访问）。
    let w3p_key = match app_paths.create_subkey("w3p.exe") {
        Ok((k, _)) => k,
        Err(_) => return Ok(()),
    };

    let exe = std::env::current_exe().map_err(|e| format!("获取当前 exe 路径失败：{}", e))?;
    let exe_path_str = exe.to_string_lossy().to_string();
    let exe_dir = exe.parent()
        .ok_or_else(|| "获取 exe 目录失败".to_string())?
        .to_string_lossy()
        .to_string();

    let registered: Option<String> = w3p_key.get_value("").ok();
    if let Some(registered_path) = registered {
        if registered_path == exe_path_str {
            // 路径一致，无需更新
            return Ok(());
        }

        // 源文件存在性检查：App Paths 只存字符串，Windows 不校验文件是否真的存在。
        let source_exists = std::path::Path::new(&registered_path).exists();

        // 源文件存在或不存在，均视为需要关注的自愈事件，统一用 [警告] 前缀。
        if source_exists {
            log::append(&format!(
                "[警告] 检测到旧记录指向 {}，该文件存在，已更新为当前路径 {}",
                registered_path, exe_path_str
            ));
        } else {
            log::append(&format!(
                "[警告] 旧记录指向不存在的文件 {}，注册表曾处于失效状态，已修复为 {}",
                registered_path, exe_path_str
            ));
        }
    }

    // 直接覆盖/更新注册表（启动时自愈以当前运行的 exe 为准）
    w3p_key.set_value("", &exe_path_str)
        .map_err(|e| format!("写入 App Paths 默认值失败：{}", e))?;
    w3p_key.set_value("Path", &exe_dir)
        .map_err(|e| format!("写入 App Paths 路径失败：{}", e))?;
    Ok(())
}

fn set_status(state: &Rc<RefCell<AppState>>, text: &str) {
    state.borrow_mut().status = text.to_owned();
}

/// 仅更新状态栏文本（resize/maximize/minimize 后调用，不重绘列表）。
fn update_status_bar_text(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let st = state.borrow();
    let conflicts = st
        .enabled
        .iter()
        .filter(|p| p.state == State::Conflict)
        .count();

    let status = if st.root.as_os_str().is_empty() {
        "还没有选择魔兽目录，请点击右上角「选择目录...」".to_string()
    } else {
        st.status.clone()
    };

    let stats_text = format!(
        "已加载 {} | 禁用 {} | 冲突 {} | 屏蔽 {} 条",
        st.enabled.len(),
        st.disabled.len(),
        conflicts,
        st.config.blocked.len()
    );
    let author_text = format!("@Eliwii_Keeya  v{}", APP_VERSION);

    ui.status_bar
        .set_text(0, if status.is_empty() { "就绪" } else { &status });
    ui.status_bar.set_text(1, &stats_text);
    set_author_link(ui, &author_text);
}

fn refresh_ui(ui: &Ui, st: &AppState) {
    ui.path_label
        .set_text(&format!("魔兽目录：{}", st.root.display()));
    ui.enabled_title
        .set_text(&format!("已启用（{}）", st.enabled.len()));
    ui.disabled_title
        .set_text(&format!("已禁用（{}）", st.disabled.len()));
    fill_list(&ui.enabled_list, &st.enabled, false);
    fill_list(&ui.disabled_list, &st.disabled, true);

    let conflicts = st
        .enabled
        .iter()
        .filter(|p| p.state == State::Conflict)
        .count();

    // 状态栏只显示操作结果；冲突数量已在统计段和“备注”列体现，避免重复占用宽度。
    let status = if st.root.as_os_str().is_empty() {
        "还没有选择魔兽目录，请点击右上角「选择目录...」".to_string()
    } else {
        st.status.clone()
    };

    // #23 分段状态栏（参考 eMule）：左状态 / 中统计 / 右作者版本。
    let stats_text = format!(
        "已加载 {} | 禁用 {} | 冲突 {} | 屏蔽 {} 条",
        st.enabled.len(),
        st.disabled.len(),
        conflicts,
        st.config.blocked.len()
    );
    let author_text = format!("@Eliwii_Keeya  v{}", APP_VERSION);

    ui.status_bar
        .set_text(0, if status.is_empty() { "就绪" } else { &status });
    ui.status_bar.set_text(1, &stats_text);
    set_author_link(ui, &author_text);

    // 文字随插件数量/DPI 变化，按实测宽度重新分段，避免尾部被截断。
    ui.status_stats_w
        .set(measure_status_text(ui, &stats_text).max(80));
    ui.status_author_w
        .set(measure_status_text(ui, &author_text).max(80));

    let (cw, _) = ui.window.size();
    set_status_parts(ui, cw as i32);

    refresh_log(ui);
}

/// #27 日志面板按版本号刷新，并自动滚到最新一行。
/// 日志面板按版本号刷新，并自动滚到最后一行。
/// [警告] 前缀的行已在日志写入时标记，此处只按原文逐行显示，不再单独设置颜色。
fn refresh_log(ui: &Ui) {
    let version = log::version();
    if ui.log_version.get() == version {
        return;
    }
    ui.log_version.set(version);
    let lines = log::snapshot();

    unsafe {
        // 清空 RichEdit 内容。
        SendMessageW(ui.log_rich, WM_SETTEXT, 0, 0 as LPARAM);

        let mut char_pos: i32 = 0;
        for line in &lines {
            // EM_REPLACESEL 需要以 \0 结尾的 UTF-16 字符串，wide() 已自动追加。
            let wline: Vec<u16> = wide(line);
            let line_len = (wline.len() - 1) as i32; // 不计末尾的 \0

            // 将文本插入到当前光标位置（末尾）。
            SendMessageW(
                ui.log_rich,
                EM_SETSEL,
                char_pos as WPARAM,
                char_pos as LPARAM,
            );
            SendMessageW(
                ui.log_rich,
                EM_REPLACESEL,
                0,
                wline.as_ptr() as LPARAM,
            );

            char_pos += line_len;

            // 换行符（也需要 \0 结尾）。
            let crlf: Vec<u16> = wide("\r\n");
            SendMessageW(
                ui.log_rich,
                EM_SETSEL,
                char_pos as WPARAM,
                char_pos as LPARAM,
            );
            SendMessageW(
                ui.log_rich,
                EM_REPLACESEL,
                0,
                crlf.as_ptr() as LPARAM,
            );
            char_pos += 2;
        }

        // 滚动到最后一行。
        SendMessageW(ui.log_rich, EM_SETSEL, -1i32 as WPARAM, -1i32 as LPARAM);
        SendMessageW(ui.log_rich, EM_SCROLLCARET, 0, 0);
    }
}



fn fill_list(list: &nwg::ListView, plugins: &[Plugin], show_disabled_suffix: bool) {
    list.set_redraw(false);
    list.clear();
    for p in plugins {
        // #25 禁用列表的相对路径列显示真实文件名（含 .disabled），方便观察。
        let rel = if show_disabled_suffix && p.state == State::Disabled {
            format!("{}.disabled", p.rel_path)
        } else if show_disabled_suffix && p.state == State::Conflict {
            format!("{}.disabled", p.rel_path)
        } else {
            p.rel_path.clone()
        };
        list.insert_items_row(
            None,
            &[
                item(0, &p.base_name),
                item(1, &human_size(p.size)),
                item(2, &rel),
            ],
        );
    }
    list.set_redraw(true);
}

fn item(column: i32, text: &str) -> nwg::InsertListViewItem {
    nwg::InsertListViewItem {
        index: None,
        column_index: column,
        text: Some(text.to_owned()),
    }
}

fn selected_plugins(list: &nwg::ListView, plugins: &[Plugin]) -> Vec<Plugin> {
    list.selected_items()
        .into_iter()
        .filter_map(|i| plugins.get(i).cloned())
        .collect()
}

/// Delete = 回收站；Shift+Delete = 永久删除。Ctrl 组合键另行处理。
fn handle_accel(vk: u32, ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let ctrl = unsafe { winapi::um::winuser::GetKeyState(winapi::um::winuser::VK_CONTROL as i32) } < 0;
    if ctrl {
        match vk {
            0x5A => undo_last(ui, state),
            0x43 => {
                // 若焦点在日志 RichEdit 上，让 RichEdit 自己处理复制，不触发插件复制
                let focus = unsafe { GetFocus() };
                if !focus.is_null() && focus == ui.log_rich {
                    return;
                }
                copy_selected(ui, state);
            },
            0x56 => paste_from_clipboard(ui, state),
            _ => {}
        }
        return;
    }
    if vk == winapi::um::winuser::VK_DELETE as u32 {
        let shift = unsafe { winapi::um::winuser::GetKeyState(winapi::um::winuser::VK_SHIFT as i32) } < 0;
        delete_selected(ui, state, shift, DeleteScope::Active);
    }
}

/// 嗅探到新插件且开启自动嗅探与询问时，自动弹出 review。
/// 重入保护由 `review_pending` 的 `reviewing` 锁统一负责。
fn maybe_auto_review(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let (auto_sniff, ask, has_pending, paused) = {
        let st = state.borrow();
        (
            st.config.auto_sniff,
            st.config.ask_on_sniff,
            !st.pending.is_empty(),
            st.auto_review_paused,
        )
    };
    if !auto_sniff || !ask || !has_pending || paused {
        return;
    }
    // 游戏运行中不自动弹窗打断；等游戏关闭后再提示（不额外弹警告框）。
    if detect::is_game_running() {
        return;
    }
    review_pending(ui, state);
}

/// 250ms 心跳：
/// - 下载目录有变更通知时立即嗅探（#18），并做 4 秒一次的兜底扫描；
/// - 根目录通知到达时立即重载列表（#26），另有 4 秒兜底扫描。
fn on_heartbeat(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    cleanup_blocked_window(ui, state);
    cleanup_sniff_window(ui, state);
    let first_run_pending = state.borrow().first_run_pending;
    if first_run_pending {
        state.borrow_mut().first_run_pending = false;
        first_run_detect(ui, state);
    }
    let now = config::now_unix();
    let (watch_dirty, need_fallback, need_root_refresh, root_dirty) = {
        let st = state.borrow();
        (
            st.fs.take_dirty(),
            now - st.last_scan >= 4,
            now - st.last_root_refresh >= 4,
            st.root_fs.take_dirty(),
        )
    };

    if watch_dirty || need_fallback {
        let mut st = state.borrow_mut();
        if st.config.auto_sniff {
            st.poll();
        } else if watch_dirty {
            // 关闭自动嗅探时仍响应目录删除/重命名事件，清理失效的忽略记录。
            st.prune_stale_ignored();
        }
    }

    let refresh_requested = state.borrow().refresh_requested;
    if root_dirty || need_root_refresh || refresh_requested {
        let changed = {
            let mut st = state.borrow_mut();
            st.last_root_refresh = now;
            let before = (st.enabled.len(), st.disabled.len());
            st.reload();
            let counts_changed = before != (st.enabled.len(), st.disabled.len());
            let requested = st.refresh_requested;
            st.refresh_requested = false;
            counts_changed || requested
        };
        if changed {
            refresh_ui(ui, &state.borrow());
        }
    }

    maybe_auto_review(ui, state);
    // 浏览器/心跳期间新增的日志（如嗅探发现）随时同步到日志面板。
    refresh_log(ui);
}

/// #20 首次启动：注册表/常见路径未命中时，枚举各盘符 Program Files 下的 Warcraft III。
fn first_run_detect(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let found = detect::scan_drives_for_warcraft();
    let accept = match &found {
        Some(path) => dialogs::confirm_directory(hwnd_of(&ui.window), &path.to_string_lossy()),
        None => false,
    };

    {
        let mut st = state.borrow_mut();
        st.config.first_run_done = true;
        if accept {
            if let Some(path) = found {
                st.root = path.clone();
                st.config.warcraft_path = path.to_string_lossy().to_string();
                st.reload();
                st.restart_root_watch();
                st.status = format!("已使用探测到的目录：{}", path.display());
                log::append(&format!("使用探测到的魔兽目录：{}", path.display()));
            }
        } else if found.is_some() {
            st.status = "已跳过自动探测，可随时点击「选择目录...」手动设置".to_string();
        }
        let _ = st.config.save();
    }
    refresh_ui(ui, &state.borrow());
}

fn hwnd_of(window: &nwg::Window) -> winapi::shared::windef::HWND {
    window.handle.hwnd().unwrap_or(std::ptr::null_mut())
}

fn choose_root(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    if !ui.folder_dialog.run(Some(&ui.window)) {
        return;
    }
    let picked = match ui.folder_dialog.get_selected_item() {
        Ok(item) => PathBuf::from(item),
        Err(_) => return,
    };

    if !detect::is_warcraft_dir(&picked) {
        let params = nwg::MessageParams {
            title: "确认目录",
            content: "该目录下没有找到 War3.exe 或 war3.mpq。\n\n确定这是魔兽争霸 III 的根目录吗？",
            buttons: nwg::MessageButtons::YesNo,
            icons: nwg::MessageIcons::Warning,
        };
        if nwg::modal_message(&ui.window, &params) != nwg::MessageChoice::Yes {
            return;
        }
    }

    {
        let mut st = state.borrow_mut();
        st.root = picked.clone();
        st.config.warcraft_path = picked.to_string_lossy().to_string();
        let _ = st.config.save();
        st.reload();
        st.restart_root_watch();
        st.status = format!("已切换到 {}", picked.display());
    }
    log::append(&format!("切换魔兽目录：{}", picked.display()));
    refresh_ui(ui, &state.borrow());
}

fn open_warcraft_dir(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let root = state.borrow().root.clone();
    if root.as_os_str().is_empty() || !root.exists() {
        nwg::modal_error_message(&ui.window, "目录不存在", "魔兽目录未设置或不存在。");
        return;
    }
    let _ = std::process::Command::new("explorer.exe")
        .arg(&root)
        .spawn();
}

fn add_files(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    if !ui.file_dialog.run(Some(&ui.window)) {
        return;
    }
    let items = match ui.file_dialog.get_selected_items() {
        Ok(items) => items,
        Err(_) => return,
    };
    let paths: Vec<String> = items
        .into_iter()
        .map(|s| s.to_string_lossy().to_string())
        .collect();
    install_files(ui, state, &paths);
}

fn check_game(ui: &Ui) -> bool {
    if detect::is_game_running() {
        nwg::modal_error_message(
            &ui.window,
            "游戏正在运行",
            "检测到魔兽争霸 III 正在运行。\n请先完全退出游戏，再启用或禁用插件。",
        );
        false
    } else {
        true
    }
}

fn disable_selected(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let plugins = selected_plugins(&ui.enabled_list, &state.borrow().enabled);
    if plugins.is_empty() {
        set_status(state, "请先在「已启用」列表里选择插件（可按住 Ctrl 多选）");
        refresh_ui(ui, &state.borrow());
        return;
    }
    if !check_game(ui) {
        return;
    }

    let mut errors = Vec::new();
    let mut done = 0;
    {
        let mut st = state.borrow_mut();
        for p in &plugins {
            match ops::disable(p) {
                Ok(u) => {
                    log::append(&u.label);
                    st.undo.push(u);
                    done += 1;
                }
                Err(e) => {
                    log::append(&format!("禁用失败：{}", e));
                    errors.push(e)
                }
            }
        }
        st.reload();
        st.status = summarize(done, &errors, "已禁用");
    }
    refresh_ui(ui, &state.borrow());
}

fn enable_selected(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let plugins = selected_plugins(&ui.disabled_list, &state.borrow().disabled);
    if plugins.is_empty() {
        set_status(state, "请先在「已禁用」列表里选择插件（可按住 Ctrl 多选）");
        refresh_ui(ui, &state.borrow());
        return;
    }
    if !check_game(ui) {
        return;
    }

    let mut errors = Vec::new();
    let mut done = 0;
    {
        let mut st = state.borrow_mut();
        for p in &plugins {
            match ops::enable(p) {
                Ok(u) => {
                    log::append(&u.label);
                    st.undo.push(u);
                    done += 1;
                }
                Err(e) => {
                    log::append(&format!("启用失败：{}", e));
                    errors.push(e)
                }
            }
        }
        st.reload();
        st.status = summarize(done, &errors, "已启用");
    }
    refresh_ui(ui, &state.borrow());
}

enum DeleteScope {
    Enabled,
    Disabled,
    /// 编辑菜单/键盘：以最近获得焦点的列表为准；都没有选中时回退到启用列表。
    Active,
}

/// 删除指定列表中选中的插件文件。
/// permanent=false 直接移入回收站（不再弹确认框）；true 为永久删除，执行前确认一次。
fn delete_selected(ui: &Ui, state: &Rc<RefCell<AppState>>, permanent: bool, scope: DeleteScope) {
    // 只取目标列表的选中项，避免误删另一个列表中残留的选中行。
    let plugins = match scope {
        DeleteScope::Enabled => selected_plugins(&ui.enabled_list, &state.borrow().enabled),
        DeleteScope::Disabled => selected_plugins(&ui.disabled_list, &state.borrow().disabled),
        DeleteScope::Active => {
            let en = selected_plugins(&ui.enabled_list, &state.borrow().enabled);
            let dis = selected_plugins(&ui.disabled_list, &state.borrow().disabled);
            // 优先当前焦点所在的列表；焦点无法判断时使用有选中项的列表。
            let disabled_focused = ui.disabled_list.focus();
            if disabled_focused && !dis.is_empty() {
                dis
            } else if !en.is_empty() {
                en
            } else {
                dis
            }
        }
    };

    if plugins.is_empty() {
        set_status(state, "请先在列表里选择要删除的插件（可按住 Ctrl 多选）");
        refresh_ui(ui, &state.borrow());
        return;
    }

    if !check_game(ui) {
        return;
    }

    // 普通删除直接进回收站可恢复，不再打断用户；永久删除不可恢复，仍然确认一次。
    if permanent {
        let names: Vec<String> = plugins
            .iter()
            .map(|p| p.base_name.clone())
            .collect();
        let content = format!(
            "将永久删除以下 {} 个插件（不可恢复）：\n\n{}\n\n确定继续吗？",
            plugins.len(),
            names.join("\n")
        );
        let params = nwg::MessageParams {
            title: "永久删除确认",
            content: &content,
            buttons: nwg::MessageButtons::YesNo,
            icons: nwg::MessageIcons::Warning,
        };
        if nwg::modal_message(&ui.window, &params) != nwg::MessageChoice::Yes {
            return;
        }
    }

    let mut done = 0usize;
    let mut errors = Vec::new();
    {
        let mut st = state.borrow_mut();
        for p in &plugins {
            // 冲突项同时存在启用/禁用两份文件，两份都要删。
            let mut targets: Vec<PathBuf> = Vec::new();
            if let Some(pb) = &p.enabled_path {
                targets.push(pb.clone());
            }
            if let Some(pb) = &p.disabled_path {
                targets.push(pb.clone());
            }
            for path in targets {
                match ops::delete(&path, permanent) {
                    Ok(()) => {
                        done += 1;
                        log::append(&format!(
                            "{} {}",
                            if permanent { "永久删除" } else { "移入回收站" },
                            path.display()
                        ));
                    }
                    Err(e) => {
                        log::append(&format!("删除失败：{}", e));
                        errors.push(e)
                    }
                }
            }
        }
        st.undo.clear();
        st.reload();
        st.status = summarize(done, &errors, if permanent { "已永久删除" } else { "已删除" });
    }
    refresh_ui(ui, &state.borrow());
}

fn undo_last(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let mut message = "没有可撤销的操作".to_string();
    {
        let mut st = state.borrow_mut();
        if let Some(u) = st.undo.pop() {
            // 屏蔽规则在撤销时不再作为“锁定”拦截条件；屏蔽项已从列表隐藏，
            // 能产生撤销记录的都是可见插件，因此传空保护名单。
            match ops::undo(&u, &[]) {
                Ok(()) => {
                    log::append(&format!("撤销 {}", u.label));
                    message = format!("已撤销 {}", u.label);
                }
                Err(e) => message = e,
            }
            st.reload();
        }
        st.status = message;
    }
    refresh_ui(ui, &state.borrow());
}

/// 取两个列表的选中项，合并去重后把实际文件路径写入剪贴板（CF_HDROP）。
fn copy_selected(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let mut paths: Vec<PathBuf> = Vec::new();
    {
        let st = state.borrow();
        for p in selected_plugins(&ui.enabled_list, &st.enabled)
            .into_iter()
            .chain(selected_plugins(&ui.disabled_list, &st.disabled).into_iter())
        {
            if let Some(path) = p.active_path() {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
    }
    if paths.is_empty() {
        set_status(state, "请先选择要复制的插件");
        refresh_ui(ui, &state.borrow());
        return;
    }
    match clipboard::copy_files(&paths) {
        Ok(()) => set_status(state, &format!("已复制 {} 个文件到剪贴板", paths.len())),
        Err(e) => set_status(state, &format!("复制失败：{}", e)),
    }
    refresh_ui(ui, &state.borrow());
}

/// 从剪贴板读取文件列表，交给 install_files 安装（保持源文件的启用/禁用语义）。
fn paste_from_clipboard(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let paths = match clipboard::paste_files() {
        Ok(p) => p,
        Err(e) => {
            set_status(state, &format!("读取剪贴板失败：{}", e));
            refresh_ui(ui, &state.borrow());
            return;
        }
    };
    if paths.is_empty() {
        set_status(state, "剪贴板里没有文件");
        refresh_ui(ui, &state.borrow());
        return;
    }
    let files: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    install_files(ui, state, &files);
}

fn summarize(done: usize, errors: &[String], verb: &str) -> String {
    let mut text = format!("{} {} 项", verb, done);
    if !errors.is_empty() {
        text.push_str(&format!("；失败 {} 项：{}", errors.len(), errors.join("；")));
    }
    text
}

fn choose_on_exists(ui: &Ui, target: &Path) -> OnExists {
    if !target.exists() {
        return OnExists::Overwrite;
    }
    let content = format!(
        "{} 已存在。\n\n是 = 覆盖\n否 = 保留两者（自动改名）\n取消 = 跳过",
        target.display()
    );
    let params = nwg::MessageParams {
        title: "文件已存在",
        content: &content,
        buttons: nwg::MessageButtons::YesNoCancel,
        icons: nwg::MessageIcons::Question,
    };
    match nwg::modal_message(&ui.window, &params) {
        nwg::MessageChoice::Yes => OnExists::Overwrite,
        nwg::MessageChoice::No => OnExists::KeepBoth,
        _ => OnExists::Skip,
    }
}

fn install_files(ui: &Ui, state: &Rc<RefCell<AppState>>, files: &[String]) {
    if !check_game(ui) {
        return;
    }

    let (root, delete_source) = {
        let st = state.borrow();
        (
            st.root.clone(),
            st.config.delete_source_after_install,
        )
    };
    let sniff_names = {
        let st = state.borrow();
        st.config.sniff_names.clone()
    };

    if root.as_os_str().is_empty() {
        nwg::modal_error_message(ui.window_handle(), "未设置魔兽目录", "请先选择魔兽争霸 III 的安装目录。");
        return;
    }

    let mut installed = 0;
    let mut errors = Vec::new();

    for file in files {
        let src = PathBuf::from(file);
        let name = match src.file_name() {
            Some(name) => name,
            None => {
                errors.push(format!("文件名无效：{}", file));
                continue;
            }
        };
        // 源文件名以 .disabled 结尾 → 装为已禁用态（保持源文件语义）；否则启用态。
        let disabled = name.to_string_lossy().to_ascii_lowercase().ends_with(".disabled");
        let target = root.join(name);

        let on_exists = choose_on_exists(ui, &target);
        if on_exists == OnExists::Skip {
            continue;
        }

        let result = if disabled {
            installer::install_file_to(&src, &root, on_exists, true, &sniff_names)
        } else {
            installer::install_file(&src, &root, on_exists, &sniff_names)
        };

        match result {
            Ok(dest) => {
                installed += 1;
                log::append(&format!("安装 {} -> {}", src.display(), dest.display()));
                if delete_source && src.parent() != Some(root.as_path()) {
                    if let Err(e) = installer::recycle(&src) {
                        errors.push(format!("源文件移入回收站失败：{}", e));
                    }
                }
            }
            Err(e) => {
                log::append(&format!("安装失败：{}", e));
                errors.push(e)
            }
        }
    }

    state.borrow_mut().reload();
    {
        let mut st = state.borrow_mut();
        st.status = summarize(installed, &errors, "已安装");
    }
    refresh_ui(ui, &state.borrow());

    let mut message = format!("已安装 {} 个插件到魔兽目录", installed);
    if !errors.is_empty() {
        message.push_str(&format!("\n\n以下 {} 项未完成：\n{}", errors.len(), errors.join("\n")));
    }
    nwg::modal_info_message(&ui.window, "安装结果", &message);
}

/// 弹出嗅探询问框并处理候选。
///
/// 带 `reviewing` 重入锁：模态对话框的消息循环里定时器仍会触发心跳，
/// 若自动嗅探与手动嗅探同时进入，没有锁会叠加弹出两遍相同询问框。
fn review_pending(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    if state.borrow().reviewing {
        return;
    }
    state.borrow_mut().reviewing = true;
    struct ReviewGuard(Rc<RefCell<AppState>>);
    impl Drop for ReviewGuard {
        fn drop(&mut self) {
            self.0.borrow_mut().reviewing = false;
        }
    }
    let _guard = ReviewGuard(Rc::clone(state));
    review_pending_inner(ui, state);
}

fn review_pending_inner(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let pending = state.borrow().pending.clone();
    if pending.is_empty() {
        nwg::modal_info_message(&ui.window, "没有新插件", "当前没有待安装的插件。");
        return;
    }

    if !check_game(ui) {
        return;
    }

    let (root, delete_source) = {
        let st = state.borrow();
        (
            st.root.clone(),
            st.config.delete_source_after_install,
        )
    };
    let sniff_names = {
        let st = state.borrow();
        st.config.sniff_names.clone()
    };

    let mut installed = 0;
    let mut ignored = 0;
    let mut errors = Vec::new();
    let mut deferred: Vec<Candidate> = Vec::new();
    let mut any_cancelled = false;

    for c in &pending {
        let content = format!(
            "{}\n大小：{}\n来源：{}\n\n要安装到魔兽目录吗？\n是 = 安装；否 = 忽略此文件。",
            c.path.display(),
            human_size(c.size),
            c.source
        );
        // #19 使用带“以后不再提示”勾选框的任务对话框，并在创建时强制提到前台。
        let answer = dialogs::confirm_with_checkbox(
            hwnd_of(&ui.window),
            "发现新插件",
            "嗅探到新的插件文件",
            &content,
            "以后不再提示（可在「选项」中重新开启）",
            false,
        );

        let (confirmed, cancelled, dont_ask) = match answer {
            Some(r) => (r.confirmed, r.cancelled, r.dont_ask_again),
            // 对话框创建失败时按取消处理，本次不忽略文件，下次仍会提示。
            None => (false, true, false),
        };

        if dont_ask {
            let mut st = state.borrow_mut();
            st.config.ask_on_sniff = false;
            let _ = st.config.save();
            drop(st);
            ui.mi_ask_on_sniff.set_checked(false);
        }

        if cancelled {
            // 用户按 X / Esc：既不安装也不永久忽略，保留在待处理列表中，
            // 由底部按钮稍后再次查看；同时暂停自动打扰。
            deferred.push(c.clone());
            any_cancelled = true;
            continue;
        }

        if confirmed {
            let target = c
                .path
                .file_name()
                .map(|n| root.join(n))
                .unwrap_or_else(|| root.clone());
            let on_exists = choose_on_exists(ui, &target);
            if on_exists == OnExists::Skip {
                continue;
            }
            match installer::install_file(&c.path, &root, on_exists, &sniff_names) {
                Ok(dest) => {
                    installed += 1;
                    log::append(&format!("安装（嗅探）{} -> {}", c.path.display(), dest.display()));
                    if delete_source && c.path.parent() != Some(root.as_path()) {
                        if let Err(e) = installer::recycle(&c.path) {
                            errors.push(format!("源文件移入回收站失败：{}", e));
                        }
                    }
                }
                Err(e) => {
                    log::append(&format!("安装失败：{}", e));
                    errors.push(e)
                }
            }
        } else {
            ignored += 1;
            let text = c.path.to_string_lossy().to_string();
            let mut st = state.borrow_mut();
            if !st.config.ignored_sources.iter().any(|x| x.eq_ignore_ascii_case(&text)) {
                st.config.ignored_sources.push(text);
                let _ = st.config.save();
            }
        }
    }

    {
        let mut st = state.borrow_mut();
        st.pending = deferred;
        if any_cancelled {
            st.auto_review_paused = true;
        }
        st.reload();
        st.status = format!("嗅探：安装 {} 项，忽略 {} 项", installed, ignored);
    }
    refresh_ui(ui, &state.borrow());

    if !errors.is_empty() {
        nwg::modal_error_message(
            &ui.window,
            "部分安装失败",
            &errors.join("\n"),
        );
    }
}

fn open_selected_folder(ui: &Ui, plugins: &[Plugin], from_disabled_list: bool) {
    let list = if from_disabled_list {
        &ui.disabled_list
    } else {
        &ui.enabled_list
    };
    let selected = selected_plugins(list, plugins);
    if selected.is_empty() {
        return;
    }
    for p in selected {
        let path = if from_disabled_list {
            p.disabled_path.as_ref().or(p.enabled_path.as_ref())
        } else {
            p.active_path()
        };
        if let Some(path) = path {
            // 直接打开包含该文件的文件夹，并选中该文件。
            // 注意：explorer.exe 需要两个独立参数 "/select," 和路径，
            // 不能把引号手动拼进同一个参数字符串里。
            let _ = std::process::Command::new("explorer.exe")
                .args(["/select,", &path.to_string_lossy()])
                .spawn();
        }
    }
}

// ============================================================================
// #21 屏蔽规则管理窗口（参考 Windows「编辑环境变量」布局）
// ============================================================================

struct BlockedWindow {
    window: nwg::Window,
    list: nwg::ListView,
    /// 覆盖在列表条目上的原地编辑器；平时隐藏。
    editor: nwg::TextInput,
    new_btn: nwg::Button,
    edit_btn: nwg::Button,
    delete_btn: nwg::Button,
    up_btn: nwg::Button,
    down_btn: nwg::Button,
    ok_btn: nwg::Button,
    cancel_btn: nwg::Button,
    draft: RefCell<Vec<String>>,
    /// 当前正在原地编辑的行下标。
    editing: Cell<Option<usize>>,
    /// 该行是否由「新建」产生；取消编辑时删除。
    editing_new: Cell<bool>,
    handler: RefCell<Option<nwg::EventHandler>>,
}

impl BlockedWindow {
    fn build(parent: &nwg::Window, rules: &[String]) -> Self {
        let mut bw = BlockedWindow {
            window: nwg::Window::default(),
            list: nwg::ListView::default(),
            editor: nwg::TextInput::default(),
            new_btn: nwg::Button::default(),
            edit_btn: nwg::Button::default(),
            delete_btn: nwg::Button::default(),
            up_btn: nwg::Button::default(),
            down_btn: nwg::Button::default(),
            ok_btn: nwg::Button::default(),
            cancel_btn: nwg::Button::default(),
            draft: RefCell::new(rules.to_vec()),
            editing: Cell::new(None),
            editing_new: Cell::new(false),
            handler: RefCell::new(None),
        };

        nwg::Window::builder()
            .flags(
                nwg::WindowFlags::WINDOW
                    | nwg::WindowFlags::VISIBLE
                    | nwg::WindowFlags::RESIZABLE,
            )
            .size((620, 480))
            .center(true)
            .title("已屏蔽的插件")
            .parent(Some(parent))
            .build(&mut bw.window)
            .expect("创建屏蔽管理窗口失败");

        nwg::ListView::builder()
            .parent(&bw.window)
            .position((14, 38))
            .size((440, 360))
            .list_style(nwg::ListViewStyle::Detailed)
            .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT | nwg::ListViewExFlags::GRID)
            .focus(true)
            .build(&mut bw.list)
            .expect("创建规则列表失败");

        bw.list.insert_column(nwg::InsertListViewColumn {
            text: Some("已屏蔽的插件或目录规则（支持通配符）".to_string()),
            width: Some(420),
            ..Default::default()
        });

        for r in rules {
            bw.list.insert_item(nwg::InsertListViewItem {
                column_index: 0,
                text: Some(r.to_string()),
                ..Default::default()
            });
        }

        // 右侧按钮列：新建、编辑、删除、上移、下移。
        let bx = 470;
        let bw_btn = 126;
        nwg::Button::builder()
            .parent(&bw.window)
            .position((bx, 38))
            .size((bw_btn, 30))
            .text("新建(N)")
            .build(&mut bw.new_btn)
            .expect("创建新建按钮失败");
        nwg::Button::builder()
            .parent(&bw.window)
            .position((bx, 78))
            .size((bw_btn, 30))
            .text("编辑(E)")
            .build(&mut bw.edit_btn)
            .expect("创建编辑按钮失败");
        nwg::Button::builder()
            .parent(&bw.window)
            .position((bx, 118))
            .size((bw_btn, 30))
            .text("删除(D)")
            .build(&mut bw.delete_btn)
            .expect("创建删除按钮失败");
        nwg::Button::builder()
            .parent(&bw.window)
            .position((bx, 158))
            .size((bw_btn, 30))
            .text("上移(U)")
            .build(&mut bw.up_btn)
            .expect("创建上移按钮失败");
        nwg::Button::builder()
            .parent(&bw.window)
            .position((bx, 198))
            .size((bw_btn, 30))
            .text("下移(O)")
            .build(&mut bw.down_btn)
            .expect("创建下移按钮失败");

        nwg::Button::builder()
            .parent(&bw.window)
            .position((400, 424))
            .size((96, 30))
            .text("确定")
            .build(&mut bw.ok_btn)
            .expect("创建确定按钮失败");
        nwg::Button::builder()
            .parent(&bw.window)
            .position((504, 424))
            .size((96, 30))
            .text("取消")
            .build(&mut bw.cancel_btn)
            .expect("创建取消按钮失败");

        // 原地编辑器：覆盖在列表条目上，平时隐藏；双击或「编辑」时显示。
        nwg::TextInput::builder()
            .parent(&bw.window)
            .position((14, 38))
            .size((200, 22))
            .text("")
            .build(&mut bw.editor)
            .expect("创建原地编辑框失败");
        bw.editor.set_visible(false);

        bw
    }

    fn layout(&self) {
        let (cw, ch) = self.window.size();
        let w = cw as i32;
        let h = ch as i32;
        let margin = 14;
        let side_w = 126;
        let gap = 10;
        let list_w = (w - margin * 2 - side_w - gap).max(200);
        let list_h = (h - 96).max(120);

        self.list.set_position(margin, 38);
        self.list.set_size(list_w as u32, list_h as u32);
        self.list.set_column_width(0, (list_w - 6).max(50) as isize);

        let bx = w - margin - side_w;
        self.new_btn.set_position(bx, 38);
        self.new_btn.set_size(side_w as u32, 30);
        self.edit_btn.set_position(bx, 78);
        self.edit_btn.set_size(side_w as u32, 30);
        self.delete_btn.set_position(bx, 118);
        self.delete_btn.set_size(side_w as u32, 30);
        self.up_btn.set_position(bx, 158);
        self.up_btn.set_size(side_w as u32, 30);
        self.down_btn.set_position(bx, 198);
        self.down_btn.set_size(side_w as u32, 30);

        let ok_w = 96;
        let ok_x = w - margin - ok_w * 2 - gap;
        let btn_y = h - 44;
        self.ok_btn.set_position(ok_x, btn_y);
        self.ok_btn.set_size(ok_w as u32, 30);
        self.cancel_btn.set_position(ok_x + ok_w + gap, btn_y);
        self.cancel_btn.set_size(ok_w as u32, 30);

        // 窗口缩放时，原地编辑器跟随正在编辑的行。
        if let Some(index) = self.editing.get() {
            self.position_editor(index);
        }
    }

    fn refresh_list(&self) {
        let rules = self.draft.borrow().clone();
        self.list.clear();
        for r in rules {
            self.list.insert_item(nwg::InsertListViewItem {
                column_index: 0,
                text: Some(r),
                ..Default::default()
            });
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let sel = self.list.selected_items();
        sel.first().copied()
    }

    /// 取某一行的屏幕矩形（相对列表客户区）。
    fn item_rect(&self, index: usize) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.list.handle.hwnd()?;
        unsafe {
            SendMessageW(hwnd, LVM_ENSUREVISIBLE, index, 0);
        }
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        rect.left = LVIR_LABEL;
        let ok = unsafe {
            SendMessageW(
                hwnd,
                LVM_GETITEMRECT,
                index,
                &mut rect as *mut RECT as LPARAM,
            )
        };
        if ok == 0 {
            None
        } else {
            Some((
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ))
        }
    }

    /// 把编辑器覆盖到指定行上；返回是否成功。
    fn position_editor(&self, index: usize) -> bool {
        let Some((x, y, w, h)) = self.item_rect(index) else {
            return false;
        };
        let (lx, ly) = self.list.position();
        self.editor.set_position(lx + x, ly + y);
        self.editor.set_size(w.max(60) as u32, h.max(20) as u32);
        true
    }

    /// 在指定行上开始原地编辑。
    fn begin_edit(&self, index: usize, is_new: bool) {
        if index >= self.draft.borrow().len() {
            return;
        }
        if !self.position_editor(index) {
            return;
        }
        let text = self.draft.borrow().get(index).cloned().unwrap_or_default();
        self.editor.set_text(&text);
        self.editor.set_visible(true);
        self.editor.set_focus();
        let len = self.editor.len();
        self.editor.set_selection(0..len);
        self.editing.set(Some(index));
        self.editing_new.set(is_new);
    }

    /// 结束原地编辑；cancel=true 时丢弃改动（新建行直接删除）。
    fn commit_edit(&self, cancel: bool) {
        let Some(index) = self.editing.get() else {
            return;
        };
        self.editing.set(None);
        self.editor.set_visible(false);
        let was_new = self.editing_new.replace(false);
        let text = self.editor.text().trim().to_string();
        let mut draft = self.draft.borrow_mut();
        if cancel || text.is_empty() {
            if was_new && index < draft.len() {
                draft.remove(index);
            }
        } else if index < draft.len() {
            draft[index] = text;
        }
        drop(draft);
        self.refresh_list();
        let len = self.draft.borrow().len();
        if len > 0 {
            self.list.select_item(index.min(len - 1), true);
            self.list.set_focus();
        }
    }
}

/// #29 将已启用列表中选中的插件加入屏蔽名单（glob 规则），随后刷新列表。
fn block_selected(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let plugins = selected_plugins(&ui.enabled_list, &state.borrow().enabled);
    if plugins.is_empty() {
        set_status(state, "请先在「已启用」列表里选择要屏蔽的插件（可按住 Ctrl 多选）");
        refresh_ui(ui, &state.borrow());
        return;
    }
    let mut added = 0usize;
    {
        let mut st = state.borrow_mut();
        for p in &plugins {
            let rel = p.rel_path.clone();
            if !st.config.blocked.iter().any(|r| r.eq_ignore_ascii_case(&rel)) {
                st.config.blocked.push(rel);
                added += 1;
            }
        }
        let _ = st.config.save();
        st.reload();
    }
    refresh_ui(ui, &state.borrow());
    set_status(state, &format!("已屏蔽 {} 个插件规则", added));
}

fn open_blocked_manager(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    cleanup_blocked_window(ui, state);
    // 已存在则前置并聚焦。
    if let Some(bw) = ui.blocked_win.borrow().as_ref() {
        bw.window.set_visible(true);
        bw.window.set_focus();
        return;
    }

    let rules = state.borrow().config.blocked.clone();
    let bw_rc = Rc::new(BlockedWindow::build(&ui.window, &rules));
    bw_rc.layout();

    // 二级窗口事件只依赖 bw 自身与共享 state；保存/刷新请求通过 state 通知主窗口，
    // 避免在回调中访问主 Ui（也就不需要 unsafe 生命周期技巧）。
    let bw_for_events = bw_rc.clone();
    let state_rc = state.clone();
    let handler = nwg::full_bind_event_handler(&bw_rc.window.handle, move |evt, data, handle| {
        on_blocked_event(&bw_for_events, &state_rc, evt, &data, handle);
    });
    *bw_rc.handler.borrow_mut() = Some(handler);
    *ui.blocked_win.borrow_mut() = Some(bw_rc);
    state.borrow_mut().blocked_open = true;
}

/// 二级窗口关闭后，在事件回调之外解绑并释放（不能在它自己的回调里 unbind）。
fn cleanup_blocked_window(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    if state.borrow().blocked_open {
        return;
    }
    let mut slot = ui.blocked_win.borrow_mut();
    if let Some(bw) = slot.take() {
        if let Some(h) = bw.handler.borrow_mut().take() {
            nwg::unbind_event_handler(&h);
        }
    }
}

fn on_blocked_event(
    bw: &Rc<BlockedWindow>,
    state: &Rc<RefCell<AppState>>,
    evt: nwg::Event,
    data: &nwg::EventData,
    handle: nwg::ControlHandle,
) {
    match evt {
        nwg::Event::OnWindowClose if handle == bw.window.handle => {
            bw.commit_edit(true);
            state.borrow_mut().blocked_open = false;
            state.borrow_mut().refresh_requested = true;
        }
        nwg::Event::OnResize if handle == bw.window.handle => {
            bw.layout();
        }
        // 点击列表别处时，先把正在编辑的内容落回条目。
        nwg::Event::OnListViewClick if handle == bw.list.handle => {
            bw.commit_edit(false);
        }
        nwg::Event::OnButtonClick if handle == bw.new_btn.handle => {
            bw.commit_edit(false);
            let mut draft = bw.draft.borrow_mut();
            draft.push(String::new());
            let idx = draft.len() - 1;
            drop(draft);
            bw.refresh_list();
            bw.list.select_item(idx, true);
            bw.begin_edit(idx, true);
        }
        nwg::Event::OnButtonClick if handle == bw.edit_btn.handle => {
            bw.commit_edit(false);
            if let Some(i) = bw.selected_index() {
                bw.begin_edit(i, false);
            }
        }
        nwg::Event::OnListViewDoubleClick if handle == bw.list.handle => {
            if let nwg::EventData::OnListViewItemIndex { row_index, .. } = data {
                if *row_index != usize::MAX {
                    bw.list.select_item(*row_index, true);
                    bw.begin_edit(*row_index, false);
                }
            }
        }
        // 原地编辑框：回车提交，Esc 取消。
        nwg::Event::OnKeyPress if handle == bw.editor.handle => {
            if let nwg::EventData::OnKey(vk) = data {
                if *vk == VK_RETURN as u32 {
                    bw.commit_edit(false);
                } else if *vk == VK_ESCAPE as u32 {
                    bw.commit_edit(true);
                }
            }
        }
        nwg::Event::OnButtonClick if handle == bw.delete_btn.handle => {
            bw.commit_edit(false);
            if let Some(i) = bw.selected_index() {
                let mut draft = bw.draft.borrow_mut();
                if i < draft.len() {
                    draft.remove(i);
                }
                let new_len = draft.len();
                drop(draft);
                bw.refresh_list();
                if new_len > 0 {
                    bw.list.select_item(i.min(new_len - 1), true);
                }
            }
        }
        nwg::Event::OnButtonClick if handle == bw.up_btn.handle => {
            bw.commit_edit(false);
            if let Some(i) = bw.selected_index() {
                if i > 0 {
                    let mut draft = bw.draft.borrow_mut();
                    draft.swap(i, i - 1);
                    drop(draft);
                    bw.refresh_list();
                    bw.list.select_item(i - 1, true);
                }
            }
        }
        nwg::Event::OnButtonClick if handle == bw.down_btn.handle => {
            bw.commit_edit(false);
            if let Some(i) = bw.selected_index() {
                let mut draft = bw.draft.borrow_mut();
                if i + 1 < draft.len() {
                    draft.swap(i, i + 1);
                    drop(draft);
                    bw.refresh_list();
                    bw.list.select_item(i + 1, true);
                }
            }
        }
        nwg::Event::OnButtonClick if handle == bw.ok_btn.handle => {
            bw.commit_edit(false);
            commit_blocked_rules(bw, state);
            bw.window.close();
        }
        nwg::Event::OnButtonClick if handle == bw.cancel_btn.handle => {
            bw.commit_edit(true);
            bw.window.close();
        }
        _ => {}
    }
}

fn commit_blocked_rules(bw: &Rc<BlockedWindow>, state: &Rc<RefCell<AppState>>) {
    let rules: Vec<String> = bw
        .draft
        .borrow()
        .iter()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    log::append(&format!("更新屏蔽规则：{} 条", rules.len()));
    let mut st = state.borrow_mut();
    st.config.blocked = rules;
    let _ = st.config.save();
    st.reload();
    st.status = "已更新屏蔽规则".to_string();
    st.refresh_requested = true;
}

// ============================================================================
// #11 #14 嗅探文件类型 / 嗅探文件夹设置窗口
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum SniffEditKind {
    /// 需要嗅探的插件文件类型（后缀名）。
    Types,
    /// 需要监视的下载文件夹。
    Folders,
}

impl SniffEditKind {
    fn title(self) -> &'static str {
        match self {
            SniffEditKind::Types => "嗅探文件类型",
            SniffEditKind::Folders => "嗅探文件夹",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            SniffEditKind::Types => {
                "自动嗅探以下文件类型（用逗号或空格分隔；留空表示所有插件类型）："
            }
            SniffEditKind::Folders => {
                "自动扫描以下文件夹中的新插件（每行一个，支持 %USERPROFILE% 和 * 通配）："
            }
        }
    }
}

/// 嗅探设置窗口：
/// - Types：保持原来的多行文本框设计（支持逗号/空格分隔）
/// - Folders：与屏蔽管理窗口相同的界面设计（左侧列表 + 右侧按钮列）
struct SniffWindow {
    window: nwg::Window,
    hint: nwg::Label,
    /// Types 模式：多行文本编辑框
    editor: nwg::TextBox,
    /// Folders 模式：左侧列表
    list: nwg::ListView,
    /// Folders 模式：覆盖在列表条目上的原地编辑器；平时隐藏。
    list_editor: nwg::TextInput,
    new_btn: nwg::Button,
    edit_btn: nwg::Button,
    delete_btn: nwg::Button,
    up_btn: nwg::Button,
    down_btn: nwg::Button,
    ok_btn: nwg::Button,
    cancel_btn: nwg::Button,
    kind: SniffEditKind,
    /// Folders 模式：待保存的规则列表
    draft: RefCell<Vec<String>>,
    /// Folders 模式：当前正在原地编辑的行下标。
    editing: Cell<Option<usize>>,
    /// Folders 模式：该行是否由「新建」产生；取消编辑时删除。
    editing_new: Cell<bool>,
    handler: RefCell<Option<nwg::EventHandler>>,
}

impl SniffWindow {
    fn build(parent: &nwg::Window, kind: SniffEditKind, lines: &[String]) -> Self {
        let mut sw = SniffWindow {
            window: nwg::Window::default(),
            hint: nwg::Label::default(),
            editor: nwg::TextBox::default(),
            list: nwg::ListView::default(),
            list_editor: nwg::TextInput::default(),
            new_btn: nwg::Button::default(),
            edit_btn: nwg::Button::default(),
            delete_btn: nwg::Button::default(),
            up_btn: nwg::Button::default(),
            down_btn: nwg::Button::default(),
            ok_btn: nwg::Button::default(),
            cancel_btn: nwg::Button::default(),
            kind,
            draft: RefCell::new(lines.to_vec()),
            editing: Cell::new(None),
            editing_new: Cell::new(false),
            handler: RefCell::new(None),
        };

        nwg::Window::builder()
            .flags(
                nwg::WindowFlags::WINDOW
                    | nwg::WindowFlags::VISIBLE
                    | nwg::WindowFlags::RESIZABLE,
            )
            .size((620, 480))
            .center(true)
            .title(kind.title())
            .parent(Some(parent))
            .build(&mut sw.window)
            .expect("创建嗅探设置窗口失败");

        nwg::Label::builder()
            .parent(&sw.window)
            .position((14, 12))
            .size((560, 20))
            .flags(nwg::LabelFlags::VISIBLE | nwg::LabelFlags::ELIPSIS)
            .text(kind.hint())
            .build(&mut sw.hint)
            .expect("创建嗅探设置提示失败");

        match kind {
            SniffEditKind::Types => {
                // Types：保持原来的多行文本框设计（支持逗号/空格分隔）
                nwg::TextBox::builder()
                    .parent(&sw.window)
                    .position((14, 38))
                    .size((560, 330))
                    .flags(
                        nwg::TextBoxFlags::VISIBLE
                            | nwg::TextBoxFlags::VSCROLL
                            | nwg::TextBoxFlags::AUTOVSCROLL
                            | nwg::TextBoxFlags::TAB_STOP,
                    )
                    .text(&lines.join(" "))
                    .build(&mut sw.editor)
                    .expect("创建嗅探设置编辑框失败");

                let ok_w = 96;
                let gap = 10;
                let ok_x = (620 - 14 - ok_w * 2 - gap).max(14);
                let btn_y = 424;
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((ok_x, btn_y))
                    .size((ok_w, 30))
                    .text("确定")
                    .build(&mut sw.ok_btn)
                    .expect("创建确定按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((ok_x + ok_w + gap, btn_y))
                    .size((ok_w, 30))
                    .text("取消")
                    .build(&mut sw.cancel_btn)
                    .expect("创建取消按钮失败");
            }
            SniffEditKind::Folders => {
                // Folders：与屏蔽管理相同的界面设计（左侧列表 + 右侧按钮列）
                nwg::ListView::builder()
                    .parent(&sw.window)
                    .position((14, 38))
                    .size((440, 360))
                    .list_style(nwg::ListViewStyle::Detailed)
                    .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT | nwg::ListViewExFlags::GRID)
                    .focus(true)
                    .build(&mut sw.list)
                    .expect("创建规则列表失败");

                sw.list.insert_column(nwg::InsertListViewColumn {
                    text: Some("嗅探文件夹".to_string()),
                    width: Some(420),
                    ..Default::default()
                });

                for r in lines {
                    sw.list.insert_item(nwg::InsertListViewItem {
                        column_index: 0,
                        text: Some(r.to_string()),
                        ..Default::default()
                    });
                }

                // 右侧按钮列：新建、编辑、删除、上移、下移（与屏蔽管理完全一致）
                let bx = 470;
                let bw_btn = 126;
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((bx, 38))
                    .size((bw_btn, 30))
                    .text("新建(N)")
                    .build(&mut sw.new_btn)
                    .expect("创建新建按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((bx, 78))
                    .size((bw_btn, 30))
                    .text("编辑(E)")
                    .build(&mut sw.edit_btn)
                    .expect("创建编辑按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((bx, 118))
                    .size((bw_btn, 30))
                    .text("删除(D)")
                    .build(&mut sw.delete_btn)
                    .expect("创建删除按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((bx, 158))
                    .size((bw_btn, 30))
                    .text("上移(U)")
                    .build(&mut sw.up_btn)
                    .expect("创建上移按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((bx, 198))
                    .size((bw_btn, 30))
                    .text("下移(O)")
                    .build(&mut sw.down_btn)
                    .expect("创建下移按钮失败");

                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((400, 424))
                    .size((96, 30))
                    .text("确定")
                    .build(&mut sw.ok_btn)
                    .expect("创建确定按钮失败");
                nwg::Button::builder()
                    .parent(&sw.window)
                    .position((504, 424))
                    .size((96, 30))
                    .text("取消")
                    .build(&mut sw.cancel_btn)
                    .expect("创建取消按钮失败");

                // 原地编辑器：覆盖在列表条目上，平时隐藏；双击或「编辑」时显示。
                nwg::TextInput::builder()
                    .parent(&sw.window)
                    .position((14, 38))
                    .size((200, 22))
                    .text("")
                    .build(&mut sw.list_editor)
                    .expect("创建原地编辑框失败");
                sw.list_editor.set_visible(false);
            }
        }

        sw
    }

    fn layout(&self) {
        let (cw, ch) = self.window.size();
        let w = cw as i32;
        let h = ch as i32;
        let margin = 14;

        self.hint.set_position(margin, 12);
        self.hint.set_size((w - margin * 2).max(100) as u32, 20);

        match self.kind {
            SniffEditKind::Types => {
                self.editor.set_position(margin, 38);
                self.editor
                    .set_size((w - margin * 2).max(200) as u32, (h - 96).max(120) as u32);

                let ok_w = 96;
                let gap = 10;
                let ok_x = (w - margin - ok_w * 2 - gap).max(margin);
                let btn_y = h - 44;
                self.ok_btn.set_position(ok_x, btn_y);
                self.ok_btn.set_size(ok_w as u32, 30);
                self.cancel_btn.set_position(ok_x + ok_w + gap, btn_y);
                self.cancel_btn.set_size(ok_w as u32, 30);
            }
            SniffEditKind::Folders => {
                let side_w = 126;
                let gap = 10;
                let list_w = (w - margin * 2 - side_w - gap).max(200);
                let list_h = (h - 96).max(120);

                self.list.set_position(margin, 38);
                self.list.set_size(list_w as u32, list_h as u32);
                self.list
                    .set_column_width(0, (list_w - 6).max(50) as isize);

                let bx = w - margin - side_w;
                self.new_btn.set_position(bx, 38);
                self.new_btn.set_size(side_w as u32, 30);
                self.edit_btn.set_position(bx, 78);
                self.edit_btn.set_size(side_w as u32, 30);
                self.delete_btn.set_position(bx, 118);
                self.delete_btn.set_size(side_w as u32, 30);
                self.up_btn.set_position(bx, 158);
                self.up_btn.set_size(side_w as u32, 30);
                self.down_btn.set_position(bx, 198);
                self.down_btn.set_size(side_w as u32, 30);

                let ok_w = 96;
                let ok_x = w - margin - ok_w * 2 - gap;
                let btn_y = h - 44;
                self.ok_btn.set_position(ok_x, btn_y);
                self.ok_btn.set_size(ok_w as u32, 30);
                self.cancel_btn.set_position(ok_x + ok_w + gap, btn_y);
                self.cancel_btn.set_size(ok_w as u32, 30);

                // 窗口缩放时，原地编辑器跟随正在编辑的行。
                if let Some(index) = self.editing.get() {
                    self.position_editor(index);
                }
            }
        }
    }

    fn refresh_list(&self) {
        let rules = self.draft.borrow().clone();
        self.list.clear();
        for r in rules {
            self.list.insert_item(nwg::InsertListViewItem {
                column_index: 0,
                text: Some(r),
                ..Default::default()
            });
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let sel = self.list.selected_items();
        sel.first().copied()
    }

    /// 取某一行的屏幕矩形（相对列表客户区）。
    fn item_rect(&self, index: usize) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.list.handle.hwnd()?;
        unsafe {
            SendMessageW(hwnd, LVM_ENSUREVISIBLE, index, 0);
        }
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        rect.left = LVIR_LABEL;
        let ok = unsafe {
            SendMessageW(
                hwnd,
                LVM_GETITEMRECT,
                index,
                &mut rect as *mut RECT as LPARAM,
            )
        };
        if ok == 0 {
            None
        } else {
            Some((
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ))
        }
    }

    /// 把编辑器覆盖到指定行上；返回是否成功。
    fn position_editor(&self, index: usize) -> bool {
        let Some((x, y, w, h)) = self.item_rect(index) else {
            return false;
        };
        let (lx, ly) = self.list.position();
        self.list_editor.set_position(lx + x, ly + y);
        self.list_editor.set_size(w.max(60) as u32, h.max(20) as u32);
        true
    }

    /// 在指定行上开始原地编辑。
    fn begin_edit(&self, index: usize, is_new: bool) {
        if index >= self.draft.borrow().len() {
            return;
        }
        if !self.position_editor(index) {
            return;
        }
        let text = self.draft.borrow().get(index).cloned().unwrap_or_default();
        self.list_editor.set_text(&text);
        self.list_editor.set_visible(true);
        self.list_editor.set_focus();
        let len = self.list_editor.len();
        self.list_editor.set_selection(0..len);
        self.editing.set(Some(index));
        self.editing_new.set(is_new);
    }

    /// 结束原地编辑；cancel=true 时丢弃改动（新建行直接删除）。
    fn commit_edit(&self, cancel: bool) {
        let Some(index) = self.editing.get() else {
            return;
        };
        self.editing.set(None);
        self.list_editor.set_visible(false);
        let was_new = self.editing_new.replace(false);
        let text = self.list_editor.text().trim().to_string();
        let mut draft = self.draft.borrow_mut();
        if cancel || text.is_empty() {
            if was_new && index < draft.len() {
                draft.remove(index);
            }
        } else if index < draft.len() {
            draft[index] = text;
        }
        drop(draft);
        self.refresh_list();
        let len = self.draft.borrow().len();
        if len > 0 {
            self.list.select_item(index.min(len - 1), true);
            self.list.set_focus();
        }
    }
}

/// 打开嗅探设置窗口。先复制配置再创建窗口，避免在菜单/模态回调中持有 state 借用。
fn open_sniff_editor(ui: &Ui, state: &Rc<RefCell<AppState>>, kind: SniffEditKind) {
    let lines = {
        let st = state.borrow();
        match kind {
            SniffEditKind::Types => {
                let names = st.config.sniff_names.clone();
                if names.is_empty() {
                    config::default_sniff_names()
                } else {
                    names
                }
            }
            SniffEditKind::Folders => st.config.watch_roots.clone(),
        }
    };

    // 同一时刻只保留一个嗅探设置窗口；切换类型时重建。
    close_sniff_window(ui, state);

    let sw_rc = Rc::new(SniffWindow::build(&ui.window, kind, &lines));
    sw_rc.layout();

    let sw_for_events = sw_rc.clone();
    let state_rc = state.clone();
    let handler = nwg::full_bind_event_handler(&sw_rc.window.handle, move |evt, data, handle| {
        on_sniff_event(&sw_for_events, &state_rc, evt, &data, handle);
    });
    *sw_rc.handler.borrow_mut() = Some(handler);
    *ui.sniff_win.borrow_mut() = Some(sw_rc);
    state.borrow_mut().sniff_open = true;
}

/// 立即关闭并释放嗅探设置窗口（在事件回调之外调用）。
fn close_sniff_window(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    let mut slot = ui.sniff_win.borrow_mut();
    if let Some(sw) = slot.take() {
        if let Some(h) = sw.handler.borrow_mut().take() {
            nwg::unbind_event_handler(&h);
        }
    }
    drop(slot);
    state.borrow_mut().sniff_open = false;
}

/// 窗口自行关闭后，在主窗口心跳里清理事件绑定与 Rc。
fn cleanup_sniff_window(ui: &Ui, state: &Rc<RefCell<AppState>>) {
    if state.borrow().sniff_open {
        return;
    }
    let mut slot = ui.sniff_win.borrow_mut();
    if let Some(sw) = slot.take() {
        if let Some(h) = sw.handler.borrow_mut().take() {
            nwg::unbind_event_handler(&h);
        }
    }
}

fn on_sniff_event(
    sw: &Rc<SniffWindow>,
    state: &Rc<RefCell<AppState>>,
    evt: nwg::Event,
    data: &nwg::EventData,
    handle: nwg::ControlHandle,
) {
    match evt {
        nwg::Event::OnWindowClose if handle == sw.window.handle => {
            sw.commit_edit(true);
            state.borrow_mut().sniff_open = false;
        }
        nwg::Event::OnResize if handle == sw.window.handle => {
            sw.layout();
        }
        // 点击列表别处时，先把正在编辑的内容落回条目。
        nwg::Event::OnListViewClick if handle == sw.list.handle => {
            sw.commit_edit(false);
        }
        nwg::Event::OnButtonClick if handle == sw.new_btn.handle => {
            sw.commit_edit(false);
            let mut draft = sw.draft.borrow_mut();
            draft.push(String::new());
            let idx = draft.len() - 1;
            drop(draft);
            sw.refresh_list();
            sw.list.select_item(idx, true);
            sw.list.set_focus();
            sw.begin_edit(idx, true);
        }
        nwg::Event::OnButtonClick if handle == sw.edit_btn.handle => {
            sw.commit_edit(false);
            if let Some(i) = sw.selected_index() {
                sw.begin_edit(i, false);
            }
        }
        nwg::Event::OnListViewDoubleClick if handle == sw.list.handle => {
            if let nwg::EventData::OnListViewItemIndex { row_index, .. } = data {
                if *row_index != usize::MAX {
                    sw.list.select_item(*row_index, true);
                    sw.begin_edit(*row_index, false);
                }
            }
        }
        nwg::Event::OnButtonClick if handle == sw.delete_btn.handle => {
            sw.commit_edit(false);
            if let Some(i) = sw.selected_index() {
                let mut draft = sw.draft.borrow_mut();
                draft.remove(i);
                drop(draft);
                sw.refresh_list();
                let len = sw.draft.borrow().len();
                if len > 0 {
                    let next = i.min(len - 1);
                    sw.list.select_item(next, true);
                    sw.list.set_focus();
                }
            }
        }
        nwg::Event::OnButtonClick if handle == sw.up_btn.handle => {
            sw.commit_edit(false);
            if let Some(i) = sw.selected_index() {
                if i > 0 {
                    let mut draft = sw.draft.borrow_mut();
                    draft.swap(i, i - 1);
                    drop(draft);
                    sw.refresh_list();
                    sw.list.select_item(i - 1, true);
                    sw.list.set_focus();
                }
            }
        }
        nwg::Event::OnButtonClick if handle == sw.down_btn.handle => {
            sw.commit_edit(false);
            if let Some(i) = sw.selected_index() {
                let len = sw.draft.borrow().len();
                if i < len - 1 {
                    let mut draft = sw.draft.borrow_mut();
                    draft.swap(i, i + 1);
                    drop(draft);
                    sw.refresh_list();
                    sw.list.select_item(i + 1, true);
                    sw.list.set_focus();
                }
            }
        }
        nwg::Event::OnButtonClick if handle == sw.ok_btn.handle => {
            commit_sniff(sw, state);
            sw.window.close();
        }
        nwg::Event::OnButtonClick if handle == sw.cancel_btn.handle => {
            sw.window.close();
        }
        _ => {}
    }
}

fn commit_sniff(sw: &Rc<SniffWindow>, state: &Rc<RefCell<AppState>>) {
    match sw.kind {
        SniffEditKind::Types => {
            let raw = sw.editor.text();
            let mut types: Vec<String> = Vec::new();
            for token in raw.split(|c: char| {
                c.is_whitespace() || c == ',' || c == ';' || c == '，' || c == '；'
            }) {
                let name = token
                    .trim()
                    .strip_prefix("*.")
                    .or_else(|| token.trim().strip_prefix('.'))
                    .unwrap_or_else(|| token.trim());
                if name.is_empty()
                    || types.iter().any(|t| t.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                // 按原文保留大小写（用户输入 ASI 就保存 ASI）；
                // 嗅探匹配时在 scanner.rs / watcher.rs 里转小写比较，不区分大小写。
                types.push(name.to_string());
            }
            log::append(&format!("更新嗅探文件类型：{} 项", types.len()));
            let mut st = state.borrow_mut();
            st.config.sniff_names = types;
            let _ = st.config.save();
            st.status = "已更新嗅探文件类型".to_string();
        }
        SniffEditKind::Folders => {
            let rules: Vec<String> = sw
                .draft
                .borrow()
                .iter()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .collect();
            let mut roots: Vec<String> = Vec::new();
            for line in rules {
                let line = line.trim();
                if line.is_empty() || roots.iter().any(|r| r.eq_ignore_ascii_case(&line)) {
                    continue;
                }
                roots.push(line.to_string());
            }
            log::append(&format!("更新嗅探文件夹：{} 个", roots.len()));
            let mut st = state.borrow_mut();
            st.config.watch_roots = roots;
            let _ = st.config.save();
            st.restart_watch();
            st.status = "已更新嗅探文件夹".to_string();
        }
    }
    state.borrow_mut().refresh_requested = true;
}

impl Ui {
    fn window_handle(&self) -> &nwg::Window {
        &self.window
    }
}

// ============================================================================
// 拖拽出列表到文件资源管理器（DoDragDrop，CF_HDROP）
// ============================================================================

use std::os::windows::ffi::OsStrExt;
use std::ptr;

use winapi::shared::guiddef::{GUID, IsEqualGUID};
use winapi::shared::minwindef::{DWORD, HGLOBAL, ULONG, BOOL, LPVOID};
use winapi::shared::ntdef::HRESULT;
use winapi::um::objidl::{FORMATETC, STGMEDIUM, STGMEDIUM_u};
use winapi::um::winbase::{GlobalAlloc, GlobalFree, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use winapi::um::winuser::{CF_HDROP, SystemParametersInfoW};

thread_local! {
    static DRAG_STATE: std::cell::RefCell<DragState> = std::cell::RefCell::new(DragState::new());
}

struct DragState {
    dragging: bool,
    start_pt: POINT,
    list_hwnd: isize,
}

impl DragState {
    fn new() -> Self {
        DragState {
            dragging: false,
            start_pt: POINT { x: 0, y: 0 },
            list_hwnd: 0,
        }
    }
}

extern "system" {
    fn DoDragDrop(
        pDataObj: *mut std::ffi::c_void,
        pDropSource: *mut std::ffi::c_void,
        dwOLEEffects: DWORD,
        pdwEffect: *mut DWORD,
    ) -> HRESULT;
    fn OleInitialize(pvReserved: LPVOID) -> HRESULT;
    fn OleUninitialize();
}

// COM GUID 常量
const IID_IUNKNOWN_VAL: GUID = GUID {
    Data1: 0x00000000,
    Data2: 0,
    Data3: 0,
    Data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDATAOBJECT_VAL: GUID = GUID {
    Data1: 0x0000010E,
    Data2: 0,
    Data3: 0,
    Data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDROPSOURCE_VAL: GUID = GUID {
    Data1: 0x00000121,
    Data2: 0,
    Data3: 0,
    Data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const S_OK: HRESULT = 0;
const E_NOTIMPL: HRESULT = 0x80004001u32 as i32;
const E_NOINTERFACE: HRESULT = 0x80004002u32 as i32;
const DRAGDROP_S_DROP: HRESULT = 0x00040100;
const DRAGDROP_S_CANCEL: HRESULT = 0x00040101;
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = 0x00040102;
const DROPEFFECT_COPY: DWORD = 1;
const TYMED_HGLOBAL: DWORD = 1;
const DVASPECT_CONTENT: DWORD = 1;
const CF_HDROP_VALUE: u16 = CF_HDROP as u16;

#[repr(C)]
struct DROPFILES {
    pFiles: DWORD,
    pt: POINT,
    fNC: BOOL,
    fWide: BOOL,
}

// COM Vtbl
#[repr(C)]
struct IUnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut std::ffi::c_void, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> ULONG,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> ULONG,
}

#[repr(C)]
struct IDataObjectVtbl {
    parent: IUnknownVtbl,
    get_data: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut FORMATETC,
        *mut STGMEDIUM,
    ) -> HRESULT,
    get_data_here: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut FORMATETC,
        *mut STGMEDIUM,
    ) -> HRESULT,
    query_get_data: unsafe extern "system" fn(*mut std::ffi::c_void, *mut FORMATETC) -> HRESULT,
    get_canonical_format_etc: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut FORMATETC,
        *mut FORMATETC,
    ) -> HRESULT,
    set_data: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut FORMATETC,
        *mut STGMEDIUM,
        BOOL,
    ) -> HRESULT,
    enum_format_etc: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        DWORD,
        *mut *mut std::ffi::c_void,
    ) -> HRESULT,
    d_advise: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut FORMATETC,
        DWORD,
        *mut std::ffi::c_void,
        *mut DWORD,
    ) -> HRESULT,
    d_unadvise: unsafe extern "system" fn(*mut std::ffi::c_void, DWORD) -> HRESULT,
    enum_d_advise: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *mut *mut std::ffi::c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct IDropSourceVtbl {
    parent: IUnknownVtbl,
    query_continue_drag: unsafe extern "system" fn(*mut std::ffi::c_void, BOOL, DWORD) -> HRESULT,
    give_feedback: unsafe extern "system" fn(*mut std::ffi::c_void, DWORD) -> HRESULT,
}

// ---------- DropSource (IDropSource) ----------

struct DropSource {
    vtbl: *const IDropSourceVtbl,  // 指向静态 vtbl
    ref_count: Cell<ULONG>,
}

static IDROP_SOURCE_VTBL: IDropSourceVtbl = IDropSourceVtbl {
    parent: IUnknownVtbl {
        query_interface: ds_query_interface,
        add_ref: ds_add_ref,
        release: ds_release,
    },
    query_continue_drag: ds_query_continue_drag,
    give_feedback: ds_give_feedback,
};

impl DropSource {
    fn new() -> *mut std::ffi::c_void {
        let src = Box::new(DropSource {
            vtbl: &IDROP_SOURCE_VTBL,
            ref_count: Cell::new(1),
        });
        Box::into_raw(src) as *mut std::ffi::c_void
    }
}

unsafe extern "system" fn ds_query_interface(
    _this: *mut std::ffi::c_void,
    iid: *const GUID,
    ppv: *mut *mut std::ffi::c_void,
) -> HRESULT {
    if iid.is_null() || ppv.is_null() {
        return E_NOINTERFACE;
    }
    let iid = &*iid;
    if IsEqualGUID(iid, &IID_IUNKNOWN_VAL) || IsEqualGUID(iid, &IID_IDROPSOURCE_VAL) {
        *ppv = _this;
        let src = unsafe { &mut *(_this as *mut DropSource) };
        src.ref_count.set(1);
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn ds_add_ref(_this: *mut std::ffi::c_void) -> ULONG {
    let src = unsafe { &mut *(_this as *mut DropSource) };
    let count = src.ref_count.get() + 1;
    src.ref_count.set(count);
    count
}

unsafe extern "system" fn ds_release(_this: *mut std::ffi::c_void) -> ULONG {
    let src = unsafe { &mut *(_this as *mut DropSource) };
    let count = src.ref_count.get() - 1;
    src.ref_count.set(count);
    if count == 0 {
        unsafe { drop(Box::from_raw(_this as *mut DropSource)) };
    }
    count
}

unsafe extern "system" fn ds_query_continue_drag(
    _this: *mut std::ffi::c_void,
    f_escape_pressed: BOOL,
    grf_key_state: DWORD,
) -> HRESULT {
    if f_escape_pressed != 0 {
        return DRAGDROP_S_CANCEL;
    }
    // 松开左键表示放下
    if grf_key_state & 0x0001 == 0 {
        // MK_LBUTTON 未按下
        return DRAGDROP_S_DROP;
    }
    S_OK
}

unsafe extern "system" fn ds_give_feedback(
    _this: *mut std::ffi::c_void,
    _dw_effect: DWORD,
) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
}

// ---------- DataObject (IDataObject) for CF_HDROP ----------

struct DataObject {
    vtbl: *const IDataObjectVtbl,  // 指向静态 vtbl
    ref_count: Cell<ULONG>,
    hglobal: Cell<Option<HGLOBAL>>, // 拖放期间的内存句柄
}

static IDATA_OBJECT_VTBL: IDataObjectVtbl = IDataObjectVtbl {
    parent: IUnknownVtbl {
        query_interface: do_query_interface,
        add_ref: do_add_ref,
        release: do_release,
    },
    get_data: do_get_data,
    get_data_here: do_get_data_here,
    query_get_data: do_query_get_data,
    get_canonical_format_etc: do_get_canonical_format_etc,
    set_data: do_set_data,
    enum_format_etc: do_enum_format_etc,
    d_advise: do_d_advise,
    d_unadvise: do_d_unadvise,
    enum_d_advise: do_enum_d_advise,
};

impl DataObject {
    fn new(paths: &[PathBuf]) -> *mut std::ffi::c_void {
        let hglobal = make_hdrop_global(paths).ok();
        let obj = Box::new(DataObject {
            vtbl: &IDATA_OBJECT_VTBL,
            ref_count: Cell::new(1),
            hglobal: Cell::new(hglobal),
        });
        Box::into_raw(obj) as *mut std::ffi::c_void
    }
}

unsafe extern "system" fn do_query_interface(
    _this: *mut std::ffi::c_void,
    iid: *const GUID,
    ppv: *mut *mut std::ffi::c_void,
) -> HRESULT {
    if iid.is_null() || ppv.is_null() {
        return E_NOINTERFACE;
    }
    let iid = &*iid;
    if IsEqualGUID(iid, &IID_IUNKNOWN_VAL) || IsEqualGUID(iid, &IID_IDATAOBJECT_VAL) {
        *ppv = _this;
        let obj = unsafe { &mut *(_this as *mut DataObject) };
        obj.ref_count.set(1);
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn do_add_ref(_this: *mut std::ffi::c_void) -> ULONG {
    let obj = unsafe { &mut *(_this as *mut DataObject) };
    let count = obj.ref_count.get() + 1;
    obj.ref_count.set(count);
    count
}

unsafe extern "system" fn do_release(_this: *mut std::ffi::c_void) -> ULONG {
    let obj = unsafe { &mut *(_this as *mut DataObject) };
    let count = obj.ref_count.get() - 1;
    obj.ref_count.set(count);
    if count == 0 {
        if let Some(h) = obj.hglobal.take() {
            GlobalFree(h);
        }
        unsafe { drop(Box::from_raw(_this as *mut DataObject)) };
    }
    count
}

unsafe extern "system" fn do_get_data(
    _this: *mut std::ffi::c_void,
    pFormatetcIn: *mut FORMATETC,
    pMedium: *mut STGMEDIUM,
) -> HRESULT {
    if pFormatetcIn.is_null() || pMedium.is_null() {
        return E_NOINTERFACE;
    }
    let fmt = &*pFormatetcIn;
    if fmt.cfFormat != CF_HDROP_VALUE || fmt.tymed != TYMED_HGLOBAL {
        return 0x80040064u32 as i32; // DATA_E_FORMATETC
    }
    let obj = &mut *(_this as *mut DataObject);
    if let Some(h) = obj.hglobal.take() {
        let mut u_box = Box::new(std::mem::zeroed::<STGMEDIUM_u>());
        let u_ptr = Box::into_raw(u_box);
        // STGMEDIUM_u 的首字段即为 hGlobal (HGLOBAL)，通过原始指针写入
        unsafe {
            *(u_ptr as *mut HGLOBAL) = h;
        }
        (*pMedium).u = u_ptr;
        (*pMedium).tymed = TYMED_HGLOBAL;
        (*pMedium).pUnkForRelease = ptr::null_mut();
        S_OK
    } else {
        E_NOTIMPL
    }
}

unsafe extern "system" fn do_get_data_here(
    _this: *mut std::ffi::c_void,
    _pFormatetc: *mut FORMATETC,
    _pMedium: *mut STGMEDIUM,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_query_get_data(
    _this: *mut std::ffi::c_void,
    pFormatetc: *mut FORMATETC,
) -> HRESULT {
    if pFormatetc.is_null() {
        return E_NOINTERFACE;
    }
    let fmt = &*pFormatetc;
    if fmt.cfFormat == CF_HDROP_VALUE && fmt.tymed == TYMED_HGLOBAL {
        S_OK
    } else {
        0x80040064u32 as i32 // DATA_E_FORMATETC
    }
}

unsafe extern "system" fn do_get_canonical_format_etc(
    _this: *mut std::ffi::c_void,
    _pFormatetcIn: *mut FORMATETC,
    _pFormatetcOut: *mut FORMATETC,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_set_data(
    _this: *mut std::ffi::c_void,
    _pFormatetc: *mut FORMATETC,
    _pMedium: *mut STGMEDIUM,
    _fRelease: BOOL,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_enum_format_etc(
    _this: *mut std::ffi::c_void,
    _dwDirection: DWORD,
    _ppenum: *mut *mut std::ffi::c_void,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_d_advise(
    _this: *mut std::ffi::c_void,
    _pFormatetc: *mut FORMATETC,
    _advf: DWORD,
    _pAdvSink: *mut std::ffi::c_void,
    _pdwConnection: *mut DWORD,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_d_unadvise(
    _this: *mut std::ffi::c_void,
    _dwConnection: DWORD,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn do_enum_d_advise(
    _this: *mut std::ffi::c_void,
    _ppenum: *mut *mut std::ffi::c_void,
) -> HRESULT {
    E_NOTIMPL
}

// ---------- 辅助：构造 CF_HDROP HGLOBAL ----------

fn make_hdrop_global(paths: &[PathBuf]) -> Result<HGLOBAL, String> {
    let mut file_list: Vec<u16> = Vec::new();
    for p in paths {
        file_list.extend(p.as_os_str().encode_wide());
        file_list.push(0);
    }
    file_list.push(0);

    let dropfiles_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = dropfiles_size + file_list.len() * std::mem::size_of::<u16>();

    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, total_bytes);
        if hglobal.is_null() {
            return Err("分配拖放内存失败".to_string());
        }
        let locked = GlobalLock(hglobal);
        if locked.is_null() {
            GlobalFree(hglobal);
            return Err("锁定拖放内存失败".to_string());
        }

        let mut drop: DROPFILES = std::mem::zeroed();
        drop.pFiles = dropfiles_size as u32;
        drop.pt = POINT { x: 0, y: 0 };
        drop.fNC = 0;
        drop.fWide = 1;
        ptr::write(locked as *mut DROPFILES, drop);

        let data = (locked as *mut u8).add(dropfiles_size) as *mut u16;
        ptr::copy_nonoverlapping(file_list.as_ptr(), data, file_list.len());

        GlobalUnlock(hglobal);
        Ok(hglobal)
    }
}

// ---------- 拖放源启动 ----------

// 将选中插件拖拽到资源管理器。在 ListView 的鼠标拖动检测到拖入阈值后调用。
// 注：DoDragDrop / COM 接口实现暂时禁用，避免崩溃；后续可借助 windows crate 重写。
fn start_drag_drop(ui: &Ui, state: &Rc<RefCell<AppState>>, hwnd_list: isize) {
    // 收集两个列表的选中文件路径
    let mut paths: Vec<PathBuf> = Vec::new();
    {
        let st = state.borrow();
        for p in selected_plugins(&ui.enabled_list, &st.enabled)
            .into_iter()
            .chain(selected_plugins(&ui.disabled_list, &st.disabled).into_iter())
        {
            if let Some(path) = p.active_path() {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
    }
    if paths.is_empty() {
        return;
    }
    // log::append(&format!("start_drag_drop: 路径 {} 条（COM 已禁用，未执行 DoDragDrop）", paths.len()));
    let _ = (ui, hwnd_list, paths);
}

// 判断鼠标移动是否超过系统拖动阈值
fn is_drag_threshold_exceeded(pt_start: POINT, pt_curr: POINT) -> bool {
    unsafe {
        let mut cx = 4i32;
        let mut cy = 4i32;
        // SPI_GETDRAGWIDTH = 0x0074, SPI_GETDRAGHEIGHT = 0x0075（winapi-0.3.9 未导出，手动指定）
        SystemParametersInfoW(0x0074, 0, &mut cx as *mut i32 as LPVOID, 0);
        SystemParametersInfoW(0x0075, 0, &mut cy as *mut i32 as LPVOID, 0);
        (pt_curr.x - pt_start.x).abs() > cx.max(4) || (pt_curr.y - pt_start.y).abs() > cy.max(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    #[test]
    fn offscreen_window_moves_to_primary() {
        let primary = rect(0, 0, 1920, 1040);
        let works = [primary];
        let mut cfg = config::WindowCfg {
            x: 3500,
            y: 200,
            w: 960,
            h: 800,
        };
        fit_window_to_workspaces(&mut cfg, &works, primary);
        assert_eq!(cfg.x, (1920 - 960) / 2);
        assert_eq!(cfg.y, (1040 - 800) / 2);
        assert_eq!((cfg.w, cfg.h), (960, 800));
    }

    #[test]
    fn keeps_window_on_secondary_monitor() {
        let primary = rect(0, 0, 1920, 1040);
        let secondary = rect(1920, 0, 3840, 1040);
        let works = [primary, secondary];
        let mut cfg = config::WindowCfg {
            x: 2200,
            y: 120,
            w: 960,
            h: 800,
        };
        fit_window_to_workspaces(&mut cfg, &works, primary);
        assert_eq!((cfg.x, cfg.y, cfg.w, cfg.h), (2200, 120, 960, 800));
    }

    #[test]
    fn oversized_window_is_clamped_into_work_area() {
        let primary = rect(0, 0, 1366, 728);
        let works = [primary];
        let mut cfg = config::WindowCfg {
            x: -50,
            y: -30,
            w: 2400,
            h: 1400,
        };
        fit_window_to_workspaces(&mut cfg, &works, primary);
        assert_eq!((cfg.w, cfg.h), (1366, 728));
        assert_eq!((cfg.x, cfg.y), (0, 0));
    }
}
