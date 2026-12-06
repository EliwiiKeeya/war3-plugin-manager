use crate::model::{Plugin, State};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Undo {
    pub from: PathBuf,
    pub to: PathBuf,
    pub label: String,
    /// 该插件相对魔兽根目录的显示名，用于检查保护名单
    pub rel_path: String,
}

pub fn disable(plugin: &Plugin) -> Result<Undo, String> {
    if plugin.state != State::Enabled {
        return Err(format!("{} 当前不是已启用状态", plugin.base_name));
    }
    if plugin.is_protected() {
        return Err(format!("{} 已锁定，不能禁用", plugin.base_name));
    }

    let from = plugin
        .enabled_path
        .clone()
        .ok_or_else(|| format!("找不到 {} 的文件", plugin.base_name))?;

    let mut name = from
        .file_name()
        .ok_or_else(|| "文件名无效".to_string())?
        .to_os_string();
    name.push(".disabled");
    let to = from.with_file_name(name);

    if to.exists() {
        return Err(format!("目标已存在：{}", to.display()));
    }

    std::fs::rename(&from, &to).map_err(|e| format!("禁用 {} 失败：{}", plugin.base_name, e))?;

    Ok(Undo {
        from,
        to,
        label: format!("禁用 {}", plugin.base_name),
        rel_path: plugin.rel_path.clone(),
    })
}

pub fn enable(plugin: &Plugin) -> Result<Undo, String> {
    if plugin.state != State::Disabled {
        return Err(format!("{} 当前不是已禁用状态", plugin.base_name));
    }

    let from = plugin
        .disabled_path
        .clone()
        .ok_or_else(|| format!("找不到 {} 的禁用文件", plugin.base_name))?;

    let name = from
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "文件名无效".to_string())?;
    let base = name
        .strip_suffix(".disabled")
        .ok_or_else(|| format!("{} 不是 .disabled 结尾", name))?;
    let to = from.with_file_name(base);

    if to.exists() {
        return Err(format!("目标已存在：{}", to.display()));
    }

    std::fs::rename(&from, &to).map_err(|e| format!("启用 {} 失败：{}", plugin.base_name, e))?;

    Ok(Undo {
        from,
        to,
        label: format!("启用 {}", plugin.base_name),
        rel_path: plugin.rel_path.clone(),
    })
}

pub fn undo(u: &Undo, protected: &[String]) -> Result<(), String> {
    // 已锁定的插件不允许撤销，防止用户误操作把被锁定的文件恢复出来
    let rel_lower = u.rel_path.to_lowercase();
    if protected.iter().any(|p| p.to_lowercase() == rel_lower) {
        let display = std::path::Path::new(&u.rel_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&u.rel_path);
        return Err(format!("{} 已锁定，不能撤销", display));
    }
    if !u.to.exists() {
        return Err(format!("无法撤销「{}」：{} 已不存在", u.label, u.to.display()));
    }
    if u.from.exists() {
        return Err(format!("无法撤销「{}」：{} 已存在", u.label, u.from.display()));
    }
    std::fs::rename(&u.to, &u.from).map_err(|e| format!("撤销「{}」失败：{}", u.label, e))
}

/// 删除插件文件。permanent=false 走回收站，true 永久删除。
pub fn delete(path: &Path, permanent: bool) -> Result<(), String> {
    if permanent {
        std::fs::remove_file(path).map_err(|e| format!("删除 {} 失败：{}", path.display(), e))
    } else {
        crate::installer::recycle(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Plugin;
    use std::io::Write;
    use std::path::Path;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w3pm-ops-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(b"plugin").unwrap();
    }

    fn plugin(dir: &Path, name: &str, state: State, protected: bool) -> Plugin {
        let base = name.trim_end_matches(".disabled").to_string();
        let enabled = dir.join(&base);
        let disabled = dir.join(format!("{}.disabled", base));
        Plugin {
            base_name: base.clone(),
            rel_path: base,
            enabled_path: enabled.exists().then(|| enabled.clone()),
            disabled_path: disabled.exists().then(|| disabled.clone()),
            size: 6,
            state,
            protected,
        }
    }

    #[test]
    fn disable_then_undo_round_trip() {
        let dir = temp_dir("roundtrip");
        touch(&dir.join("a.asi"));

        let p = plugin(&dir, "a.asi", State::Enabled, false);
        let u = disable(&p).unwrap();
        assert!(!dir.join("a.asi").exists());
        assert!(dir.join("a.asi.disabled").exists());

        undo(&u, &[]).unwrap();
        assert!(dir.join("a.asi").exists());
        assert!(!dir.join("a.asi.disabled").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn enable_restores_original_name() {
        let dir = temp_dir("enable");
        touch(&dir.join("b.mix.disabled"));

        let p = plugin(&dir, "b.mix.disabled", State::Disabled, false);
        enable(&p).unwrap();
        assert!(dir.join("b.mix").exists());
        assert!(!dir.join("b.mix.disabled").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn protected_cannot_be_disabled() {
        let dir = temp_dir("protected");
        touch(&dir.join("guard.asi"));

        let p = plugin(&dir, "guard.asi", State::Enabled, true);
        let err = disable(&p).unwrap_err();
        assert!(err.contains("已锁定"), "unexpected error: {}", err);
        assert!(dir.join("guard.asi").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn undo_blocked_when_protected() {
        let dir = temp_dir("undo-protected");
        touch(&dir.join("lock.asi"));

        // 先禁用一个未锁定插件，得到 Undo；其 rel_path 为 "lock.asi"
        let p = plugin(&dir, "lock.asi", State::Enabled, false);
        let u = disable(&p).unwrap();
        assert!(dir.join("lock.asi.disabled").exists());
        assert!(!dir.join("lock.asi").exists());

        // protected 列表忽略大小写命中 rel_path，撤销应被拒绝
        let protected = vec!["LOCK.ASI".to_string()];
        let err = undo(&u, &protected).unwrap_err();
        assert!(err.contains("已锁定"), "unexpected error: {}", err);

        // 文件未被改动：仍是 .disabled，原文件未被恢复
        assert!(dir.join("lock.asi.disabled").exists());
        assert!(!dir.join("lock.asi").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn conflict_is_rejected() {
        let dir = temp_dir("conflict");
        touch(&dir.join("c.asi"));
        touch(&dir.join("c.asi.disabled"));

        let p = plugin(&dir, "c.asi", State::Conflict, false);
        assert!(disable(&p).is_err());
        assert!(dir.join("c.asi").exists());
        assert!(dir.join("c.asi.disabled").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_to_recycle_removes_from_original_path() {
        let dir = temp_dir("del-recycle");
        let f = dir.join("gone.asi");
        touch(&f);
        assert!(f.exists());

        delete(&f, false).unwrap();
        // 回收站在不同环境行为可能不一，只断言文件从原路径消失
        assert!(!f.exists(), "文件应已移入回收站，原路径不再存在");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_permanent_removes_file() {
        let dir = temp_dir("del-perm");
        let f = dir.join("gone.asi");
        touch(&f);
        assert!(f.exists());

        delete(&f, true).unwrap();
        assert!(!f.exists(), "文件应已被永久删除");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_permanent_nonexistent_returns_err() {
        let dir = temp_dir("del-missing");
        let f = dir.join("nope.asi");
        let err = delete(&f, true).unwrap_err();
        assert!(err.contains("删除"), "unexpected error: {}", err);

        std::fs::remove_dir_all(&dir).ok();
    }
}
