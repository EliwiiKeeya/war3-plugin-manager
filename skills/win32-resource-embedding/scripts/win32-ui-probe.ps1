param(
    [ValidateSet('windows', 'dialogs', 'menu', 'wait-dialog', 'iconic', 'wait-iconic')]
    [string]$Action = 'windows',
    [string]$ProcessName = 'War3PluginManager',
    [int]$ProcessId = 0,
    [string]$Menu = '',
    [string]$Item = '',
    [int]$ExpectCount = 1,
    [string]$ExpectIconic = 'true',
    [int]$TimeoutMs = 3000,
    [int]$PollMs = 100
)

$ErrorActionPreference = 'Stop'
$expectIconicValue = $ExpectIconic -match '^(1|true|\$true)$'
try {
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    [Console]::OutputEncoding = $utf8
    $OutputEncoding = $utf8
} catch { }

$nativeSource = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public class ProbeWindowInfo
{
    public long Hwnd;
    public string ClassName;
    public string Title;
    public bool IsDialog;
    public bool IsIconic;
}

public class ProbeMenuResult
{
    public bool MenuFound;
    public bool ItemFound;
    public bool ItemChecked;
    public bool ItemEnabled;
    public uint ItemId;
    public uint ItemState;
    public string ItemText;
    public string ItemPath;
}

