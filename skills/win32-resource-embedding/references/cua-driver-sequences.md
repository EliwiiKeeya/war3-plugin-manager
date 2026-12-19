# cua-driver 连续交互动作序列（Win32 GUI 回归）

本文件是 `SKILL.md`「cua-driver 连续交互」一节的可复制参考。示例来自魔兽插件管理器的实际回归流程，路径和 `pid` / `window_id` 需按当前运行实例替换。

## 1. 职责划分与核心约定

| 事务 | 使用工具 | 说明 |
|---|---|---|
| 真实点击、菜单、模态框、最小化/还原 | `execute` 中的 `tools["cua-driver"]` | 只做 UI 动作与 UIA 快照读取 |
| 等待落盘、读写配置/日志、删建测试文件 | 独立 shell 工具（PowerShell） | `Start-Sleep`、`Get-Content`、`Test-Path`、`Remove-Item` |
| 弹窗数量、菜单勾选、最小化状态断言 | shell 调用 `scripts/win32-ui-probe.ps1` | 不依赖截图，输出 ASCII 键值，适合退出码断言 |

必须遵守的顺序规则：

1. `.NET` / PowerShell 的同步阻塞调用与工具调用都是按 `await` 完成顺序执行；因果关系严格的“点击 → 等待 → 读取”要分步放到不同工具调用中，不能并行。并行点击和读取 `config.json` 会读到旧值。
2. `execute` 里没有 `setTimeout`、文件系统、`tools.shell`。它每次调用都是独立 JS 程序，不保留上次的变量；`pid`、`window_id` 直接在每次调用里重新写或从 `launch_app` 结果取。
3. 每次 `get_window_state` 都返回新的 `snapshot_id`（如 `s0000005a`），元素 token 必须拼成 `<最新 snapshot_id>:<行号>`，例如 `s0000005a:4`。菜单展开、弹窗出现/消失、点击后都要重新取快照。
4. `click` 返回 `effect:"unverifiable"` 只表示 UIA invoke 已被调用，不保证应用事件已经处理。用下一次快照、probe 或 shell 读取配置/日志来确认结果。
5. 工具名只用目录中真实存在的 `tools["cua-driver"].xxx`；在 `execute` 内写 `tools.shell` 会报 `Unknown tool 'shell'`。

## 2. 启动应用并读取基线

在 shell 中先确认旧实例已退出（重建 release 时尤其必要，否则会报 `os error 5`）：

```powershell
Get-Process War3PluginManager -ErrorAction SilentlyContinue | Stop-Process -Force
```

然后在 `execute` 中启动并抓基线：

```js
const cua = tools["cua-driver"];
const exe = "E:\\Work\\Dev\\war3-plugin-manager\\target\\i686-pc-windows-msvc\\release\\War3PluginManager.exe";
const r = await cua.launch_app({ path: exe });
const pid = r.pid;
const wid = r.windows[0].window_id;
console.log("pid=" + pid + " wid=" + wid);

const s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
console.log("snap=" + s.snapshot_id);
const keep = ["已启用（", "已禁用（", "就绪", "已加载", "WarcraftHelperLoader", "SD_1.27A"];
console.log(s.tree_markdown.split("\n").filter(l => keep.some(k => l.includes(k))).join("\n"));
```

要点：

- `window_id` 与探测脚本输出的 `main_window`（HWND）数值一致，可直接互相对照。
- 最小化状态下窗口可能位于屏幕外（快照 bounds 的 `x` 为负数），这是 Win32 最小化窗口的哨兵坐标，不代表异常。
- 启动后先看基线列表数量、状态栏和日志面板，后续才有对照依据。

## 3. 连续菜单序列：`工具(T) → 嗅探插件`

把 `bring_to_front`、多次快照、两次点击串在同一个 `execute` 中：

```js
const cua = tools["cua-driver"];
const pid = 57156;   // 替换为当前进程
const wid = 2556740; // 替换为当前 window_id

await cua.bring_to_front({ pid, window_id: wid });
let s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });

let m = s.tree_markdown.match(/\[(\d+)\] MenuItem "工具\(T\)"/);
if (!m) throw new Error("找不到 工具(T) 菜单");
await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });

s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250, query: "嗅探" });
m = s.tree_markdown.match(/\[(\d+)\] MenuItem "嗅探插件"/);
if (!m) throw new Error("找不到 嗅探插件 菜单项");
await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });

s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
const hit = s.tree_markdown.split("\n").filter(l =>
  l.includes('Window "发现新插件"') ||
  l.includes("ST010_") ||
  l.includes('Button "是(Y)"') ||
  l.includes('Button "否(N)"')
);
console.log(hit.join("\n"));
```

要点：

