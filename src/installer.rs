use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OnExists {
    Overwrite,
    KeepBoth,
    Skip,
}

pub fn is_plugin_file(path: &Path, sniff_names: &[String]) -> bool {
    // .disabled 是"已禁用"态后缀；path.extension() 对 "a.asi.disabled" 会返回
    // "disabled"，所以必须先手动去掉 .disabled（忽略大小写），再判断真实扩展名。
    let file_name = path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
    let lower = file_name.to_ascii_lowercase();
    let base = lower.strip_suffix(".disabled").unwrap_or(&lower);
    let ext = Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    sniff_names
        .iter()
        .any(|s| s.to_ascii_lowercase() == ext)
}

fn unique_target(root: &Path, file_name: &str) -> PathBuf {
    // 先识别 .disabled 后缀（忽略大小写），对主体部分做 (N) 递增，再拼回 .disabled，
    // 这样 "mod.asi.disabled" 才会生成 "mod (2).asi.disabled" 而不是 "mod.asi (2).disabled"。
    let lower = file_name.to_ascii_lowercase();
    let (main, suffix): (&str, &str) = if lower.ends_with(".disabled") {
        // .disabled 是 ASCII，按字节截掉末尾 9 个字符安全。
        (&file_name[..file_name.len() - ".disabled".len()], ".disabled")
    } else {
        (file_name, "")
    };
    let path = Path::new(main);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 2..10_000 {
        let name = if ext.is_empty() {
            format!("{} ({}){}", stem, i, suffix)
        } else {
            format!("{} ({}).{}{}", stem, i, ext, suffix)
        };
        let candidate = root.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    root.join(format!("{} (copy).{}{}", stem, ext, suffix))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// 计算目标文件名：disabled=true 且原名未以 .disabled 结尾时追加 .disabled 后缀。
fn target_file_name(src: &Path, disabled: bool) -> Result<String, String> {
    let name = src
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "文件名无效".to_string())?
        .to_string();
    // 已带 .disabled 的源文件（如重装已禁用插件）不再重复追加后缀，避免变成 .disabled.disabled。
    if disabled && !name.to_ascii_lowercase().ends_with(".disabled") {
        Ok(format!("{}.disabled", name))
    } else {
        Ok(name)
    }
}

/// 把源文件复制到魔兽根目录。成功返回目标路径。
pub fn install_file(
    src: &Path,
    root: &Path,
    on_exists: OnExists,
    sniff_names: &[String],
) -> Result<PathBuf, String> {
    // 阶段二 ui.rs 切换前保持旧签名与原行为（装为启用态）。
    install_file_to(src, root, on_exists, false, sniff_names)
}

/// 安装插件到 root。disabled=true 时目标文件名为 "<原名>.disabled"（即装为已禁用态）。
pub fn install_file_to(
    src: &Path,
    root: &Path,
    on_exists: OnExists,
    disabled: bool,
    sniff_names: &[String],
) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err(format!("不是文件：{}", src.display()));
    }
    if !is_plugin_file(src, sniff_names) {
        return Err(format!(
            "{} 不是插件文件（仅接受已配置的嗅探扩展名，当前为 {:?}）",
            src.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("该文件"),
            sniff_names
        ));
    }

    let file_name = target_file_name(src, disabled)?;

    let mut target = root.join(&file_name);

    if target.exists() {
        match on_exists {
            OnExists::Skip => return Err(format!("已跳过：{} 已存在", file_name)),
            OnExists::Overwrite => {
                std::fs::remove_file(&target)
                    .map_err(|e| format!("删除旧文件失败：{}", e))?;
            }
            OnExists::KeepBoth => {
                target = unique_target(root, &file_name);
            }
        }
    }

    if same_file(src, &target) {
        return Err(format!("{} 已经在魔兽目录中", file_name));
    }

    let source_size = std::fs::metadata(src)
        .map_err(|e| format!("读取源文件失败：{}", e))?
        .len();

    std::fs::copy(src, &target).map_err(|e| format!("复制失败：{}", e))?;

    let copied_size = std::fs::metadata(&target)
        .map_err(|e| format!("校验目标文件失败：{}", e))?
        .len();

    if copied_size != source_size {
        let _ = std::fs::remove_file(&target);
        return Err(format!(
            "复制后大小不一致（{} != {}），已删除目标文件",
            copied_size, source_size
        ));
    }

    Ok(target)
}

