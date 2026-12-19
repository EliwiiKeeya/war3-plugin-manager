# Windows 资源嵌入与 Win7 兼容性参考

本文件是 `SKILL.md`「Win7 资源嵌入与兼容性」一节的完整参考，保留合并前的资源嵌入、验证工作流与状态栏 owner-draw 说明。

## 适用场景

- Rust 项目需嵌入应用程序清单启用 Common Controls v6
- 目标平台为 `i686-pc-windows-msvc`（Win7 SP1 x86）
- 使用 `TaskDialogIndirect` 等需要 Comctl32.dll v6 的 API
- `winres` crate 无法正确嵌入清单或生成的资源无法链接
- 遇到「无法定位程序输入点」运行时错误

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
| 运行时 `GetWindowSubclass` 入口点缺失，exe 无 `.rsrc` | 新增 `[lib]` 后 winres 的 `cargo:rustc-link-lib=dylib=resource` 只作用于 lib，bin 未链接资源 | `main.rs` 引用库目标传播链接指令，或经用户同意后给 bin 显式传资源链接参数 |

## 多目标（`[lib]` + bin）资源链接回归

### 现象与根因

`Cargo.toml` 同时存在 `[lib]` 和 bin 目标时，`build.rs` 中 winres 的 `cargo:rustc-link-lib=dylib=resource` 只作用于库目标。若 `main.rs` 仍用 `mod ...` 重复声明模块而不引用库目标，bin 的 rustc 命令只有 `-L native=<out>`、没有资源链接参数，链接出的 exe 就没有 `.rsrc` 节，应用清单和版本信息一起丢失。

缺少 Common-Controls v6 清单时进程加载 comctl32 v5，启动即报：

```text
无法定位程序输入点 GetWindowSubclass 于动态链接库 ...\War3PluginManager.exe 上
```

这是清单/资源未嵌入的问题，不是状态栏子类化 API 选择的问题。`native-windows-gui` 自身会静态导入 `GetWindowSubclass`、`SetWindowSubclass`、`DefSubclassProc`、`RemoveWindowSubclass`，改成 `SetWindowLongPtrW` 不会移除这些导入。

### 解决方式

1. 首选（不改 `build.rs`）：在 `src/main.rs` 引用库目标，让库目标携带的原生链接指令随 rlib 传播到二进制：

```rust
use war3_plugin_manager as _;
```

2. 仅在用户明确要求修改 `build.rs` 时，给 bin 显式传资源链接参数，例如：

```rust
println!("cargo:rustc-link-arg-bin=War3PluginManager={}", obj_path.display());
```

不要通过删除 `[lib]` 目标来绕过；`test/` 集成测试依赖库目标。

### 排查顺序

1. `dumpbin /HEADERS <exe>` 看 `.rsrc` 节与 Resource Directory；或 `mt.exe -inputresource:<exe>;#1 -out:manifest.xml` 提取清单。资源缺失时不要先改 Win32 API 或子类化方式。
2. `cargo build -v` 查看 bin 的 rustc 命令：只有 `-L native=...out` 而没有资源链接参数即可确认。
3. 撤销/revert 后若 `cargo build` 显示 fresh 但 exe 仍含旧 API 字符串，说明源码 mtime 早于构建缓存；更新源码 mtime 或 `cargo clean -p war3-plugin-manager -r` 后重建。
4. 用真实 release exe 启动验证主窗口出现，`cargo test` 通过不能替代启动验证。

### 开发边界

