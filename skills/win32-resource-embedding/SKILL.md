---
name: win32-resource-embedding
description: Windows 资源文件嵌入、Win7 兼容性调试，以及使用 cua-driver 对 Win32/nwg 应用做连续界面回归验证（菜单、模态弹窗、最小化/还原、日志与配置联动）。适用于嵌入应用程序清单、排查 TaskDialogIndirect 等入口点缺失、资源编译链接链路、状态栏 owner-draw 兼容性，以及需要按序列真实操作 GUI 并校验结果的场景。
---

# Windows 资源嵌入与 Win7 兼容性调试技能

## 适用场景

- Rust 项目需嵌入应用程序清单启用 Common Controls v6
- 目标平台为 `i686-pc-windows-msvc` (Win7 SP1 x86)
- 使用 `TaskDialogIndirect` 等需要 Comctl32.dll v6 的 API
- `winres` crate 无法正确嵌入清单或生成的资源无法链接
- 遇到 "无法定位程序输入点" 运行时错误
- 需要真实操作 Win32/nwg 应用的菜单、模态对话框、最小化/还原按钮，并联动检查配置/日志（cua-driver 连续动作）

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

### 配套脚本

- `scripts/win32-ui-probe.ps1`：无需截图即可探测目标进程的可见窗口、`#32770` 弹窗数量、菜单项勾选状态（`GetMenuState` 的 `MF_CHECKED=0x8`）、`IsIconic` 最小化状态，以及等待弹窗数量/窗口状态达到期望值。典型用法：

```powershell
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action menu -Menu "选项(O)" -Item "自动嗅探插件"
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action dialogs
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action wait-dialog -ExpectCount 1 -TimeoutMs 3000
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\win32-ui-probe.ps1 -Action wait-iconic -ExpectIconic true -TimeoutMs 3000
```

进程默认按 `War3PluginManager` 查找，也可传 `-ProcessId`；输出为 ASCII 键值，避免控制台中文乱码干扰断言。

- `scripts/link-workspace-skill.ps1`：把本 skill 目录以相对路径目录符号链接同时挂载到 `.vscode\skills\win32-resource-embedding\` 和 `.opencode\skills\win32-resource-embedding\`（无符号链接权限时自动回退为 junction）。

## 工作区 Skill 与 IDE 集成（目录符号链接）

本项目的 skill 源文件保存在工作区根目录 `skills\win32-resource-embedding\`，VS Code 与 OpenCode 的 skill 目录各放一个目录符号链接指向它，避免维护两份文件，也避免硬链接在编辑器原子保存后断链：

- 源目录：`skills\win32-resource-embedding\`
- VS Code 发现目录：`.vscode\skills\win32-resource-embedding\` → `..\..\skills\win32-resource-embedding`
- OpenCode 发现目录：`.opencode\skills\win32-resource-embedding\` → `..\..\skills\win32-resource-embedding`（`SKILL.md` 所在目录名 `win32-resource-embedding` 即 skill ID）
- 两个链接均为相对路径目录符号链接；无符号链接权限时脚本自动回退为目录联接（junction，绝对路径）
- `.opencode/` 已在 `.gitignore` 中，其链接仅本地存在；工作区源目录 `skills\` 与 `.vscode` 链接可纳入版本库

创建、修复或验证两个链接：

```powershell
powershell -ExecutionPolicy Bypass -File skills\win32-resource-embedding\scripts\link-workspace-skill.ps1
```

优点：整个目录一次挂载，之后在 `SKILL.md`、`references\`、`scripts\` 下新增或修改文件都会自动对两个 IDE 可见，无需重新同步；编辑器的原子保存也不会断链。脚本可重复运行（只替换已有链接本身，不递归删除源目录，也不会覆盖真实目录），从源目录或任一链接路径调用都可定位到工作区根。

查看链接类型与目标：

```powershell
Get-Item .vscode\skills\win32-resource-embedding, .opencode\skills\win32-resource-embedding | Format-List FullName,LinkType,Target
```

前置条件：Windows 创建符号链接默认需要管理员权限或“开发者模式”。本仓库开发机已开启开发者模式，脚本以相对目标创建符号链接；若在其他机器上没有权限，脚本会自动退回不需要管理员权限的 junction，无需手动处理。

## 核心工作流

### 1. 诊断清单嵌入状态

```bash
# 检查资源目录是否存在
dumpbin.exe /HEADERS target/i686-pc-windows-msvc/release/YourApp.exe | findstr /i "resource"

# 期望输出：RVA [size] of Resource Directory 非零
# 实际问题：显示 0 [0] 表示资源未嵌入
```

### 2. 验证清单文件内容

```xml
<!-- assets/app.manifest 关键要素 -->
<dependency>
  <dependentAssembly>
    <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"/>
  </dependentAssembly>