/// 把文件移入回收站（不是永久删除）。
pub fn recycle(path: &Path) -> Result<(), String> {
    use winapi::um::shellapi::{
        SHFileOperationW, SHFILEOPSTRUCTW, FOF_ALLOWUNDO, FOF_NOERRORUI, FOF_NOCONFIRMATION,
        FOF_SILENT, FO_DELETE,
    };

    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.push(0);
    from.push(0);

    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE as u32;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;

    let code = unsafe { SHFileOperationW(&mut op) };
    if code == 0 && op.fAnyOperationsAborted == 0 {
        Ok(())
    } else {
        Err(format!("移入回收站失败（代码 {}）", code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w3pm-inst-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &std::path::Path, bytes: &[u8]) {
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    fn sniff_ami() -> Vec<String> {
        vec!["asi".to_string(), "mix".to_string()]
    }

    #[test]
    fn installs_plugin_into_root() {
        let dir = temp_dir("copy");
        let src = dir.join("mod.asi");
        write(&src, b"hello plugin");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();

        let dest = install_file(&src, &root, OnExists::Overwrite, &sniff_ami()).unwrap();
        assert_eq!(dest, root.join("mod.asi"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello plugin");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_non_plugin_extension() {
        let dir = temp_dir("reject");
        let src = dir.join("readme.txt");
        write(&src, b"nope");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();

        let err = install_file(&src, &root, OnExists::Overwrite, &sniff_ami()).unwrap_err();
        assert!(err.contains("不是插件文件"), "unexpected error: {}", err);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keep_both_renames_when_target_exists() {
        let dir = temp_dir("keepboth");
        let src = dir.join("mod.asi");
        write(&src, b"new");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();
        write(&root.join("mod.asi"), b"old");

        let dest = install_file(&src, &root, OnExists::KeepBoth, &sniff_ami()).unwrap();
        assert_eq!(dest, root.join("mod (2).asi"));
        assert_eq!(std::fs::read(root.join("mod.asi")).unwrap(), b"old");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn overwrite_replaces_existing() {
        let dir = temp_dir("overwrite");
        let src = dir.join("mod.mix");
        write(&src, b"new-content");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();
        write(&root.join("mod.mix"), b"old");

        let dest = install_file(&src, &root, OnExists::Overwrite, &sniff_ami()).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-content");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn installs_as_disabled() {
        let dir = temp_dir("disabled");
        let src = dir.join("mod.asi");
        write(&src, b"disabled plugin");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();

        let dest = install_file_to(&src, &root, OnExists::Overwrite, true, &sniff_ami()).unwrap();
        assert_eq!(dest, root.join("mod.asi.disabled"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"disabled plugin");
        // 装为已禁用态不应留下启用态的 mod.asi。
        assert!(!root.join("mod.asi").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn is_plugin_file_recognizes_disabled() {
        assert!(is_plugin_file(Path::new("a.asi.disabled"), &sniff_ami()));
        assert!(!is_plugin_file(Path::new("a.txt.disabled"), &sniff_ami()));
        // 原行为不受影响。
        assert!(is_plugin_file(Path::new("a.asi"), &sniff_ami()));
        assert!(!is_plugin_file(Path::new("a.txt"), &sniff_ami()));
    }

    #[test]
    fn unique_target_for_disabled_name() {
        let dir = temp_dir("keepboth-disabled");
        let src = dir.join("mod.asi");
        write(&src, b"new");
        let root = dir.join("game");
        std::fs::create_dir_all(&root).unwrap();
        // 已存在同名的已禁用文件，KeepBoth 应生成 "mod (2).asi.disabled"。
        write(&root.join("mod.asi.disabled"), b"old");

        let dest = install_file_to(&src, &root, OnExists::KeepBoth, true, &sniff_ami()).unwrap();
        assert_eq!(dest, root.join("mod (2).asi.disabled"));
        assert_eq!(std::fs::read(root.join("mod.asi.disabled")).unwrap(), b"old");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");

        std::fs::remove_dir_all(&dir).ok();
    }
}
