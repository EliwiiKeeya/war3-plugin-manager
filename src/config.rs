use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const APP_DIR: &str = "War3PluginManager";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WindowCfg {
    pub w: i32,
    pub h: i32,
    pub x: i32,
    pub y: i32,
}

impl Default for WindowCfg {
    fn default() -> Self {
        WindowCfg { w: 1200, h: 800, x: 240, y: 80 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    /// 魔兽根目录，唯一的管理目录
    #[serde(default)]
    pub warcraft_path: String,
    /// 嗅探目录，支持 %USERPROFILE% 与 * 通配
    #[serde(default = "default_watch_roots")]
    pub watch_roots: Vec<String>,
    /// 保护名单：永不允许禁用
    #[serde(default = "default_protected")]
    pub protected: Vec<String>,
    /// 屏蔽名单：匹配通配符规则的插件不在列表显示（取代旧的逐文件锁定）。
    #[serde(default = "default_blocked")]
    pub blocked: Vec<String>,
    /// 配置中是否存在 blocked 字段（用于区分“旧配置需要迁移”与“用户主动清空”）。
    #[serde(default)]
    pub blocked_initialized: bool,
    /// 隐藏名单：不在列表显示
    #[serde(default)]
    pub hidden: Vec<String>,
    /// 用户选择"忽略"的嗅探文件（完整路径）
    #[serde(default)]
    pub ignored_sources: Vec<String>,
    /// 只嗅探这些文件名（支持 * 通配）。为空表示不过滤。
    #[serde(default = "default_sniff_names")]
    pub sniff_names: Vec<String>,
    /// 嗅探到新插件后是否弹窗询问
    #[serde(default = "default_true")]
    pub ask_on_sniff: bool,
    /// 是否启用自动嗅探插件（监听下载目录并自动扫描）
    #[serde(default = "default_true")]
    pub auto_sniff: bool,
    /// 安装后删除源文件（走回收站）
    #[serde(default = "default_true")]
    pub delete_source_after_install: bool,
    /// 是否在“运行”对话框（Win+R）中启用 w3p 启动命令。
    /// 启用后会写入 HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\App Paths\w3p.exe，
    /// 无需管理员权限，任意位置输入 w3p 即可启动程序。
    #[serde(default)]
    pub run_dialog_enabled: bool,
    /// 上次嗅探时间（unix 秒）
    #[serde(default)]
    pub last_scan_at: Option<i64>,
    /// 是否已完成首次启动的魔兽目录探测（避免每次启动重复询问）
    #[serde(default)]
    pub first_run_done: bool,
    #[serde(default)]
    pub window: WindowCfg,
}

fn default_true() -> bool {
    true
}

pub fn default_sniff_names() -> Vec<String> {
    vec!["ASI".to_string(), "MIX".to_string(), "PKG".to_string()]
}

pub fn default_watch_roots() -> Vec<String> {
    vec![
        "%USERPROFILE%\\Downloads".to_string(),
        "%USERPROFILE%\\Documents\\Tencent Files\\*\\FileRecv".to_string(),
    ]
}

fn default_protected() -> Vec<String> {
    vec!["redist\\miles\\Mp3dec.asi".to_string()]
}

fn default_blocked() -> Vec<String> {
    Vec::new()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            warcraft_path: String::new(),
            watch_roots: default_watch_roots(),
            protected: default_protected(),
            blocked: default_blocked(),
            blocked_initialized: true,
            hidden: Vec::new(),
            ignored_sources: Vec::new(),
            sniff_names: default_sniff_names(),
            ask_on_sniff: true,
            auto_sniff: true,
            delete_source_after_install: true,
            run_dialog_enabled: false,
            last_scan_at: None,
            first_run_done: false,
            window: WindowCfg::default(),
        }
    }
}

pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    base.join(APP_DIR)
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

pub fn log_path() -> PathBuf {
    app_dir().join("operations.log")
}

impl Config {
    pub fn load() -> Config {
        let path = config_path();
        let mut cfg = match std::fs::read_to_string(&path) {
            Ok(text) => {
                // 记事本等编辑器可能写入 UTF-8 BOM，serde_json 不接受
                let text = text.trim_start_matches('\u{feff}');
                serde_json::from_str(text).unwrap_or_else(|e| {
                    eprintln!("配置文件解析失败，使用默认值：{}", e);
                    Config::default()
                })
            }
            Err(_) => Config::default(),
        };
        // 旧配置迁移：旧的逐文件锁定（protected）转为屏蔽隐藏。
        // 仅当配置文件从未写过 blocked 字段时迁移；用户主动清空后不会被再次复活。
        if !cfg.blocked_initialized {
            cfg.blocked = cfg.protected.clone();
            cfg.blocked_initialized = true;
        }
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = app_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建配置目录失败：{}", e))?;
        let text = serde_json::to_string_pretty(self).map_err(|e| format!("序列化配置失败：{}", e))?;
        // 符合 POSIX 文本文件惯例：以 \n 换行，并在文件末尾保留一个空行（尾随换行符）。
        let text = format!("{}\n", text);
        std::fs::write(config_path(), text).map_err(|e| format!("写入配置失败：{}", e))
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 本地时间字符串，用于操作日志。
pub fn now_display() -> String {
    use winapi::um::minwinbase::SYSTEMTIME;
    use winapi::um::sysinfoapi::GetLocalTime;

    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}