- 中文括号在正则里要转义：`MenuItem "工具\(T\)"`；路径作为普通字符串匹配时注意反斜杠转义。
- 不要对 nwg 菜单项调用 `action:"expand"`，会得到 `ExpandCollapse.Expand failed: 0x80131509`；直接 `click(element_token)` 触发 UIA Invoke。
- 菜单展开后，UIA 树可能同时出现 `Menu "选项(O)"` 和 `Window "选项(O)"` 两份节点；用匹配 `MenuItem "..."` 的第一个 token 点击通常有效。
- 子菜单文本来自应用本身（本应用为 `嗅探插件`、`自动嗅探插件`），变更文案时同步更新匹配字符串。

## 4. 处理模态弹窗（同一文件只应弹一次）

确认弹窗正文是目标文件：

```js
const cua = tools["cua-driver"];
const pid = 57156;
const wid = 2556740;

const s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
if (!s.tree_markdown.includes('Window "发现新插件"') ||
    !s.tree_markdown.includes("ST010_ignore.asi")) {
  throw new Error("当前弹窗不是预期的 ST010_ignore.asi");
}
const m = s.tree_markdown.match(/\[(\d+)\] Button "是\(Y\)"/);
if (!m) throw new Error("找不到 是(Y) 按钮");
const r = await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });
console.log(JSON.stringify(r).slice(0, 200));
```

点击后退出 `execute`，在 shell 里等待并联动检查：

```powershell
Start-Sleep -Milliseconds 800
Get-Content "$env:APPDATA\War3PluginManager\operations.log" -Encoding UTF8 -Tail 3
$cfg = Get-Content "$env:APPDATA\War3PluginManager\config.json" -Raw -Encoding UTF8 | ConvertFrom-Json
"auto_sniff=$($cfg.auto_sniff) ask_on_sniff=$($cfg.ask_on_sniff) ignored_count=$(@($cfg.ignored_sources).Count)"
"installed=" + (Test-Path "D:\Program Files (x86)\Warcraft III\ST010_ignore.asi")
```

“否(N)”的分支只需把正则改为 `Button "否\(N\)"`。点击前建议把 `否(N)` / `是(Y)` 与目标文件名放在同一个条件里，避免在错误弹窗上误点。

### 验证没有叠加第二个询问框

模态框打开期间，`execute` 只负责等待结束后取最新快照；数量断言交给探测脚本：

```powershell
$probe = "skills\win32-resource-embedding\scripts\win32-ui-probe.ps1"
powershell -NoProfile -ExecutionPolicy Bypass -File $probe -Action dialogs
# 期望看到：dialog_count=1
powershell -NoProfile -ExecutionPolicy Bypass -File $probe -Action wait-dialog -ExpectCount 1 -TimeoutMs 3000
# 期望看到：wait_result=ok
```

如果同一个文件出现两个询问框或 `dialog_count > 1`，检查应用侧手动/自动嗅探路径是否共用同一重入锁，而不是增加延时掩盖问题。

## 5. 选项开关与配置联动

菜单切换必须与配置验证分开调用。`execute` 中取消/勾选：

```js
const cua = tools["cua-driver"];
const pid = 57156;
const wid = 2556740;

await cua.bring_to_front({ pid, window_id: wid });
let s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
let m = s.tree_markdown.match(/\[(\d+)\] MenuItem "选项\(O\)"/);
if (!m) throw new Error("找不到 选项(O) 菜单");
await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });

s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
m = s.tree_markdown.match(/\[(\d+)\] MenuItem "自动嗅探插件"/);
if (!m) throw new Error("找不到 自动嗅探插件 菜单项");
await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });
```

对应的 shell 验证（下一次工具调用）：

```powershell
Start-Sleep -Milliseconds 700
$probe = "skills\win32-resource-embedding\scripts\win32-ui-probe.ps1"
powershell -NoProfile -ExecutionPolicy Bypass -File $probe -Action menu -Menu "选项(O)" -Item "自动嗅探插件"
$cfg = Get-Content "$env:APPDATA\War3PluginManager\config.json" -Raw -Encoding UTF8 | ConvertFrom-Json
"auto_sniff=$($cfg.auto_sniff) ask_on_sniff=$($cfg.ask_on_sniff)"
Get-Content "$env:APPDATA\War3PluginManager\operations.log" -Encoding UTF8 -Tail 1
```

探测脚本中 `GetMenuState(..., MF_BYPOSITION)` 的 `MF_CHECKED=0x8` 映射为 `item_checked=True/False`，`GetMenuItemID` 映射为 `item_id`（如 `10015`）。若菜单是自绘而非原生 `HMENU`，`menu_found=False` 时改用 UIA 快照检查勾选状态。

## 6. 最小化与还原

