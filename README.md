# War3 Plugin Manager

魔兽争霸 III 经典版（1.20e–1.27b）的插件启停管理器。

> 当前版本：**v1.0.0**。双列表管理 + 菜单栏 + 实时嗅探 + 通配符屏蔽 + 删除等功能已完成，等待 Win7 实机验收。

## 这是什么

经典版魔兽的插件（`.asi` / `.mix`）没有统一的开关。想启用就把文件放进游戏目录，想禁用就删掉或改名。文件一多就记不清哪个开了、哪个没开，手动改名还容易改错。

这个工具把这件事变成两个列表：**已启用**和**已禁用**。选中、点一下，就完成了。

## 使用

1. 启动 `War3PluginManager.exe`。程序会先从注册表和常见位置探测魔兽目录；仍找不到时扫描各盘符并询问，也可用「文件 → 选择目录...」手动指定。
2. 列表里出现插件后：
   - 选中后点右侧「禁用」/「启用」，或直接双击列表项
   - 按住 `Ctrl` 可多选批量操作；右键菜单有同样功能
   - 不再需要的插件可按 `Delete` 或 `Shift+Delete`，也可从右键菜单 / 编辑菜单删除
   - 不想看到某类插件时，在「屏蔽管理...」中添加文件名或通配符规则
3. 安装新插件：
   - 从资源管理器直接拖进窗口（`.disabled` 结尾会装为禁用态）
   - 或点已启用列表右侧的「添加文件...」
   - 或 `Ctrl+V` 粘贴剪贴板里的文件
   - 程序实时嗅探下载目录，文件写入稳定后自动弹窗询问；也可用「工具 → 嗅探插件」手动扫描
4. 误操作了用「编辑 → 撤销」或 `Ctrl+Z`；想看历史点「工具 → 打开日志」。
5. 「工具」菜单可查看嗅探文件夹 / 文件名；「选项」菜单可重新开启嗅探询问、设置是否把 `.dll` 当插件管理（名单较多时在配置文件 config.json 中编辑）。

## 系统要求

- Windows 7 SP1 及以上（32 / 64 位）
- 无需安装任何运行库（静态 CRT）
- 目标架构 `i686-pc-windows-msvc`，32 位程序可在 64 位系统运行

## 从源码构建

需要 Rust 工具链。项目已通过 `rust-toolchain.toml` 固定版本：

```powershell
cargo build --release
```

产物位于 `target/i686-pc-windows-msvc/release/War3PluginManager.exe`。

运行测试：

```powershell
cargo test
```

首次安装 1.77.2 时若使用国内镜像且拉取失败，可临时切换官方源：

```powershell
$env:RUSTUP_DIST_SERVER = 'https://static.rust-lang.org'
rustup toolchain install 1.77.2 --profile minimal
rustup target add i686-pc-windows-msvc --toolchain 1.77.2
```

## 许可证

GPL-3.0。见 [LICENSE](LICENSE)。
