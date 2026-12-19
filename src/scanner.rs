use crate::config::Config;
use crate::model::{Plugin, State};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Slot {
    base_name: String,
    enabled: Option<(PathBuf, u64)>,
    disabled: Option<(PathBuf, u64)>,
}

/// `.gitignore` 风格的通配符匹配（忽略大小写）。
///
/// - `*`  匹配任意多个非路径分隔符字符
/// - `?`  匹配一个非路径分隔符字符
/// - `**` 匹配任意多个字符（可跨目录）
/// - 规则不含 `/`（或 `\`）时，按路径最后一段的文件名匹配
/// - 规则含分隔符时，按相对路径匹配；开头的 `/` 表示从根开始
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim().replace('\\', "/");
    let path = path.replace('\\', "/");
    if pattern.is_empty() {
        return false;
    }

    if !pattern.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path.as_str());
        return match_chars(&pattern, name);
    }

    let pattern = pattern.trim_start_matches('/');
    match_chars(pattern, path.trim_start_matches('/'))
}

fn match_chars(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = text.chars().collect();
    let mut memo = vec![vec![None; s.len() + 1]; p.len() + 1];
    match_at(0, 0, &p, &s, &mut memo)
}

fn match_at(
    pi: usize,
    si: usize,
    p: &[char],
    s: &[char],
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(value) = memo[pi][si] {
        return value;
    }

    let result = if pi == p.len() {
        si == s.len()
    } else {
        match p[pi] {
            '*' => {
                let double = pi + 1 < p.len() && p[pi + 1] == '*';
                if double {
                    let mut next = pi;
                    while next < p.len() && p[next] == '*' {
                        next += 1;
                    }
                    // `**/` 可匹配零层目录，例如 `**/foo.asi` 命中根目录的 foo.asi。
                    let mut matched = match_at(next, si, p, s, memo);
                    if !matched && next < p.len() && p[next] == '/' {
                        matched = match_at(next + 1, si, p, s, memo);
                    }
                    matched || (si < s.len() && match_at(pi, si + 1, p, s, memo))
                } else {
                    match_at(pi + 1, si, p, s, memo)
                        || (si < s.len() && s[si] != '/' && match_at(pi, si + 1, p, s, memo))
                }
            }
            '?' => si < s.len() && s[si] != '/' && match_at(pi + 1, si + 1, p, s, memo),
            c => {
                si < s.len()
                    && s[si].to_ascii_lowercase() == c.to_ascii_lowercase()
                    && match_at(pi + 1, si + 1, p, s, memo)
            }
        }
    };

    memo[pi][si] = Some(result);
    result
}

/// 判断相对路径是否命中屏蔽规则（支持 `.gitignore` 风格通配符，忽略大小写）。
pub fn is_blocked(config: &Config, rel_path: &str) -> bool {
    config
        .blocked
        .iter()
        .filter(|r| !r.trim().is_empty())
        .any(|r| glob_match(r.trim(), rel_path))
}

fn is_plugin_name(name: &str, sniff_names: &[String]) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    sniff_names
        .iter()
        .any(|s| s.to_ascii_lowercase() == ext)
}

