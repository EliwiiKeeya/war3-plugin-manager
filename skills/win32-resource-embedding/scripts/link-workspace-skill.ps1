param(
    [string]$ProjectRoot = ''
)

$ErrorActionPreference = 'Stop'
try {
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    [Console]::OutputEncoding = $utf8
    $OutputEncoding = $utf8
} catch { }

$scriptSkillRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$skillName = Split-Path -Leaf $scriptSkillRoot

if ([string]::IsNullOrWhiteSpace($ProjectRoot)) {
    # 从脚本位置向上寻找包含 skills\<skill>\SKILL.md 的项目根。
    # 无论从工作区源目录、.vscode 链接还是 .opencode 链接运行都能定位。
    $found = $null
    $cursor = Get-Item -LiteralPath $scriptSkillRoot
    while ($null -ne $cursor) {
        $candidate = Join-Path $cursor.FullName (Join-Path 'skills' $skillName)
        if (Test-Path -LiteralPath $candidate -PathType Container) {
            $candidateItem = Get-Item -LiteralPath $candidate -Force
            $candidateIsLink = ($candidateItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0
            # 必须命中真实目录，避免把 .vscode\skills\<name> 等符号链接路径误当成项目根。
            if (-not $candidateIsLink -and
                (Test-Path -LiteralPath (Join-Path $candidate 'SKILL.md') -PathType Leaf)) {
                $found = $cursor.FullName
                break
            }
        }
        $cursor = $cursor.Parent
    }
    if ($null -eq $found) {
        throw "Cannot locate project root containing skills\$skillName\SKILL.md from $scriptSkillRoot"
    }
    $ProjectRoot = $found
} else {
    $ProjectRoot = (Resolve-Path -LiteralPath $ProjectRoot).Path
}

# 规范源目录固定为工作区根下的真实目录 skills\<skill>，.vscode 与 .opencode 只放符号链接。
$sourceDir = Join-Path $ProjectRoot (Join-Path 'skills' $skillName)
$sourceItem = $null
if (Test-Path -LiteralPath $sourceDir -PathType Container) {
    $sourceItem = Get-Item -LiteralPath $sourceDir -Force
}
if ($null -eq $sourceItem -or
    (($sourceItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) -or
    -not (Test-Path -LiteralPath (Join-Path $sourceDir 'SKILL.md') -PathType Leaf)) {
    throw "Canonical skill source not found as a real directory: $sourceDir. Move the skill into workspace skills\$skillName first."
}
$sourceFull = [IO.Path]::GetFullPath($sourceDir).TrimEnd('\')

$nativeSource = @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class SkillLinkNative
{
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateSymbolicLinkW(string lpSymlinkFileName, string lpExistingFileName, uint dwFlags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle hFile, out BY_HANDLE_FILE_INFORMATION info);

    [StructLayout(LayoutKind.Sequential)]
    private struct FILETIME
    {
        public uint dwLowDateTime;
        public uint dwHighDateTime;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BY_HANDLE_FILE_INFORMATION
    {
        public uint dwFileAttributes;
        public FILETIME ftCreationTime;
        public FILETIME ftLastAccessTime;
        public FILETIME ftLastWriteTime;
        public uint dwVolumeSerialNumber;
        public uint nFileSizeHigh;
        public uint nFileSizeLow;
        public uint nNumberOfLinks;
        public uint nFileIndexHigh;
        public uint nFileIndexLow;
    }

    // 返回 0 表示成功，否则返回 Win32 错误码。
    public static int TryCreateDirectorySymbolicLink(string linkPath, string targetPath, bool allowUnprivileged)
    {
        uint flags = 0x1u; // SYMBOLIC_LINK_FLAG_DIRECTORY
        if (allowUnprivileged) flags |= 0x2u; // SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE
        if (CreateSymbolicLinkW(linkPath, targetPath, flags)) return 0;
        return Marshal.GetLastWin32Error();
    }

    public static string GetFileIdentity(string path)
    {
        using (var fs = new System.IO.FileStream(path, System.IO.FileMode.Open, System.IO.FileAccess.Read,
            System.IO.FileShare.ReadWrite | System.IO.FileShare.Delete))
        {
            BY_HANDLE_FILE_INFORMATION info;
            if (!GetFileInformationByHandle(fs.SafeFileHandle, out info)) return "";
            return info.dwVolumeSerialNumber.ToString("X8") + ":" +
                   info.nFileIndexHigh.ToString("X8") + info.nFileIndexLow.ToString("X8");
        }
    }
}
'@

if (-not ('SkillLinkNative' -as [type])) {
    Add-Type -TypeDefinition $nativeSource
}

function Get-RelativePath {
    param([string]$FromDir, [string]$ToPath)
    $fromParts = [IO.Path]::GetFullPath($FromDir).TrimEnd('\').Split('\')
    $toParts = [IO.Path]::GetFullPath($ToPath).TrimEnd('\').Split('\')
    $common = 0
    while ($common -lt $fromParts.Length -and $common -lt $toParts.Length -and
           $fromParts[$common].Equals($toParts[$common], [StringComparison]::OrdinalIgnoreCase)) {
        $common++
    }
    $parts = @()
    for ($i = $common; $i -lt $fromParts.Length; $i++) { $parts += '..' }
    for ($i = $common; $i -lt $toParts.Length; $i++) { $parts += $toParts[$i] }
    return ($parts -join '\')
}

$linkRoots = @(
    @{ Name = 'vscode';   Dir = (Join-Path $ProjectRoot '.vscode\skills') },
    @{ Name = 'opencode'; Dir = (Join-Path $ProjectRoot '.opencode\skills') }
)

$allOk = $true
Write-Output "source=$sourceFull"

foreach ($entry in $linkRoots) {
    $name = $entry.Name
    $linksDir = $entry.Dir
    if (-not (Test-Path -LiteralPath $linksDir -PathType Container)) {
        New-Item -ItemType Directory -Path $linksDir -Force | Out-Null
    }

    $linkFull = [IO.Path]::GetFullPath((Join-Path $linksDir $skillName)).TrimEnd('\')
    if ($linkFull.Equals($sourceFull, [StringComparison]::OrdinalIgnoreCase) -or
        $linkFull.StartsWith($sourceFull + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to link a directory into itself: $linkFull"
    }

    if (Test-Path -LiteralPath $linkFull) {
        $existing = Get-Item -LiteralPath $linkFull -Force
        $isReparse = ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0
        if (-not $isReparse) {
            throw "Destination already exists and is not a link: $linkFull. Move it into skills\$skillName manually."
        }
        if ($existing.PSIsContainer) {
            # 只删除重解析点，不递归删除链接指向的源目录内容。
            [IO.Directory]::Delete($linkFull, $false)
        } else {
            [IO.File]::Delete($linkFull)
        }
    }

    # 优先创建相对路径的目录符号链接，仓库整体移动后仍然有效。
    $relativeTarget = Get-RelativePath -FromDir $linksDir -ToPath $sourceFull
    $createdKind = ''
    $usedTarget = ''
    $err1 = [SkillLinkNative]::TryCreateDirectorySymbolicLink($linkFull, $relativeTarget, $true)
    if ($err1 -eq 0) {
        $createdKind = 'SymbolicLink'
        $usedTarget = $relativeTarget
    } else {
        # 旧系统不支持 ALLOW_UNPRIVILEGED_CREATE 时退回普通符号链接（需要管理员权限）。
        $err2 = [SkillLinkNative]::TryCreateDirectorySymbolicLink($linkFull, $relativeTarget, $false)
        if ($err2 -eq 0) {
            $createdKind = 'SymbolicLink'
            $usedTarget = $relativeTarget
        } else {
            # 没有符号链接权限时退回目录联接（junction），无需管理员权限且只支持本地绝对路径。
            try {
                New-Item -ItemType Junction -Path $linkFull -Target $sourceFull -ErrorAction Stop | Out-Null
                $createdKind = 'Junction'
                $usedTarget = $sourceFull
            } catch {
                throw "Failed to create symbolic link (Win32 errors: $err1, $err2) or junction: $($_.Exception.Message)"
            }
        }
    }

    $linkItem = Get-Item -LiteralPath $linkFull -Force
    $reportedKind = $linkItem.LinkType
    if (-not $reportedKind) { $reportedKind = $createdKind }
    $reportedTarget = @($linkItem.Target) | Select-Object -First 1
    if ($reportedTarget) {
        $reportedTarget = [string]$reportedTarget
    } else {
        $reportedTarget = $usedTarget
    }

    $verified = $false
    $isReparseAfter = ($linkItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0
    $linkSkill = Join-Path $linkFull 'SKILL.md'
    if ($isReparseAfter -and (Test-Path -LiteralPath $linkSkill -PathType Leaf)) {
        $idSrc = [SkillLinkNative]::GetFileIdentity((Join-Path $sourceFull 'SKILL.md'))
        $idDst = [SkillLinkNative]::GetFileIdentity($linkSkill)
        $verified = (-not [string]::IsNullOrEmpty($idSrc)) -and ($idSrc -eq $idDst)
    }

    Write-Output "${name}_link=$linkFull"
    Write-Output "${name}_kind=$reportedKind"
    Write-Output "${name}_target=$reportedTarget"
    Write-Output "${name}_verified=$verified"
    if (-not $verified) { $allOk = $false }
}

if ($allOk) {
    Write-Output 'result=ok'
    exit 0
}
Write-Output 'result=failed'
exit 1
