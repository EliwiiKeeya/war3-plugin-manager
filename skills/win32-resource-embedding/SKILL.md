---
name: war3-nwg-ui-verify
description: Embed Win32 resources and verify this Rust/nwg UI on Windows 11 and Win7 VM. Use for layout, fonts/DPI, menus, Win7 compatibility, cua-driver sequences, VirtualBox deploys and release builds. Do not use for unrelated backend-only changes.
---

# War3 nwg UI 构建、资源嵌入与验证

适用于 `war3-plugin-manager` 的界面修改、Win32 资源嵌入、主机调试、Win7 虚拟机验收和发布构建。先遵守仓库 `AGENTS.md` 的低上下文、小步执行要求。

## 基本约束

- 目标三元组固定为 `i686-pc-windows-msvc`，需兼容 Win7 SP1 x86。
- 不修改 `build.rs`、`rust-toolchain.toml`、`.cargo/config.toml`，除非用户明确要求。
- 注释和汇报使用中文；只提交当前任务相关文件。
- 工作区可能有其他会话改动；提交前检查 `git diff` 与 `git status`，不要顺带提交 `.plan/`、`.security/`、`.opencode/`、`.trae/`、`node_modules/`、日志、截图或虚拟机脚本。
- 不推送远端，除非用户明确要求。

## 小步修改与编译

1. 先用 `Grep` 定位 `src/ui.rs` 中的结构、构建函数、`apply_layout`、事件匹配和刷新函数，再局部 `Read`，不要整文件读取。
2. 每次只改一个控件或一组布局逻辑，随后立即编译。
3. 测试命令：

```powershell
cargo test --target i686-pc-windows-msvc
```

4. 发布命令：

```powershell
cargo build --release --target i686-pc-windows-msvc
```

5. 若 exe 被运行中的实例占用，先停止本项目进程，再构建。不要结束无关进程。
6. PowerShell 5 不支持 `&&`；需要条件执行时分开命令或检查 `$LASTEXITCODE`。原生命令的 stderr 可能被包装成 `NativeCommandError`，以最终 `Finished` 和退出码判断。

## nwg 1.0.13 已知差异

- `StatusBar` 没有 `size()`。高度用 `GetWindowRect` 读取；`SB_SETPARTS` 直接分段，`SB_GETRECT` 或文字测量可用于布局。
- ListView 列和项使用 `nwg::InsertListViewColumn`、`nwg::InsertListViewItem`；扩展样式是 `ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT | nwg::ListViewExFlags::GRID)`，不是 `ListViewExStyle`。
- 该版本没有可用的 `ListView::edit_label`，也没有 `OnListViewLabelEdited`。需要原地编辑时，用覆盖在 ListView 行上的 `TextInput`，通过 `LVM_GETITEMRECT`、`LVM_ENSUREVISIBLE` 定位；回车提交、Esc 取消、失焦或点击列表时提交。
- `ListView::set_column_width` 的宽度参数是 `isize`，注意显式转换。
- 修改全局字体后，ListView 及其 Header 仍可能使用默认字体，需要显式发送 `WM_SETFONT`。
- 中文字体使用宋体，字号通过 `scale_for_dpi` 按系统 DPI 换算；状态栏可单独小一号，高度也应随 DPI 缩放。
- 按钮保持 Windows 原生样式，不要默认加 `BS_FLAT` 或关闭主题，除非用户再次明确要求。

## 主机界面验证

1. 后台启动，避免 Shell 结束时回收 GUI 进程：

```powershell
& "target\i686-pc-windows-msvc\debug\War3PluginManager.exe"
```

启动命令使用 `run_in_background: true`。
2. 使用 `cua-driver` 或探测脚本检查窗口；调用前先读取对应工具描述。常用流程是 `list_windows` 找 PID/window_id，再 `get_window_state` 截图，必要时 `run_steps` 点击。
3. 验证默认窗口、缩小到下限、最大化/还原三种状态；检查中文是否截断、状态栏三段是否完整、日志和列表是否重叠。
4. 测试实际交互，而不只看启动画面：按钮、菜单、双击、原地编辑、回车/Esc、清除日志和窗口缩放。
5. 验证结束后停止本次启动的测试进程。

## cua-driver 连续交互（Win32 GUI 回归）

### 工具约定