/// 扫描魔兽根目录（只扫一层），按文件名合并启用/禁用两份文件。
pub fn scan(root: &Path, config: &Config) -> Vec<Plugin> {
    let mut map: BTreeMap<String, Slot> = BTreeMap::new();
    let sniff_names = &config.sniff_names;

    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }

        let path = entry.path();
        let name = match path.file_name().and_then(|s| s.to_str()) {
            Some(name) => name.to_owned(),
            None => continue,
        };

        let (base_name, is_disabled) = if let Some(stripped) = name.strip_suffix(".disabled") {
            if !is_plugin_name(stripped, sniff_names) {
                continue;
            }
            (stripped.to_owned(), true)
        } else {
            if !is_plugin_name(&name, sniff_names) {
                continue;
            }
            (name.clone(), false)
        };

        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let key = base_name.to_ascii_lowercase();
        let slot = map.entry(key).or_insert_with(|| Slot {
            base_name: base_name.clone(),
            enabled: None,
            disabled: None,
        });

        if is_disabled {
            slot.disabled = Some((path, size));
        } else {
            slot.enabled = Some((path, size));
        }
    }

    let mut out = Vec::new();
    for (_key, slot) in map {
        let state = match (slot.enabled.is_some(), slot.disabled.is_some()) {
            (true, false) => State::Enabled,
            (false, true) => State::Disabled,
            (true, true) => State::Conflict,
            (false, false) => continue,
        };

        let rel_path = slot.base_name.clone();
        if is_blocked(config, &rel_path) {
            continue;
        }
        if config
            .hidden
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&rel_path))
        {
            continue;
        }

        let protected = config
            .protected
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&rel_path));

        let size = slot
            .enabled
            .as_ref()
            .map(|(_, s)| *s)
            .or_else(|| slot.disabled.as_ref().map(|(_, s)| *s))
            .unwrap_or(0);

        out.push(Plugin {
            base_name: slot.base_name,
            rel_path,
            enabled_path: slot.enabled.map(|(p, _)| p),
            disabled_path: slot.disabled.map(|(p, _)| p),
            size,
            state,
            protected,
        });
    }

    out.sort_by(|a, b| a.base_name.to_ascii_lowercase().cmp(&b.base_name.to_ascii_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::State;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w3pm-scan-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, name: &str, bytes: usize) {
        let mut f = std::fs::File::create(dir.join(name)).unwrap();
        f.write_all(&vec![b'x'; bytes]).unwrap();
    }

    fn cfg(protected: &[&str], hidden: &[&str]) -> Config {
        Config {
            warcraft_path: String::new(),
            watch_roots: Vec::new(),
            protected: protected.iter().map(|s| s.to_string()).collect(),
            blocked: Vec::new(),
            blocked_initialized: true,
            hidden: hidden.iter().map(|s| s.to_string()).collect(),
            ignored_sources: Vec::new(),
            sniff_names: vec!["asi".to_string(), "mix".to_string()],
            ask_on_sniff: true,
            auto_sniff: true,
            delete_source_after_install: true,
            run_dialog_enabled: false,
            last_scan_at: None,
            first_run_done: false,
            window: Default::default(),
        }
    }

    #[test]
    fn classifies_enabled_disabled_and_conflict() {
        let dir = temp_dir("state");
        write(&dir, "a.asi", 10);
        write(&dir, "b.asi.disabled", 20);
        write(&dir, "c.asi", 30);
        write(&dir, "c.asi.disabled", 40);
        write(&dir, "ignore.txt", 1);
        write(&dir, "d.dll", 1);

        let plugins = scan(&dir, &cfg(&[], &[]));
        let names: Vec<_> = plugins.iter().map(|p| p.base_name.as_str()).collect();
        assert_eq!(names, vec!["a.asi", "b.asi", "c.asi"]);

        let a = &plugins[0];
        assert_eq!(a.state, State::Enabled);
        assert_eq!(a.size, 10);
        assert!(a.enabled_path.is_some() && a.disabled_path.is_none());

        let b = &plugins[1];
        assert_eq!(b.state, State::Disabled);
        assert!(b.enabled_path.is_none() && b.disabled_path.is_some());

        let c = &plugins[2];
        assert_eq!(c.state, State::Conflict);
        assert!(c.enabled_path.is_some() && c.disabled_path.is_some());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn respects_hidden_and_protected() {
        let dir = temp_dir("lists");
        write(&dir, "keep.asi", 1);
        write(&dir, "hide.asi", 1);
        write(&dir, "guard.asi", 1);

        let plugins = scan(&dir, &cfg(&["guard.asi"], &["hide.asi"]));
        assert_eq!(plugins.len(), 2);
        let guard = plugins.iter().find(|p| p.base_name == "guard.asi").unwrap();
        assert!(guard.is_protected());
        assert!(plugins.iter().all(|p| p.base_name != "hide.asi"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn blocked_glob_hides_matching_plugins() {
        let dir = temp_dir("blocked");
        write(&dir, "keep.asi", 1);
        write(&dir, "bliz-aux.asi", 1);
        write(&dir, "bliz-other.mix.disabled", 1);

        let mut c = cfg(&[], &[]);
        c.blocked = vec!["bliz-*".to_string()];
        let plugins = scan(&dir, &c);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].base_name, "keep.asi");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dll_not_scanned() {
        let dir = temp_dir("dll");
        write(&dir, "mod.dll", 1);
        assert!(scan(&dir, &cfg(&[], &[])).is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }
}