点击最小化（在 `execute` 中）：

```js
const cua = tools["cua-driver"];
const pid = 57156;
const wid = 2556740;

const s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
const m = s.tree_markdown.match(/\[(\d+)\] Button "最小化"/);
if (!m) throw new Error("找不到 最小化 按钮");
const r = await cua.click({ pid, window_id: wid, element_token: s.snapshot_id + ":" + m[1] });
console.log(JSON.stringify(r).slice(0, 200));
```

用探测脚本确认已最小化：

```powershell
$probe = "skills\win32-resource-embedding\scripts\win32-ui-probe.ps1"
powershell -NoProfile -ExecutionPolicy Bypass -File $probe -Action iconic
# 期望看到：is_iconic=True
```

还原并重新校验（回到 `execute`）：

```js
const cua = tools["cua-driver"];
const pid = 57156;
const wid = 2556740;

const r = await cua.bring_to_front({ pid, window_id: wid });
console.log("restore=" + JSON.stringify(r).slice(0, 200));
const s = await cua.get_window_state({ pid, window_id: wid, max_elements: 250 });
console.log(s.tree_markdown.split("\n").filter(l =>
  l.includes("就绪") || l.includes("已加载") || l.includes("@Eliwii_Keeya")
).join("\n"));
```

注意：窗口最小化时不要对其元素 `click`，会返回 `refused (window_minimized)`；先 `bring_to_front` 还原，再重新取快照操作。等待最小化/还原可用 `wait-iconic -ExpectIconic true` 或 `wait-iconic -ExpectIconic false` 消除固定 sleep 的竞态。

## 7. 收尾清理与重启确认

所有测试文件使用统一前缀（例如 `ST010_`），避免误删用户文件。在 shell 中停进程、清理文件并恢复配置：

```powershell
Get-Process War3PluginManager -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 700

$wc = "D:\Program Files (x86)\Warcraft III"
Get-ChildItem $wc -Filter "ST010_*" -ErrorAction SilentlyContinue | Remove-Item -Force
Get-ChildItem "$env:USERPROFILE\Downloads" -Filter "ST010_*" -ErrorAction SilentlyContinue | Remove-Item -Force

$p = "$env:APPDATA\War3PluginManager\config.json"
$cfg = Get-Content $p -Raw -Encoding UTF8 | ConvertFrom-Json
$cfg.auto_sniff = $true
$cfg.ask_on_sniff = $true
$cfg.ignored_sources = @($cfg.ignored_sources | Where-Object { $_ -notmatch 'ST010' })
[IO.File]::WriteAllText($p, ($cfg | ConvertTo-Json -Depth 8), (New-Object Text.UTF8Encoding($false)))
```

写入无 BOM 的 UTF-8，避免配置解析问题。然后回到 `execute` 重新 `launch_app`，抓快照并确认：

- 列表恢复为原始已启用/已禁用条目，无 `ST010_` 残留；
- `operations.log` 尾部及状态栏显示正常；
- shell 中 `win32-ui-probe.ps1 -Action menu` 确认两个选项均勾选，`config.json` 中 `auto_sniff` / `ask_on_sniff` 恢复期望值。

## 8. 易错点速查

| 现象 | 原因 | 处理 |
|---|---|---|
| `ExpandCollapse.Expand failed: 0x80131509` | 对 nwg 菜单项调用 `action:"expand"` | 直接 `click(element_token)` |
| 点击后读到旧配置 | 点击与 shell 读取并行执行 | 先 `execute` 点击完成，再另起 shell 等待读取 |
| `Unknown tool 'shell'` | 在 `execute` 里访问 `tools.shell` | shell 是独立工具，不要写进 `execute` |
| `window_minimized` 拒绝点击 | 窗口最小化时位于屏外哨兵坐标 | `bring_to_front` 还原并重新取快照 |
| 同一文件出现两个弹窗 | 模态循环中心跳重入，手动/自动路径未共用锁 | 用 `wait-dialog -ExpectCount 1` 暴露，再修复应用重入锁 |
| 弹窗按钮点击“成功”但状态未变 | `click` 只返回 UIA invoke，不校验业务结果 | 再取快照 + shell 查日志/配置/文件 |
| 重新构建报 `os error 5` 占用 | 旧 `War3PluginManager.exe` 仍在运行 | 构建前 `Stop-Process -Name War3PluginManager -Force` |
| PowerShell 管道 `Exit code: 1` 但输出 `test result: ok` | 过滤/管道导致外层退出码 | 以真实输出与关键断言为准，同时检查无隐藏错误 |
| 日志中文偶发乱码 | 控制台代码页或日志读取编码不一致 | 探测脚本只输出 ASCII 键值；读日志用 `-Encoding UTF8` |