- Code Mode 的 `execute` 中通过 `tools["cua-driver"].xxx` 调用。一次 `execute` 可按顺序 `await` 多个动作（启动 → 取快照 → 点菜单 → 取新快照 → 点按钮），减少往返。
- `execute` 沙箱里没有 `setTimeout`、文件系统或 `tools.shell`。需要等待或读写文件时，退出 `execute`，用独立 shell 工具的 `Start-Sleep` / `Get-Content` / `Test-Path` 分步验证。
- 有因果关系的动作必须严格串行 `await`：点击菜单/按钮 → 等待 UI 生效 → 重新 `get_window_state`。不要把“点击切换配置”和“shell 读取 config”放进并列调用，否则会读到旧值。
- 每次 `get_window_state` 都会产生新的 `snapshot_id`；元素 token 必须写成 `<最新 snap>:<序号>`。菜单、弹窗、日志变化后都要重新取快照。
- 仅当调用互不依赖且只读时才并行；点击后立刻要用的状态读取必须放到点击完成之后。

### 标准动作序列

1. **启动与基线**：先停旧进程释放 exe（重建时否则报 os error 5）→ `launch_app` → `get_window_state` → 记录 `pid/window_id`、列表计数、状态栏、日志面板与关键按钮（如「最小化」）。
2. **菜单序列**：`bring_to_front({pid, window_id})` → `get_window_state` → 匹配 `MenuItem "工具\(T\)"` 的 token → `click({pid, window_id, element_token})` → 重新 `get_window_state` → 匹配子项 `MenuItem "嗅探插件"` → `click` → 再取快照确认弹出了 `Window "发现新插件"` 及其正文路径。
3. **模态框处理**：匹配 `Button "是(Y)"` / `Button "否(N)"` 的 token → `click` → 用 shell 等待 600–1500ms → 读日志尾部、配置字段与文件存在性，并再次 `get_window_state` 检查列表计数和状态栏文案。
4. **最小化/还原**：点击 `Button "最小化"` → shell 用 `IsIconic` 或探测脚本确认已最小化 → `bring_to_front({pid, window_id})` 还原（返回 `restored`）→ 重新 `get_window_state` 校验状态栏与作者链接。最小化时不要对元素 `click`（会返回 `refused (window_minimized)`）。
5. **结束清理**：停进程 → 删除测试文件（下载目录 + 魔兽目录）→ 清理/恢复 `config.json` 开关与测试产生的忽略项 → 重新启动 → 快照确认列表、状态栏、菜单勾选恢复。

可复制的完整 JS 片段、真实菜单/弹窗/最小化示例见 `references/cua-driver-sequences.md`。

### 反模式与踩坑对照

| 现象/错误 | 原因 | 正确做法 |
|---|---|---|
| `ExpandCollapse.Expand failed: 0x80131509` | 对 nwg 菜单项用了 `action:"expand"` | 直接 `click(element_token)` 触发 UIA Invoke |
| 菜单点击后没有子项或事件不生效 | 未置前/用坐标或 PostMessage 点菜单栏；或并行读取了旧快照 | 先 `bring_to_front` 再取快照点 `MenuItem`；每次操作后重新取快照 |
| 同一文件弹两遍询问框 | 模态框消息循环里定时器重入，手动/自动路径叠加弹窗 | 用 `scripts/win32-ui-probe.ps1 -Action dialogs` 统计 `#32770` 窗口数应为 1；同时检查应用侧重入锁 |
| 点击最小化窗口的按钮被拒绝 `window_minimized` | Win32 把最小化窗口放在屏外哨兵坐标 | `bring_to_front` 恢复后再重新快照点击 |
| `failed to remove ... War3PluginManager.exe ... os error 5` | 旧实例仍占用 release exe | 构建前执行 `Stop-Process -Name War3PluginManager -Force` |
| 并行点击和 `Get-Content config.json` 得到旧值 | 工具调用并行执行，读取先于点击落盘 | 先点击并等待落盘，再单独 shell 读取/等待 |
| `Unknown tool 'shell'. Did you mean ...` | 在 `execute` Code Mode 里访问了 `tools.shell` | shell 是独立工具；Code Mode 里只用 `tools["cua-driver"]` 等目录中列出的工具 |
| PowerShell 管道返回 `Exit code: 1` 但输出有 `Finished` / `test result: ok` | 过滤管道常见退出码 | 以 `Finished`、`test result: ok` 为准，同时核对真实错误文本 |

### 配套探测脚本

`scripts/win32-ui-probe.ps1`：无需截图即可探测目标进程的可见窗口、`#32770` 弹窗数量、菜单项勾选状态（`GetMenuState` 的 `MF_CHECKED=0x8`）、`IsIconic` 最小化状态，以及等待弹窗数量/窗口状态达到期望值。

```powershell
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action menu -Menu "选项(O)" -Item "自动嗅探插件"
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action dialogs
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action wait-dialog -ExpectCount 1 -TimeoutMs 3000
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action wait-iconic -ExpectIconic true -TimeoutMs 3000
```

进程默认按 `War3PluginManager` 查找，也可传 `-ProcessId`；输出为 ASCII 键值，避免控制台中文乱码干扰断言。

