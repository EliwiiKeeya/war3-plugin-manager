fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_manifest_file("assets/app.manifest");
    res.set("ProductName", "War3 Plugin Manager");
    res.set("FileDescription", "魔兽争霸 III 插件管理器");
    res.set("LegalCopyright", "GPL-3.0");
    res.set("ProductVersion", "1.0.0");
    res.set("FileVersion", "1.0.0");
    res.compile().expect("编译 Windows 资源失败");
}
