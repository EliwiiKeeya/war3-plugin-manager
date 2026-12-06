use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Enabled,
    Disabled,
    Conflict,
}

#[derive(Clone, Debug)]
pub struct Plugin {
    /// 去掉 `.disabled` 后的显示名，例如 `SD_1.27A.asi`
    pub base_name: String,
    /// 相对魔兽根目录的路径，当前等同于 base_name，保留字段以便将来支持子目录
    pub rel_path: String,
    pub enabled_path: Option<PathBuf>,
    pub disabled_path: Option<PathBuf>,
    pub size: u64,
    pub state: State,
    pub protected: bool,
}

impl Plugin {
    pub fn is_protected(&self) -> bool {
        self.protected
    }

    /// 返回当前实际存在的文件路径（已启用优先，其次已禁用）
    pub fn active_path(&self) -> Option<&PathBuf> {
        self.enabled_path.as_ref().or(self.disabled_path.as_ref())
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}