- 入口点缺失先修 manifest/资源嵌入，禁止用替换 Win32 API 或子类化方式绕过。
- 禁止删除 `[lib]` 目标来“修复”资源问题。
- 不修改 `build.rs`、`rust-toolchain.toml`、`.cargo/config.toml`，除非用户明确要求。
- 改动 `Cargo.toml` 目标结构后，必须重新验证 `.rsrc`、manifest 和启动。
- 构建修复与状态栏、嗅探等业务改动分属不同提交，禁止混在一起。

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
资源目录为 0 或 exe 无 .rsrc？
├─ 是 → 存在 [lib] 目标且 main.rs 未引用库目标？
│        ├─ 是 → main.rs 加 use war3_plugin_manager as _; 后重建并复验
│        └─ 否 → 进入构建链路排查：
│                build.rs 是否运行 → 否 → 触发重新构建 (touch build.rs)
│                ↓ 是
│                检查 resource.rc 生成 → 否 → 修复 build.rs 写入逻辑
│                ↓ 是
│                检查 rc.exe 执行 → 失败 → 修正参数顺序 (/fo 在前)
│                ↓ 成功
│                检查 cvtres.exe → 失败 → 改用 VS 路径下的 cvtres.exe
│                ↓ 成功
│                检查链接指令 → 错误 → 改用 rustc-link-arg / rustc-link-arg-bin 指向 .obj
│                ↓ 正确
└─ 否 → 验证清单内容 → 缺失 → 检查 resource.rc 中清单路径
                    ↓ 存在
           在 Win7 上运行测试 → 通过 → 完成
```

## 质量标准

- [ ] `dumpbin /HEADERS` 显示 Resource Directory 非零
- [ ] `.rsrc` 节存在于 PE 文件中
- [ ] 存在 `[lib]` 目标时，bin 已正确链接资源（`main.rs` 引用库目标或 bin 显式接收资源链接参数）
- [ ] 原始资源数据中包含 `Microsoft.Windows.Common-Controls` 版本 `6.0.0.0`
- [ ] `cargo test` 所有集成测试通过
- [ ] 在 Win7 SP1 x86 虚拟机/真机上运行无「入口点缺失」错误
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

## 示例提示词

> "帮我检查为什么 Win7 上 TaskDialogIndirect 报入口点缺失"
> "winres 生成的资源无法链接，如何手动控制资源编译？"
> "i686-pc-windows-msvc 目标下如何正确嵌入应用程序清单？"
> "dumpbin 显示 Resource Directory 为 0，如何排查？"

---

## 附录：状态栏 Owner-Draw 超链接实现（Win7 兼容）

### 问题背景

> 注意：出现「无法定位程序输入点 GetWindowSubclass」时，先按「多目标（`[lib]` + bin）资源链接回归」检查 exe 是否丢失 `.rsrc`/manifest；该错误与是否使用 `SetWindowSubclass` 无关，NWG 自身仍导入这些函数。

- 需要在状态栏右侧显示蓝色下划线的作者超链接（`@Eliwii_Keeya v1.0.1`）
- 原方案使用 `SetWindowSubclass` + `DefSubclassProc` 实现 owner-draw
- 为 Win7 兼容性移除 `SetWindowSubclass` 后，作者栏变为普通黑色文本

### 解决方案：经典子类化（`SetWindowLongPtrW` + `CallWindowProcW`）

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
- **经典子类化兼容性**：`SetWindowLongPtrW`（GWLP_WNDPROC）支持 Win2000+，Win7 完全兼容
- **i686 类型注意**：`SetWindowLongPtrW` 在 32 位下参数为 `i32`（LONG）

### API 对比澄清

| API | 最低支持 | 所需 DLL | 适用性 |
|-----|---------|---------|--------|
| `SetWindowSubclass` | Windows XP | Comctl32.dll 5.8+ | Win7 ✅ 支持 |
| `GetWindowSubclass` | Windows XP | Comctl32.dll 6.0+（需清单） | 需清单 |
| `SetWindowLongPtrW` | Windows 2000 | User32.dll | Win7 ✅ 完全兼容 |

**结论**：`SetWindowSubclass` 在 Win7 上本身支持（最低 XP），之前的「不兼容」结论可能源于清单未正确嵌入导致 Comctl32 v6 未激活。经典子类化方案更通用、依赖更少。