## Win7 资源嵌入与兼容性

### 典型症状与根因

- 需要嵌入应用程序清单启用 Common Controls v6（`TaskDialogIndirect` 等 API 的前置条件）。
- `winres` crate 无法正确嵌入清单或生成的资源无法链接。
- 运行时出现「无法定位程序输入点」错误。
- `dumpbin /HEADERS` 显示 `Resource Directory` 为 `0 [0]`。

常见失败模式：

| 症状 | 根因 | 解决方案 |
|------|------|----------|
| Resource Directory 为 0 | winres 未运行或资源未链接 | 手动控制资源编译链路 |
| RC1107 invalid usage | rc.exe 参数顺序错误 | `/fo output.res` 必须在输入文件之前 |
| cvtres.exe not found | 使用了不存在的 Windows Kits 路径 | 改用 Visual Studio 安装路径下的 cvtres.exe |
| LNK1561 入口点缺失 | 链接了 .res 而非 .obj | 使用 cvtres 转换后链接 .obj |
| 运行时 TaskDialogIndirect 入口点缺失 | 清单未生效，Comctl32 v6 未激活 | 确保清单正确嵌入且资源目录非空 |
| 运行时 `GetWindowSubclass` 入口点缺失，exe 无 `.rsrc` | 新增 `[lib]` 后 winres 的 `cargo:rustc-link-lib=dylib=resource` 只作用于 lib，bin 未链接资源 | 让 `main.rs` 引用库目标（`use war3_plugin_manager as _;`），或经用户同意后给 bin 显式传资源链接参数 |

### 核心修复链路

手动控制 `build.rs` 时的关键点（完整模板见 `references/win32-resource-embedding.md`）：

1. 生成 `.rc`（包含版本信息与 `assets/app.manifest` 引用）。
2. 32 位 `rc.exe`：`/fo resource.res resource.rc`（`/fo` 在前）。
3. `cvtres.exe /MACHINE:X86 /OUT:resource.obj resource.res`（输入文件在最后）。
4. `println!("cargo:rustc-link-arg={}", obj_path.display())`，不要直接链接 `.res`。
5. 增加 `cargo:rerun-if-changed=assets/app.manifest` 与 `build.rs`。

`assets/app.manifest` 必须包含 Common-Controls `6.0.0.0` 依赖及 Win7–Win11 的 `supportedOS` 声明。

### 验证清单

```powershell
dumpbin.exe /HEADERS target/i686-pc-windows-msvc/release/YourApp.exe | findstr "Resource Directory"
dumpbin.exe /HEADERS target/i686-pc-windows-msvc/release/YourApp.exe | findstr ".rsrc"
dumpbin.exe /SECTION:.rsrc /RAWDATA target/i686-pc-windows-msvc/release/YourApp.exe | findstr "Common-Controls"
cargo test --target i686-pc-windows-msvc
```

- `Resource Directory` 非零且 `.rsrc` 存在；
- 原始资源数据中出现 `Microsoft.Windows.Common-Controls` 版本 `6.0.0.0`；
- Win7 SP1 x86 虚拟机/真机运行无入口点缺失；
- release 产物仅更新主可执行文件，无测试二进制混入。

### 状态栏 owner-draw 超链接（Win7 兼容）

- `SetWindowSubclass` 最低支持 Windows XP，Win7 本身支持；若曾判定不兼容，优先检查清单是否成功嵌入并激活 Comctl32 v6。
- 需要少依赖时用经典子类化 `SetWindowLongPtrW(GWLP_WNDPROC)` + `CallWindowProcW`，仅拦截状态栏作者段 `WM_DRAWITEM`（`dis.itemID == 2`）。
- i686 下 `SetWindowLongPtrW` 的窗口过程参数为 `i32`；先调用 `SB_SETPARTS` 分段，再用 `SBT_OWNERDRAW` 设置文本。

完整代码示例与决策树见 `references/win32-resource-embedding.md`。

### 多目标（`[lib]` + bin）资源链接回归

新增 `[lib]` 目标后，`build.rs` 中 winres 输出的 `cargo:rustc-link-lib=dylib=resource` 只作用到库目标；若 `main.rs` 仍用 `mod ...` 重复声明模块、没有真正引用库目标，bin 的 rustc 命令只有 `-L native=<out>` 而缺少 `-l dylib=resource`，release exe 会丢失 `.rsrc`（连同应用清单与版本信息）。

典型症状：exe 启动失败，提示「无法定位程序输入点 GetWindowSubclass 于动态链接库 ...War3PluginManager.exe 上」。**这不是状态栏子类化写法导致的**：`native-windows-gui` 自身会静态导入 `GetWindowSubclass`、`SetWindowSubclass`、`DefSubclassProc`、`RemoveWindowSubclass`；缺少 Common-Controls v6 清单时会加载 comctl32 v5，把 `SetWindowSubclass` 换成 `SetWindowLongPtrW` 并不能消除这些导入。

