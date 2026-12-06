use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

const CANDIDATES: [(&str, &str); 5] = [
    (
        r"SOFTWARE\WOW6432Node\Blizzard Entertainment\Warcraft III",
        "InstallPath",
    ),
    (
        r"SOFTWARE\Blizzard Entertainment\Warcraft III",
        "InstallPath",
    ),
    (
        r"SOFTWARE\WOW6432Node\Blizzard Entertainment\Warcraft III",
        "War3Path",
    ),
    (r"SOFTWARE\Blizzard Entertainment\Warcraft III", "War3Path"),
    (
        r"SOFTWARE\WOW6432Node\Blizzard Entertainment\Warcraft III",
        "InstallPath",
    ),
];

pub fn is_warcraft_dir(path: &PathBuf) -> bool {
    path.join("war3.mpq").exists()
        || path.join("War3.mpq").exists()
        || path.join("War3.exe").exists()
        || path.join("war3.exe").exists()
}

/// 把路径各级名字还原成文件系统里实际的大小写。
///
/// 注册表里的 `InstallPath` 常被写成全小写（如 `d:\program files (x86)\warcraft iii`）。
/// Windows 本身不区分大小写，但界面显示应与资源管理器一致，所以逐级到磁盘上查真实名字。
/// 查不到的层级原样保留（例如目录尚未创建时不报错）。
pub fn restore_path_casing(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy();
                // 盘符统一大写（与资源管理器一致）；UNC 等其他前缀原样保留。
                if text.len() == 2 && text.as_bytes()[1] == b':' {
                    out.push(format!("{}:", text[..1].to_ascii_uppercase()));
                } else {
                    out.push(prefix.as_os_str());
                }
            }
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(".."),
            Component::Normal(name) => {
                let parent = if out.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    out.as_path()
                };
                match actual_name(parent, name) {
                    Some(actual) => out.push(actual),
                    None => out.push(name),
                }
            }
        }
    }
    out
}

/// 在 `parent` 目录下查找与 `name` 忽略大小写相等的真实条目名。
fn actual_name(parent: &Path, name: &OsStr) -> Option<OsString> {
    let target = name.to_string_lossy();
    for entry in std::fs::read_dir(parent).ok()?.flatten() {
        let candidate = entry.file_name();
        if candidate.to_string_lossy().eq_ignore_ascii_case(&target) {
            return Some(candidate);
        }
    }
    None
}

/// 从注册表探测魔兽目录，找不到返回 None。
pub fn detect_warcraft() -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;

    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for (subkey, value_name) in CANDIDATES {
            let root = RegKey::predef(hive);
            let key = match root.open_subkey_with_flags(subkey, KEY_READ) {
                Ok(key) => key,
                Err(_) => continue,
            };
            let value: String = match key.get_value(value_name) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let path = PathBuf::from(value.trim().trim_end_matches('\\'));
            if is_warcraft_dir(&path) {
                return Some(restore_path_casing(&path));
            }
        }
    }

    // 常见安装位置兜底
    for path in [
        r"D:\Program Files (x86)\Warcraft III",
        r"C:\Program Files (x86)\Warcraft III",
        r"C:\Program Files\Warcraft III",
    ] {
        let p = PathBuf::from(path);
        if is_warcraft_dir(&p) {
            return Some(restore_path_casing(&p));
        }
    }

    None
}

/// 枚举所有盘符，在每个盘符的常见安装位置下查找 Warcraft III。
/// 找到包含 War3.exe / war3.mpq 的目录即返回。
pub fn scan_drives_for_warcraft() -> Option<PathBuf> {
    // winapi 0.3 的 GetLogicalDrives 位于 um::fileapi（需启用 fileapi feature）。
    extern "system" {
        fn GetLogicalDrives() -> u32;
    }

    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u32 {
        if mask & (1u32 << bit) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        for sub in [
            r"Program Files\Warcraft III",
            r"Program Files (x86)\Warcraft III",
            r"Warcraft III",
            r"Games\Warcraft III",
            r"War3",
        ] {
            let p = PathBuf::from(format!("{}:\\{}", letter, sub));
            if is_warcraft_dir(&p) {
                return Some(restore_path_casing(&p));
            }
        }
    }
    None
}

/// 检测魔兽是否正在运行。运行中禁止一切写操作。
pub fn is_game_running() -> bool {
    use std::mem::size_of;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::tlhelp32::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let targets = ["war3.exe", "warcraft iii.exe", "frozen throne.exe"];

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == (-1isize) as *mut _ {
            return false;
        }

        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        let mut running = false;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                if targets.contains(&name.as_str()) {
                    running = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }

        CloseHandle(snapshot);
        running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w3pm-detect-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn restores_actual_path_casing() {
        let base = temp_dir("case");
        let real = base.join("Warcraft III").join("Sub Dir");
        std::fs::create_dir_all(&real).unwrap();

        let lowered = base.join("warcraft iii").join("sub dir");
        assert_eq!(restore_path_casing(&lowered), real);

        // 盘符小写也应还原为大写
        let base_text = base.to_string_lossy().to_string();
        let lower_drive = format!("{}{}", base_text[..1].to_ascii_lowercase(), &base_text[1..]);
        assert_eq!(restore_path_casing(Path::new(&lower_drive)), base);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn keeps_missing_components_as_written() {
        let base = temp_dir("missing");
        std::fs::create_dir_all(base.join("Existing")).unwrap();

        let input = base.join("existing").join("NoSuch").join("file.asi");
        let expected = base.join("Existing").join("NoSuch").join("file.asi");
        assert_eq!(restore_path_casing(&input), expected);

        std::fs::remove_dir_all(&base).ok();
    }
}