public static class ProbeNative
{
    private delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassNameW(IntPtr hwnd, StringBuilder sb, int maxCount);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowTextW(IntPtr hwnd, StringBuilder sb, int maxCount);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern IntPtr GetMenu(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern IntPtr GetSubMenu(IntPtr hmenu, int pos);

    [DllImport("user32.dll")]
    private static extern int GetMenuItemCount(IntPtr hmenu);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetMenuStringW(IntPtr hmenu, uint item, StringBuilder sb, int maxCount, uint flags);

    [DllImport("user32.dll")]
    private static extern uint GetMenuState(IntPtr hmenu, uint item, uint flags);

    [DllImport("user32.dll")]
    private static extern uint GetMenuItemID(IntPtr hmenu, int pos);

    private const uint MF_BYPOSITION = 0x400;
    private const uint MF_CHECKED = 0x8;
    private const uint MF_GRAYED = 0x1;
    private const uint MF_DISABLED = 0x2;

    public static ProbeWindowInfo[] GetVisibleWindows(int pid)
    {
        var list = new List<ProbeWindowInfo>();
        EnumWindows((hwnd, lParam) =>
        {
            uint wpid;
            GetWindowThreadProcessId(hwnd, out wpid);
            if (wpid != (uint)pid || !IsWindowVisible(hwnd)) return true;

            var cls = new StringBuilder(256);
            var title = new StringBuilder(512);
            GetClassNameW(hwnd, cls, cls.Capacity);
            GetWindowTextW(hwnd, title, title.Capacity);
            string clsText = cls.ToString();

            list.Add(new ProbeWindowInfo
            {
                Hwnd = hwnd.ToInt64(),
                ClassName = clsText,
                Title = title.ToString(),
                IsDialog = clsText == "#32770",
                IsIconic = IsIconic(hwnd)
            });
            return true;
        }, IntPtr.Zero);
        return list.ToArray();
    }

    public static bool IsWindowIconic(long hwnd)
    {
        return IsIconic(new IntPtr(hwnd));
    }

    private static string Normalize(string text)
    {
        if (text == null) return "";
        var sb = new StringBuilder();
        foreach (char ch in text)
        {
            if (ch == '&' || ch == '\t' || ch == '\r' || ch == '\n') continue;
            if (char.IsWhiteSpace(ch)) continue;
            sb.Append(ch);
        }
        string s = sb.ToString();
        if (s.EndsWith("...")) s = s.Substring(0, s.Length - 3);
        return s;
    }

    private static bool Matches(string text, string target)
    {
        string a = Normalize(text);
        string b = Normalize(target);
        if (b.Length == 0) return false;
        if (string.Equals(a, b, StringComparison.OrdinalIgnoreCase)) return true;
        return a.IndexOf(b, StringComparison.OrdinalIgnoreCase) >= 0;
    }

    private static string GetItemText(IntPtr menu, int pos)
    {
        var sb = new StringBuilder(512);
        int n = GetMenuStringW(menu, (uint)pos, sb, sb.Capacity, MF_BYPOSITION);
        return n > 0 ? sb.ToString() : "";
    }

    public static ProbeMenuResult FindMenuItem(long hwndValue, string menuText, string itemText)
    {
        var result = new ProbeMenuResult();
        IntPtr menu = GetMenu(new IntPtr(hwndValue));
        if (menu == IntPtr.Zero) return result;

        if (Normalize(menuText).Length == 0)
        {
            if (Normalize(itemText).Length == 0) return result;
            FindItemAnywhere(menu, itemText, result, "");
            return result;
        }
        FindMenu(menu, menuText, itemText, result, "", 0);
        return result;
    }

    private static bool FindMenu(IntPtr menu, string menuText, string itemText, ProbeMenuResult result, string path, int depth)
    {
        if (depth > 8) return false;
        int count = GetMenuItemCount(menu);
        for (int i = 0; i < count; i++)
        {
            string raw = GetItemText(menu, i);
            string norm = Normalize(raw);
            if (norm.Length == 0) continue;
            string itemPath = path.Length > 0 ? path + " > " + norm : norm;
            IntPtr sub = GetSubMenu(menu, i);
            if (sub != IntPtr.Zero)
            {
                if (Matches(raw, menuText))
                {
                    result.MenuFound = true;
                    if (FindItemInMenu(sub, itemText, result, itemPath)) return true;
                }
                if (FindMenu(sub, menuText, itemText, result, itemPath, depth + 1)) return true;
            }
        }
        return false;
    }

    private static bool FindItemInMenu(IntPtr menu, string itemText, ProbeMenuResult result, string path)
    {
        int count = GetMenuItemCount(menu);
        for (int i = 0; i < count; i++)
        {
            string raw = GetItemText(menu, i);
            string norm = Normalize(raw);
            if (norm.Length == 0) continue;
            string itemPath = path.Length > 0 ? path + " > " + norm : norm;
            if (Matches(raw, itemText))
            {
                FillItem(menu, i, raw, itemPath, result);
                return true;
            }
            IntPtr sub = GetSubMenu(menu, i);
            if (sub != IntPtr.Zero && FindItemInMenu(sub, itemText, result, itemPath)) return true;
        }
        return false;
    }

    private static bool FindItemAnywhere(IntPtr menu, string itemText, ProbeMenuResult result, string path)
    {
        int count = GetMenuItemCount(menu);
        for (int i = 0; i < count; i++)
        {
            string raw = GetItemText(menu, i);
            string norm = Normalize(raw);
            if (norm.Length > 0 && Matches(raw, itemText))
            {
                string itemPath = path.Length > 0 ? path + " > " + norm : norm;
                FillItem(menu, i, raw, itemPath, result);
                return true;
            }
            IntPtr sub = GetSubMenu(menu, i);
            if (sub != IntPtr.Zero)
            {
                string nextPath = norm.Length > 0 ? (path.Length > 0 ? path + " > " + norm : norm) : path;
                if (FindItemAnywhere(sub, itemText, result, nextPath)) return true;
            }
        }
        return false;
    }

    private static void FillItem(IntPtr menu, int pos, string raw, string path, ProbeMenuResult result)
    {
        uint state = GetMenuState(menu, (uint)pos, MF_BYPOSITION);
        result.ItemFound = true;
        result.ItemChecked = (state & MF_CHECKED) != 0;
        result.ItemEnabled = ((state & MF_GRAYED) == 0) && ((state & MF_DISABLED) == 0);
        result.ItemId = GetMenuItemID(menu, pos);
        result.ItemState = state;
        result.ItemText = raw;
        result.ItemPath = path;
    }
}
'@

if (-not ('ProbeNative' -as [type])) {
    Add-Type -TypeDefinition $nativeSource
}

$proc = $null
if ($ProcessId -gt 0) {
    $proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
} else {
    $name = $ProcessName -replace '\.exe$', ''
    $proc = Get-Process -Name $name -ErrorAction SilentlyContinue | Select-Object -First 1
}
if ($null -eq $proc) {
    Write-Output 'process_found=False'
    exit 2
}

Write-Output 'process_found=True'
Write-Output "pid=$($proc.Id)"

function Get-MainWindow {
    param([object[]]$Windows)
    return ($Windows | Where-Object { -not $_.IsDialog } | Select-Object -First 1)
}

switch ($Action) {
    'windows' {
        $windows = @([ProbeNative]::GetVisibleWindows($proc.Id))
        $dialogs = @($windows | Where-Object { $_.IsDialog })
        $main = Get-MainWindow -Windows $windows
        $mainHwnd = 0
        if ($null -ne $main) { $mainHwnd = [long]$main.Hwnd }
        $isIconic = $false
        if ($mainHwnd -ne 0) { $isIconic = [ProbeNative]::IsWindowIconic($mainHwnd) }

        Write-Output "main_window=$mainHwnd"
        if ($null -ne $main) {
            Write-Output "main_class=$($main.ClassName)"
            Write-Output "main_title=$(($main.Title -replace '[\r\n]+', ' '))"
        } else {
            Write-Output 'main_class='
            Write-Output 'main_title='
        }
        Write-Output "window_count=$($windows.Count)"
        Write-Output "dialog_count=$($dialogs.Count)"
        Write-Output "is_iconic=$isIconic"
        for ($i = 0; $i -lt $windows.Count; $i++) {
            $w = $windows[$i]
            $title = $w.Title -replace '[\r\n]+', ' '
            Write-Output "window[$i].hwnd=$($w.Hwnd)"
            Write-Output "window[$i].class=$($w.ClassName)"
            Write-Output "window[$i].title=$title"
            Write-Output "window[$i].is_dialog=$($w.IsDialog)"
            Write-Output "window[$i].is_iconic=$($w.IsIconic)"
        }
    }
    'dialogs' {
        $windows = @([ProbeNative]::GetVisibleWindows($proc.Id))
        $dialogs = @($windows | Where-Object { $_.IsDialog })
        $main = Get-MainWindow -Windows $windows
        $mainHwnd = 0
        if ($null -ne $main) { $mainHwnd = [long]$main.Hwnd }
        Write-Output "main_window=$mainHwnd"
        Write-Output "dialog_count=$($dialogs.Count)"
        for ($i = 0; $i -lt $dialogs.Count; $i++) {
            $d = $dialogs[$i]
            Write-Output "dialog[$i].hwnd=$($d.Hwnd)"
            Write-Output "dialog[$i].title=$(($d.Title -replace '[\r\n]+', ' '))"
        }
    }
    'menu' {
        $windows = @([ProbeNative]::GetVisibleWindows($proc.Id))
        $main = Get-MainWindow -Windows $windows
        if ($null -eq $main) {
            Write-Output 'main_window=0'
            Write-Output 'menu_found=False'
            Write-Output 'item_found=False'
            Write-Output 'probe_result=no_window'
            exit 2
        }
        Write-Output "main_window=$($main.Hwnd)"
        $res = [ProbeNative]::FindMenuItem([long]$main.Hwnd, $Menu, $Item)
        Write-Output "menu_found=$($res.MenuFound)"
        Write-Output "item_found=$($res.ItemFound)"
        Write-Output "item_checked=$($res.ItemChecked)"
        Write-Output "item_enabled=$($res.ItemEnabled)"
        Write-Output "item_id=$($res.ItemId)"
        Write-Output ("item_state=0x{0:X}" -f $res.ItemState)
        Write-Output "item_text=$($res.ItemText)"
        Write-Output "item_path=$($res.ItemPath)"
        if ($res.ItemFound) {
            Write-Output 'probe_result=ok'
            exit 0
        }
        Write-Output 'probe_result=not_found'
        exit 1
    }
    'wait-dialog' {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $dialogs = @()
        $count = 0
        do {
            $all = @([ProbeNative]::GetVisibleWindows($proc.Id))
            $dialogs = @($all | Where-Object { $_.IsDialog })
            $count = $dialogs.Count
            if ($count -eq $ExpectCount) { break }
            Start-Sleep -Milliseconds $PollMs
        } while ($sw.ElapsedMilliseconds -lt $TimeoutMs)
        $sw.Stop()
        Write-Output "dialog_count=$count"
        Write-Output "expected_count=$ExpectCount"
        Write-Output "waited_ms=$($sw.ElapsedMilliseconds)"
        for ($i = 0; $i -lt $dialogs.Count; $i++) {
            $d = $dialogs[$i]
            Write-Output "dialog[$i].hwnd=$($d.Hwnd)"
            Write-Output "dialog[$i].title=$(($d.Title -replace '[\r\n]+', ' '))"
        }
        if ($count -eq $ExpectCount) {
            Write-Output 'wait_result=ok'
            exit 0
        }
        Write-Output 'wait_result=timeout'
        exit 1
    }
    'iconic' {
        $windows = @([ProbeNative]::GetVisibleWindows($proc.Id))
        $main = Get-MainWindow -Windows $windows
        if ($null -eq $main) {
            Write-Output 'main_window=0'
            Write-Output 'is_iconic=False'
            exit 2
        }
        $mainHwnd = [long]$main.Hwnd
        $isIconic = [ProbeNative]::IsWindowIconic($mainHwnd)
        Write-Output "main_window=$mainHwnd"
        Write-Output "is_iconic=$isIconic"
    }
    'wait-iconic' {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $mainHwnd = 0
        $isIconic = $false
        do {
            $windows = @([ProbeNative]::GetVisibleWindows($proc.Id))
            $main = Get-MainWindow -Windows $windows
            if ($null -ne $main) {
                $mainHwnd = [long]$main.Hwnd
                $isIconic = [ProbeNative]::IsWindowIconic($mainHwnd)
            } else {
                $mainHwnd = 0
                $isIconic = $false
            }
            if ($isIconic -eq $expectIconicValue) { break }
            Start-Sleep -Milliseconds $PollMs
        } while ($sw.ElapsedMilliseconds -lt $TimeoutMs)
        $sw.Stop()
        Write-Output "main_window=$mainHwnd"
        Write-Output "is_iconic=$isIconic"
        Write-Output "expected_iconic=$expectIconicValue"
        Write-Output "waited_ms=$($sw.ElapsedMilliseconds)"
        if ($isIconic -eq $expectIconicValue) {
            Write-Output 'wait_result=ok'
            exit 0
        }
        Write-Output 'wait_result=timeout'
        exit 1
    }
}
