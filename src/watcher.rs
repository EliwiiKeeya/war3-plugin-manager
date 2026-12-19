use crate::config::Config;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: String,
    pub size: u64,
    pub modified: i64,
}

fn home_dir() -> String {
    std::env::var("USERPROFILE").unwrap_or_default()
}

fn glob_match(pattern: &str, name: &str) -> bool {
    // 只支持 * 通配，够覆盖 QQ 号目录
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);

    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].to_lowercase().eq(n[ni].to_lowercase())) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 判断文件名是否命中嗅探类型过滤。
///
/// 规则可以是后缀名（`asi`、`.asi`、`*.asi`），也可以是文件名通配符（`*loader*`）。
fn sniff_name_matches(patterns: &[String], name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    patterns
        .iter()
        .filter(|p| !p.trim().is_empty())
        .any(|p| {
            let pattern = p.trim();
            if pattern.contains('*') || pattern.contains('?') {
                glob_match(pattern, name)
            } else {
                let normalized = pattern
                    .strip_prefix("*.")
                    .or_else(|| pattern.strip_prefix('.'))
                    .unwrap_or(pattern);
                !ext.is_empty() && normalized.eq_ignore_ascii_case(&ext)
            }
        })
}

/// 展开 %USERPROFILE% 和最后一段里的 * 通配。
pub fn expand_root(pattern: &str) -> Vec<PathBuf> {
    let expanded = pattern.replace("%USERPROFILE%", &home_dir());
    let path = PathBuf::from(&expanded);

    let file_name = match path.file_name().and_then(|s| s.to_str()) {
        Some(name) => name.to_owned(),
        None => return vec![path],
    };

    if !file_name.contains('*') && !file_name.contains('?') {
        return vec![path];
    }

    let parent = match path.parent() {
        Some(parent) => parent.to_path_buf(),
        None => return Vec::new(),
    };

    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if glob_match(&file_name, &name) {
                out.push(entry.path());
            }
        }
    }
    out
}

fn modified_unix(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 移除忽略名单中已不存在的路径（文件被删除、移动或重命名）。
///
/// 忽略名单按完整路径记录。若路径已被删除/移走/改名，但记录仍保留，
/// 之后同名文件写入同一路径时会被误认为已忽略而无法再次嗅探。
/// 返回是否发生变更，调用方负责保存配置。
pub fn prune_ignored_sources(config: &mut Config) -> bool {
    let before = config.ignored_sources.len();
    config.ignored_sources.retain(|raw| {
        let path = raw.trim();
        !path.is_empty() && Path::new(path).exists()
    });
    config.ignored_sources.len() != before
}

/// 扫描嗅探目录里全部命中规则的插件文件（不按修改时间过滤）。
///
/// 目录变更通知只能说明“目录变了”，无法覆盖这些情况：
/// - 资源管理器右键新建文件后过几秒才改名成 `.asi`，改名不会更新修改时间；
/// - 从模板复制或从别处移入的文件保留旧修改时间。
///
/// 因此这里返回全部候选，由调用方结合自己已知的文件集合判断哪些是新增。
pub fn scan_all(config: &Config, root: &Path) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();

    for pattern in &config.watch_roots {
        for dir in expand_root(pattern) {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };

            for entry in entries.flatten() {
                let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
                if !is_file {
                    continue;
                }

                let path = entry.path();
                if !config.sniff_names.is_empty() {
                    let name = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    if !sniff_name_matches(&config.sniff_names, name) {
                        continue;
                    }
                }

                let path_text = path.to_string_lossy().to_string();
                if config
                    .ignored_sources
                    .iter()
                    .any(|i| i.eq_ignore_ascii_case(&path_text))
                {
                    continue;
                }

                let modified = modified_unix(&path);
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);

                // 魔兽目录已有同名同大小文件，视为已安装
                if let Some(name) = path.file_name() {
                    let existing = root.join(name);
                    if existing.exists() {
                        let existing_size = std::fs::metadata(&existing).map(|m| m.len()).unwrap_or(0);
                        if existing_size == size {
                            continue;
                        }
                    }
                }

                if out.iter().any(|c| c.path == path) {
                    continue;
                }

                out.push(Candidate {
                    path,
                    source: pattern.clone(),
                    size,
                    modified,
                });
            }
        }
    }

    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

