---
name: rust-workspace-coding
description: 适用于 war3-plugin-manager 工作区的 Rust 编码、构建、测试与提交约束。覆盖目标平台、代码风格、编译测试命令、提交边界与忽略产物。
---

# 工作区 Rust 编码技能

适用于 `war3-plugin-manager` 的 Rust 后端与 UI 代码修改。先遵守仓库 `AGENTS.md` 的低上下文、小步执行要求。

## 基本约束

- 目标平台固定为 `i686-pc-windows-msvc`，需兼顾 Win7 SP1 x86。
- **不修改 `build.rs`、`rust-toolchain.toml`、`.cargo/config.toml`**，除非用户明确要求。
- 代码注释使用中文；面向用户的解释、报错说明、提交信息使用中文。
- 代码、命令、文件路径、报错原文保持原样，不要翻译或音译。
- 只提交与当前任务相关的文件；工作区可能有其他会话的未提交改动，提交前必须检查 `git diff`，不得一并提交无关内容。
- `.plan/`、`.screenshots/`、`.security/`、`.sketch/`、`.trae/`、`.vscode/`、`.opencode/`、`node_modules/`、日志、截图、虚拟机脚本等本地/忽略产物不入库。
- 不推送远端，除非用户明确要求。

## 目录结构

```
src/
  main.rs        # 二进制入口，单实例守护、窗口激活
  lib.rs         # 库目标，暴露 pub 接口供集成测试
  ui.rs          # nwg GUI 主界面、菜单、心跳、拖放、状态栏
  watcher.rs     # 嗅探目录扫描、expand_root、sniff_name_matches
  fswatch.rs     # FindFirstChangeNotificationW 后台监听
  config.rs      # Config 结构、app_dir、默认值、读写 config.json
  dialogs.rs     # TaskDialogIndirect 弹窗（发现新插件、确认目录等）
  log.rs         # 操作日志缓冲与落盘
  scanner.rs     # 魔兽根目录插件扫描
  detect.rs      # 首次启动磁盘枚举 Warcraft III
test/
  sniff_integration.rs  # 集成测试（显式 [[test]] 声明）
test/st/         # ST 手工用例归档，非 Cargo 默认测试目录
```

## 编译与测试命令

### Release 构建（目标产物）

```powershell
cargo build --release --target i686-pc-windows-msvc
```

生产二进制：`target\i686-pc-windows-msvc\release\War3PluginManager.exe`

### 库单测与集成测试

```powershell
cargo test --target i686-pc-windows-msvc
```

集成测试位于 `test\sniff_integration.rs`，需通过 `[[test]]` 显式声明，不在默认 `tests/` 目录。

### 产物隔离验证

构建前后比较 `target\i686-pc-windows-msvc\release\` 目录的文件列表与修改时间，确认仅 `War3PluginManager.exe` 被更新，无测试相关二进制混入。**不写死文件大小**，仅确认文件存在且非空即可。

## 小步修改规范

1. 先用 `Grep` 定位符号（函数、常量、结构体），再用 `Read` 的 `offset` / `limit` 读取必要片段，**不要整文件读取**。
2. 每次只改一个控件或一组逻辑，随后立即编译验证。
3. 任务拆成小步：定位 → 最小修改 → 编译/测试 → 验证 → 提交；每步只保留必要输出。
4. 命令输出主动截断（如 `Select-Object -Last 20`），避免重复运行全量测试或打印大段 diff。

## 提交规范

- Commit 格式：`<type>(<scope>): <subject>`
- 英文祈使句、小写开头、subject ≤ 50 字符、无句号
- Body 用第一人称现在时说明动机与旧行为对比
- 提交前检查 `git status --short`，排除与当前任务无关的未提交改动

## 常见 lint 与警告处理

- `dead_code`：OLE 拖放（DoDragDrop/COM）、RichEdit 格式常量等为已禁用或预留功能，按需保留注释，不强行删除。
- `should have an upper case name`：COM GUID 常量（如 `IID_IUNKNOWN_VAL`）应使用全大写 `SCREAMING_SNAKE_CASE`。
- `std::mem::forget` with Copy：单实例守护中 `forget(h_mutex)` 为故意泄漏句柄，属无害警告，可忽略。
- 非必要不增加 `#[allow(...)]`，优先按 Rust 惯例命名修复。

## 关键文件说明

- `src/lib.rs`：暴露 `Config`、`FsWatcher`、`sniff_scan`、`Candidate` 等 pub 接口供集成测试调用，不依赖 `main.rs` 私有实现。
- `src/main.rs`：全局单实例互斥体 `War3PluginManager_SingleInstance_Mutex`，启动时检查并激活旧窗口。
- `src/ui.rs`：`AppState`、`poll()`（250ms 心跳）、`on_heartbeat()`、`review_pending_inner()`、`restart_watch()` 等。
- `src/config.rs`：`Config` 字段与默认值；`app_dir()` 取 `%APPDATA%\War3PluginManager`，可被测试子进程环境覆盖。
- `src/fswatch.rs`：后台线程 + `FindFirstChangeNotificationW` + `WaitForMultipleObjects` 非递归监听，仅置 `dirty` 标志。
- `src/watcher.rs`：`scan()` 仅扫 `watch_roots` 展开后的首层目录；`modified <= since` 过滤旧 mtime。

## Win7 兼容性提醒

- 所有 Win32 API 调用优先使用 `winapi`  crate 已有 feature（`winuser`、`winbase`、`fileapi`、`handleapi`、`winnt` 等），**不引入 `windows-sys`** 以避免 Win7 兼容问题。
- 路径分隔符使用 `\`，避免硬编码绝对盘符；环境变量 `%USERPROFILE%`、`%APPDATA%` 需在运行时展开。
- 窗口位置恢复需处理离屏修正（拔掉扩展屏重启后窗口不应找不到）。