</dependency>
<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
  <application>
    <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/> <!-- Win7 -->
    <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/> <!-- Win8 -->
    <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/> <!-- Win8.1 -->
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/> <!-- Win10/11 -->
  </application>
</compatibility>
```

### 3. 检查 winres 生成的资源文件

```bash
# 查看 build.rs 输出目录
ls target/i686-pc-windows-msvc/release/build/your-crate-*/out/

# 关键文件：resource.rc, resource.res, resource.lib
# 检查 resource.rc 中清单引用路径是否正确
```

### 4. 识别常见失败模式

| 症状 | 根因 | 解决方案 |
|------|------|----------|
| Resource Directory 为 0 | winres 未运行或资源未链接 | 手动控制资源编译链路 |
| RC1107 invalid usage | rc.exe 参数顺序错误 | `/fo output.res` 必须在输入文件之前 |
| cvtres.exe not found | 使用了不存在的 Windows Kits 路径 | 改用 Visual Studio 安装路径下的 cvtres.exe |
| LNK1561 入口点缺失 | 链接了 .res 而非 .obj | 使用 cvtres 转换后链接 .obj |
| 运行时 TaskDialogIndirect 入口点缺失 | 清单未生效，Comctl32 v6 未激活 | 确保清单正确嵌入且资源目录非空 |

## 标准修复方案：手动控制 build.rs

```rust
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.manifest");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("resource.rc");
    let res_path = out_dir.join("resource.res");
    let obj_path = out_dir.join("resource.obj");

    // 1. 生成 .rc 文件（包含版本信息 + 清单引用）
    let rc_content = format!(r#"..."#, manifest_path.to_str().unwrap().replace('\\', "\\\\"));
    std::fs::write(&rc_path, rc_content).expect("写入 .rc 失败");

    // 2. 使用 32 位 rc.exe 编译 .rc -> .res
    // 关键：/fo 必须在输入文件之前
    let rc_exe = r"D:\Windows Kits\10\bin\10.0.22621.0\x86\rc.exe";
    std::process::Command::new(rc_exe)
        .arg("/fo")
        .arg(res_path.to_str().unwrap())
        .arg(rc_path.to_str().unwrap())
        .status().expect("rc.exe 失败");

    // 3. 使用 cvtres.exe 将 .res -> .obj
    // 关键：输入文件必须在最后
    let cvtres_exe = r"D:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.39.33519\bin\Hostx86\x86\cvtres.exe";
    std::process::Command::new(cvtres_exe)
        .arg("/MACHINE:X86")
        .arg(format!("/OUT:{}", obj_path.display()))
        .arg(res_path.to_str().unwrap())
        .status().expect("cvtres.exe 失败");

    // 4. 直接链接 .obj 文件
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-arg={}", obj_path.display());
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=build.rs");
}
```

## 验证清单

```bash
# 1. 资源目录存在
dumpbin.exe /HEADERS target/i686-pc-windows-msvc/release/YourApp.exe | findstr "Resource Directory"
# 输出：83000 [ 920] RVA [size] of Resource Directory

# 2. .rsrc 节存在
dumpbin.exe /HEADERS target/i686-pc-windows-msvc/release/YourApp.exe | findstr ".rsrc"

# 3. 清单内容在 .rsrc 中可见
dumpbin.exe /SECTION:.rsrc /RAWDATA target/i686-pc-windows-msvc/release/YourApp.exe | findstr "Common-Controls"

# 4. 运行测试确认无入口点错误
cargo test --test your_integration_test
```

## 决策树

```
资源目录为 0？
├─ 是 → 检查 build.rs 是否运行 → 否 → 触发重新构建 (touch build.rs)
│                    ↓ 是
│           检查 resource.rc 生成 → 否 → 修复 build.rs 写入逻辑
│                    ↓ 是
│           检查 rc.exe 执行 → 失败 → 修正参数顺序 (/fo 在前)
│                    ↓ 成功
│           检查 cvtres.exe → 失败 → 改用 VS 路径下的 cvtres.exe
│                    ↓ 成功
│           检查链接指令 → 错误 → 改用 rustc-link-arg 指向 .obj
│                    ↓ 正确
└─ 否 → 验证清单内容 → 缺失 → 检查 resource.rc 中清单路径
                    ↓ 存在
           在 Win7 上运行测试 → 通过 → 完成
```

## 质量标准

- [ ] `dumpbin /HEADERS` 显示 Resource Directory 非零
- [ ] `.rsrc` 节存在于 PE 文件中
- [ ] 原始资源数据中包含 `Microsoft.Windows.Common-Controls` 版本 `6.0.0.0`
- [ ] `cargo test` 所有集成测试通过
- [ ] 在 Win7 SP1 x86 虚拟机/真机上运行无 "入口点缺失" 错误
- [ ] Release 构建产物仅更新主可执行文件，无测试二进制混入

## 常用工具路径（按环境调整）

```bash
# 32 位资源编译器
D:\Windows Kits\10\bin\10.0.22621.0\x86\rc.exe