/// 扫描嗅探目录里晚于 `since` 的插件文件（按修改时间过滤的旧接口）。
pub fn scan(config: &Config, root: &Path, since: i64) -> Vec<Candidate> {
    let mut out = scan_all(config, root);
    out.retain(|c| c.modified > since);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w3pm-watch-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_at(path: &Path, bytes: &[u8], when: SystemTime) {
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    fn cfg(root: &Path) -> Config {
        Config {
            warcraft_path: String::new(),
            watch_roots: vec![root.to_string_lossy().to_string()],
            protected: Vec::new(),
            blocked: Vec::new(),
            blocked_initialized: true,
            hidden: Vec::new(),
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
    fn finds_only_files_newer_than_since() {
        let dir = temp_dir("since");
        let now = SystemTime::now();
        write_at(&dir.join("new.asi"), b"new", now);
        write_at(&dir.join("old.asi"), b"old", now - Duration::from_secs(3600));
        write_at(&dir.join("note.txt"), b"x", now);

        let game = temp_dir("game-empty");
        let since = now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 60;
        let found = scan(&cfg(&dir), &game, since);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path.file_name().unwrap(), "new.asi");

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&game).ok();
    }

    #[test]
    fn scan_all_keeps_old_mtime_files() {
        let dir = temp_dir("scan-all");
        let now = SystemTime::now();
        write_at(&dir.join("old.asi"), b"old", now - Duration::from_secs(3600));

        let game = temp_dir("game-empty");
        let since = now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 60;
        // 旧接口按修改时间过滤，会漏掉保留旧时间的文件。
        assert!(scan(&cfg(&dir), &game, since).is_empty());
        // scan_all 不按时间过滤，交给调用方的已知集合判定新增。
        let all = scan_all(&cfg(&dir), &game);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].path.file_name().unwrap(), "old.asi");

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&game).ok();
    }

    #[test]
    fn skips_already_installed_same_size() {
        let dir = temp_dir("installed");
        let game = temp_dir("game");
        let now = SystemTime::now();
        write_at(&dir.join("dup.asi"), b"12345", now);
        write_at(&game.join("dup.asi"), b"12345", now);

        let since = now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 60;
        assert!(scan(&cfg(&dir), &game, since).is_empty());

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&game).ok();
    }

    #[test]
    fn respects_ignored_sources() {
        let dir = temp_dir("ignored");
        let game = temp_dir("game");
        let now = SystemTime::now();
        let file = dir.join("skip.asi");
        write_at(&file, b"x", now);

        let mut c = cfg(&dir);
        c.ignored_sources.push(file.to_string_lossy().to_string());
        let since = now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 60;
        assert!(scan(&c, &game, since).is_empty());

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&game).ok();
    }

    #[test]
    fn prunes_missing_ignored_sources() {
        let dir = temp_dir("ignored-prune");
        let keep = dir.join("keep.asi");
        let gone = dir.join("gone.asi");
        write_at(&keep, b"x", SystemTime::now());

        let mut c = cfg(&dir);
        c.ignored_sources = vec![
            keep.to_string_lossy().to_string(),
            gone.to_string_lossy().to_string(),
            "   ".to_string(),
        ];

        assert!(prune_ignored_sources(&mut c));
        assert_eq!(c.ignored_sources, vec![keep.to_string_lossy().to_string()]);
        assert!(!prune_ignored_sources(&mut c));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn expands_userprofile_placeholder() {
        let roots = expand_root("%USERPROFILE%\\Downloads");
        assert_eq!(roots.len(), 1);
        assert!(roots[0].to_string_lossy().ends_with("Downloads"));
    }
}