解决方式（按优先级）：

1. 保留 `[lib]` 与 `build.rs` 不动：在 `src/main.rs` 中引用库目标（`use war3_plugin_manager as _;`），让库目标携带的原生资源链接指令随 rlib 传播到二进制。
2. 仅在用户明确要求修改 `build.rs` 时，才改为给 bin 单独传资源链接参数（例如 `cargo:rustc-link-arg-bin=War3PluginManager=<out>/resource.obj`），不要删除 `[lib]` 目标。

排查步骤：

1. 先查资源而不是 API：`dumpbin /HEADERS <exe>` 确认 `.rsrc` 节和 Resource Directory 非零，或用 `mt.exe -inputresource:<exe>;#1 -out:manifest.xml` 提取清单；资源缺失时不要先怀疑子类化或 Win7 兼容。
2. `cargo build -v` 检查 bin 的链接参数：只有 `-L native=...out`、没有资源链接参数就是本问题。
3. 若 exe 内容与源码不一致（撤销/revert 后 `cargo build` 显示 fresh，但 exe 仍含旧 API 字符串），先更新源码 mtime 或 `cargo clean -p war3-plugin-manager -r` 强制重建，再复测。
4. `cargo test` 通过不能替代 release exe 启动验证：必须启动真实 exe 并确认主窗口出现。

### 开发边界（构建与资源问题）

- 入口点缺失先修 manifest/资源嵌入，禁止用替换 Win32 API 或子类化方式绕过。
- 禁止删除 `[lib]` 目标来“修复”资源问题（`test/` 集成测试依赖库目标）。
- 不修改 `build.rs`、`rust-toolchain.toml`、`.cargo/config.toml`，除非用户明确要求。
- 改动 `Cargo.toml` 目标结构（新增/删除 lib 或 bin）后，必须重新验证 `.rsrc`、manifest 和启动。
- 禁止把资源/构建修复与状态栏、嗅探等业务改动混在同一个提交；按任务边界拆分提交。

## Win7 VirtualBox 验证

- VM 名称通常为 `Win7-default`，VBoxManage 位于 `D:\Program Files\VirtualBox\VBoxManage.exe`；先用 `list vms` / `showvminfo` 确认运行状态。
- 共享目录：主机 `.plan\vmshare` 对应客户机 `\\vboxsvr\w3pm`。该目录属于临时测试产物，不得提交。
- 构建后复制：

```powershell
Copy-Item "target\i686-pc-windows-msvc\release\War3PluginManager.exe" ".plan\vmshare\War3PluginManager.exe" -Force
```

- 客户机已有 `update-app.bat` 时，在已聚焦的 cmd 控制台执行 `\\vboxsvr\w3pm\update-app.bat`。它会结束旧实例、复制 exe 并重启。
- 键盘输入前必须确认前台窗口。若应用在前台，输入会进入应用而不是控制台；先点击控制台或任务栏，再用 `VBoxManage controlvm ... keyboardputstring` 和回车扫描码。
- CUA 截图坐标与 VirtualBox 客户机坐标可能存在边框偏移。旧环境曾约为“客户机 y + 78 = CUA y”，但每次应通过当前截图和窗口位置重新校准，不要把旧偏移当常量。
- VM 中重点验证 Win7 原生控件外观、中文宋体、弹窗置顶、文件操作和最新布局；不要随意删除测试目录之外的数据。

## 配套文件

- `scripts/win32-ui-probe.ps1`：窗口、弹窗数量、菜单勾选和最小化状态探测。
- `references/cua-driver-sequences.md`：cua-driver 连续动作 JS 片段、菜单/弹窗/最小化回归序列与清理脚本。
- `references/win32-resource-embedding.md`：资源嵌入完整修复模板、验证工作流、决策树与状态栏 owner-draw 附录。

本技能的真实源目录为 `skills\win32-resource-embedding\`，随项目 Git 跟踪；`.trae\skills\war3-nwg-ui-verify\`、`.vscode\skills\win32-resource-embedding\` 和 `.opencode\skills\win32-resource-embedding\` 均以符号链接指向该目录。

## 收尾

- 如用户要求提交，只暂存明确属于本任务的源码和清单文件；提交信息使用中文或仓库既有风格。
- 提交后用 `git --no-pager log -1 --oneline` 与 `git status --short` 确认；不要 push。
- 汇报实现要点、实际验证过的系统与交互、测试结果、release 构建结果和提交哈希；未实测的项目明确说明。
