# ST-001: 自动嗅探 - 下载目录新增插件文件

## 测试脚本 (PowerShell + cua-driver)

```powershell
# test/st/ST-001/ST-001_auto_sniff_new_file.ps1

param(
    [string]$ExePath = "target\i686-pc-windows-msvc\release\War3PluginManager.exe",
    [string]$TestDir = "$env:TEMP\w3pm-st-001-$(Get-Random)",
    [string]$WarcraftDir = "D:\Program Files (x86)\Warcraft III"  # 根据实际环境修改
)

# 1. 准备测试环境
New-Item -ItemType Directory -Force -Path $TestDir | Out-Null
Write-Host "Test dir: $TestDir"

# 2. 启动应用
$proc = Start-Process -FilePath $ExePath -PassThru -WindowStyle Normal
Write-Host "Started PID: $proc.Id"
Start-Sleep -Seconds 2

# 3. 等待窗口就绪，通过 cua-driver 获取窗口句柄
# 这里需要 cua-driver 的支持，暂用简单验证
# TODO: 集成 cua-driver 真正自动化

# 4. 在嗅探目录创建测试文件
$testFile = Join-Path $TestDir "test_plugin_001.asi"
"test plugin content" | Set-Content -Path $testFile -Encoding ASCII
Write-Host "Created: $testFile"

# 5. 等待心跳周期（自动嗅探触发）
Start-Sleep -Seconds 3

# 6. 验证：检查日志、列表、对话框
# TODO: cua-driver 自动化验证

# 7. 清理
Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
Remove-Item -Path $testFile -Force -ErrorAction SilentlyContinue
Remove-Item -Path $TestDir -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Test completed"
```

## 手动验证清单

- [ ] 应用正常启动，状态栏显示"就绪"
- [ ] 在 `%USERPROFILE%\Downloads` 创建 `test_plugin_001.asi`
- [ ] 3 秒内弹出"发现新插件"对话框
- [ ] 对话框显示文件名、大小、来源路径
- [ ] 点击"是"安装成功
- [ ] "已启用"列表出现该插件
- [ ] 状态栏显示"嗅探：安装 1 项，忽略 0 项"
- [ ] 日志记录"发现新插件："和"安装（嗅探）..."