# 32 位资源转对象转换器
D:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.39.33519\bin\Hostx86\x86\cvtres.exe

# 32 位链接器
D:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.39.33519\bin\Hostx86\x86\link.exe

# PE 分析工具
dumpbin.exe
```

## 相关技能建议

- `agent-customization` - 将此工作流固化为项目级指令
- `project-setup-info-local` - 新建 Windows Rust 项目时的脚手架参考

## 示例提示词

> "帮我检查为什么 Win7 上 TaskDialogIndirect 报入口点缺失"
> "winres 生成的资源无法链接，如何手动控制资源编译？"
> "i686-pc-windows-msvc 目标下如何正确嵌入应用程序清单？"
> "dumpbin 显示 Resource Directory 为 0，如何排查？"

---

## 附录：状态栏 Owner-Draw 超链接实现（Win7 兼容）

### 问题背景
- 需要在状态栏右侧显示蓝色下划线的作者超链接（`@Eliwii_Keeya v1.0.1`）
- 原方案使用 `SetWindowSubclass` + `DefSubclassProc` 实现 owner-draw
- 为 Win7 兼容性移除 `SetWindowSubclass` 后，作者栏变为普通黑色文本

### 解决方案：经典子类化 (`SetWindowLongPtrW` + `CallWindowProcW`)

```rust
// 1. 导入必要的 API
use winapi::um::winuser::{SetWindowLongPtrW, CallWindowProcW, GWLP_WNDPROC, WM_DRAWITEM};

// 2. 保存原始窗口过程
thread_local! {
    static ORIGINAL_STATUS_PROC: RefCell<Option<isize>> = RefCell::new(None);
}

// 3. 子类过程：仅拦截状态栏第 3 段的 WM_DRAWITEM
unsafe extern "system" fn status_subclass_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if msg == WM_DRAWITEM {
        let dis = &*(lparam as *const winapi::um::winuser::DRAWITEMSTRUCT);
        // 只处理状态栏第 3 段 (itemID == 2)
        if dis.CtlType == 0 && dis.CtlID == 0 && dis.itemID == 2 {
            draw_author_link(dis);
            return 1;
        }
    }
    // 转发给原始窗口过程
    ORIGINAL_STATUS_PROC.with(|c| {
        if let Some(old_proc) = *c.borrow() {
            let proc: unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> isize = 
                std::mem::transmute(old_proc);
            proc(hwnd, msg, wparam, lparam)
        } else { 0 }
    })
}

// 4. 安装子类化（状态栏创建后）
if let Some(status_hwnd) = ui.status_bar.handle.hwnd() {
    unsafe {
        let old_proc = SetWindowLongPtrW(
            status_hwnd,
            GWLP_WNDPROC,
            status_subclass_proc as i32,  // i686 下为 i32
        );
        ORIGINAL_STATUS_PROC.with(|c| *c.borrow_mut() = Some(old_proc as isize));
    }
}

// 5. 设置 owner-draw 文本
fn set_author_link(ui: &Ui, text: &str) {
    AUTHOR_LINK_TEXT.with(|c| *c.borrow_mut() = text.to_string());
    if let Some(hwnd) = ui.status_bar.handle.hwnd() {
        unsafe {
            SendMessageW(hwnd, SB_SETTEXTW, 2 | SBT_OWNERDRAW | SBT_NOBORDERS, 0);
        }
    }
}
```

### 关键点
- **先分段后设文本**：`set_status_parts` 必须在 `set_author_link` 之前调用，确保第 3 段已存在
- **仅拦截作者段**：通过 `dis.itemID == 2` 仅处理第 3 段，避免影响其他段
- **经典子类化兼容性**：`SetWindowLongPtrW` (GWLP_WNDPROC) 支持 Win2000+，Win7 完全兼容
- **i686 类型注意**：`SetWindowLongPtrW` 在 32 位下参数为 `i32` (LONG)

### API 对比澄清

| API | 最低支持 | 所需 DLL | 适用性 |
|-----|---------|---------|--------|
| `SetWindowSubclass` | Windows XP | Comctl32.dll 5.8+ | Win7 ✅ 支持 |
| `GetWindowSubclass` | Windows XP | Comctl32.dll 6.0+ (需清单) | 需清单 |
| `SetWindowLongPtrW` | Windows 2000 | User32.dll | Win7 ✅ 完全兼容 |

**结论**：`SetWindowSubclass` 在 Win7 上本身支持（最低 XP），之前的"不兼容"结论可能源于清单未正确嵌入导致 Comctl32 v6 未激活。经典子类化方案更通用、依赖更少。