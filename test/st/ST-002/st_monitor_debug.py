#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""实时监听 Windows 窗口创建/显示事件并测试在 Downloads 目录创建 .asi 文件的诊断脚本。"""

from __future__ import annotations

import ctypes
import os
import sys
import time
from ctypes import wintypes
from pathlib import Path

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

EVENT_OBJECT_CREATE = 0x8000
EVENT_OBJECT_SHOW = 0x8002
EVENT_OBJECT_NAMECHANGE = 0x800C
WINEVENT_OUTOFCONTEXT = 0x0000
WINEVENT_SKIPOWNPROCESS = 0x0002
OBJID_WINDOW = 0
CHILDID_SELF = 0
GWL_STYLE = -16
WS_CHILD = 0x40000000
QS_ALLINPUT = 0x04FF
PM_REMOVE = 0x0001

TH32CS_SNAPPROCESS = 0x00000002


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.POINTER(ctypes.c_ulong)),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


def get_process_name(pid: int) -> str:
    hsnap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if hsnap == wintypes.HANDLE(-1).value:
        return "<unknown>"
    pe = PROCESSENTRY32W()
    pe.dwSize = ctypes.sizeof(PROCESSENTRY32W)
    success = kernel32.Process32FirstW(hsnap, ctypes.byref(pe))
    name = "<unknown>"
    while success:
        if pe.th32ProcessID == pid:
            name = pe.szExeFile
            break
        success = kernel32.Process32NextW(hsnap, ctypes.byref(pe))
    kernel32.CloseHandle(hsnap)
    return name


WINEVENTPROC = ctypes.WINFUNCTYPE(
    None,
    wintypes.HANDLE,
    wintypes.DWORD,
    wintypes.HWND,
    wintypes.LONG,
    wintypes.LONG,
    wintypes.DWORD,
    wintypes.DWORD,
)

events_log = []


def win_event_callback(
    _hook: int,
    event: int,
    hwnd: int,
    id_object: int,
    id_child: int,
    _id_thread: int,
    _event_time: int,
) -> None:
    try:
        if id_object != OBJID_WINDOW or id_child != CHILDID_SELF or not hwnd:
            return
        if user32.GetWindowLongW(hwnd, GWL_STYLE) & WS_CHILD:
            return
        pid = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        pname = get_process_name(pid.value)
        length = user32.GetWindowTextLengthW(hwnd)
        buf = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, buf, len(buf))
        title = buf.value

        cls_buf = ctypes.create_unicode_buffer(256)
        user32.GetClassNameW(hwnd, cls_buf, 256)
        cls_name = cls_buf.value

        event_name = {
            EVENT_OBJECT_CREATE: "CREATE",
            EVENT_OBJECT_SHOW: "SHOW",
            EVENT_OBJECT_NAMECHANGE: "NAMECHANGE",
        }.get(event, f"EVENT(0x{event:X})")

        rec = {
            "t": time.perf_counter(),
            "event": event_name,
            "hwnd": hwnd,
            "pid": pid.value,
            "pname": pname,
            "class": cls_name,
            "title": title,
        }
        events_log.append(rec)
        print(f"[{rec['t']:.3f}s] {event_name} pid={pid.value} ({pname}) hwnd=0x{hwnd:X} class={cls_name} title={title!r}")
    except Exception as e:
        print(f"Callback error: {e}", file=sys.stderr)


def pump_messages():
    msg = wintypes.MSG()
    while user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, PM_REMOVE):
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


def main():
    downloads = Path(os.environ.get("USERPROFILE", "")) / "Downloads"
    if not downloads.is_dir():
        print(f"Error: Downloads dir not found: {downloads}", file=sys.stderr)
        return 1

    print(f"监听目标 Downloads 目录：{downloads}")
    print("安装全局 SetWinEventHook 监听窗口事件...")

    callback_func = WINEVENTPROC(win_event_callback)
    hook = user32.SetWinEventHook(
        EVENT_OBJECT_CREATE,
        EVENT_OBJECT_SHOW,
        None,
        callback_func,
        0,  # 0 表示所有进程
        0,
        WINEVENT_OUTOFCONTEXT,
    )
    if not hook:
        print(f"SetWinEventHook 失败，GetLastError={ctypes.get_last_error()}", file=sys.stderr)
        return 1

    print("钩子已成功安装。请在已打开的文件资源管理器（下载目录）中手动右键新建文本文件并重命名为 .asi 插件文件...")
    print("将持续监听 20 秒钟的窗口事件...\n")
    start_t = time.perf_counter()

    deadline = start_t + 20.0
    while time.perf_counter() < deadline:
        pump_messages()
        time.sleep(0.005)

    user32.UnhookWinEvent(hook)
    print(f"\n监听结束。共捕获窗口事件 {len(events_log)} 个。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
