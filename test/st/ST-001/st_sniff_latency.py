#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ST 用例：测量自动嗅探从“新插件文件出现在嗅探目录”到弹出“发现新插件”对话框的延迟。

特点：
- 只用 Python 标准库（ctypes / subprocess / json / time 等），不需要第三方依赖；
- 默认使用临时 APPDATA、临时魔兽目录和临时嗅探目录启动被测 exe，不读写真实配置，
  不会污染真实的 Downloads 或魔兽目录；
- 通过 Win32 顶层窗口枚举 + 高精度计时器（timeBeginPeriod(1)）测量，
  检测到弹窗后使用 TDM_CLICK_BUTTON(IDNO) 点击“否”，并核对 ignored_sources；
- 支持 direct（直接写入 .asi）、rename（.part 改名 .asi，模拟下载器）、
  old-mtime（保留旧修改时间的文件移入，诊断漏检）三种场景。

直接运行示例：
    D:\\Python\\anaconda3\\envs\\pytest-py315\\python.exe test\\st\\sniff\\st_sniff_latency.py
"""

from __future__ import annotations

import argparse
import ctypes
import fnmatch
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Callable, Optional

DIALOG_TITLE = "发现新插件"
MAIN_TITLE_KEYWORD = "魔兽插件管理器"
MUTEX_NAME = "War3PluginManager_SingleInstance_Mutex"
SYNCHRONIZE = 0x00100000

TDM_CLICK_BUTTON = 0x0466  # WM_USER + 102
WM_COMMAND = 0x0111
WM_CLOSE = 0x0010
IDNO = 7

# 窗口对象事件：SetWinEventHook 的黑盒监听范围与过滤常量。
EVENT_OBJECT_CREATE = 0x8000
EVENT_OBJECT_SHOW = 0x8002
WINEVENT_OUTOFCONTEXT = 0x0000
WINEVENT_SKIPOWNPROCESS = 0x0002
OBJID_WINDOW = 0
CHILDID_SELF = 0
GWL_STYLE = -16
WS_CHILD = 0x40000000
QS_ALLINPUT = 0x04FF
PM_REMOVE = 0x0001

TH32CS_SNAPPROCESS = 0x00000002
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

TEST_PAYLOAD = b"ST001 auto sniff latency probe " * 200  # 约 6 KiB

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
try:
    winmm = ctypes.WinDLL("winmm", use_last_error=True)
except OSError:  # pragma: no cover - 极端精简系统
    winmm = None

ENUMWNDPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

user32.EnumWindows.argtypes = [ENUMWNDPROC, wintypes.LPARAM]
user32.EnumWindows.restype = wintypes.BOOL
user32.EnumChildWindows.argtypes = [wintypes.HWND, ENUMWNDPROC, wintypes.LPARAM]
user32.EnumChildWindows.restype = wintypes.BOOL
user32.IsWindow.argtypes = [wintypes.HWND]
user32.IsWindow.restype = wintypes.BOOL
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.IsWindowVisible.restype = wintypes.BOOL
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
user32.GetWindowTextLengthW.restype = ctypes.c_int
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.PostMessageW.restype = wintypes.BOOL
user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
user32.GetWindowLongW.restype = wintypes.LONG
user32.PeekMessageW.argtypes = [ctypes.c_void_p, wintypes.HWND, wintypes.UINT, wintypes.UINT, wintypes.UINT]
user32.PeekMessageW.restype = wintypes.BOOL
user32.TranslateMessage.argtypes = [ctypes.c_void_p]
user32.TranslateMessage.restype = wintypes.BOOL
user32.DispatchMessageW.argtypes = [ctypes.c_void_p]
user32.DispatchMessageW.restype = ctypes.c_ssize_t
user32.MsgWaitForMultipleObjects.argtypes = [
    wintypes.DWORD,
    ctypes.c_void_p,
    wintypes.BOOL,
    wintypes.DWORD,
    wintypes.DWORD,
]
user32.MsgWaitForMultipleObjects.restype = wintypes.DWORD

WINEVENTPROC = ctypes.WINFUNCTYPE(
    None,
    wintypes.HANDLE,  # HWINEVENTHOOK
    wintypes.DWORD,   # event
    wintypes.HWND,    # hwnd
    wintypes.LONG,    # idObject
    wintypes.LONG,    # idChild
    wintypes.DWORD,   # idEventThread
    wintypes.DWORD,   # dwmsEventTime
)
user32.SetWinEventHook.argtypes = [
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.HANDLE,  # HMODULE（OUTOFCONTEXT 时为 NULL）
    WINEVENTPROC,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
]
user32.SetWinEventHook.restype = wintypes.HANDLE
user32.UnhookWinEvent.argtypes = [wintypes.HANDLE]
user32.UnhookWinEvent.restype = wintypes.BOOL

kernel32.OpenMutexW.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.LPCWSTR]
kernel32.OpenMutexW.restype = wintypes.HANDLE
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.CloseHandle.restype = wintypes.BOOL
kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE

if winmm is not None:
    winmm.timeBeginPeriod.argtypes = [wintypes.UINT]
    winmm.timeBeginPeriod.restype = wintypes.UINT
    winmm.timeEndPeriod.argtypes = [wintypes.UINT]
    winmm.timeEndPeriod.restype = wintypes.UINT


class MSG(ctypes.Structure):
    _fields_ = [
        ("hwnd", wintypes.HWND),
        ("message", wintypes.UINT),
        ("wParam", wintypes.WPARAM),
        ("lParam", wintypes.LPARAM),
        ("time", wintypes.DWORD),
        ("pt", wintypes.POINT),
    ]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_void_p),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32FirstW.restype = wintypes.BOOL
kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32NextW.restype = wintypes.BOOL


@dataclass
class WindowInfo:
    hwnd: int
    pid: int
    title: str
    cls: str


@dataclass
class WindowEventRecord:
    t: float
    event: int
    hwnd: int


class WindowEventMonitor:
    """用 SetWinEventHook(OUTOFCONTEXT) 黑盒监听目标进程顶层窗口的 CREATE/SHOW 事件。

    OUTOFCONTEXT 回调在调用 SetWinEventHook 的线程（本脚本主线程）的消息循环中执行，
    因此等待期间必须调用 pump_messages() 派发线程消息；事件时间戳在回调触发时记录。
    """

    def __init__(self, pid: int) -> None:
        self.pid = pid
        self.events: list[WindowEventRecord] = []
        self.hook: Optional[int] = None
        self.error: Optional[str] = None
        self._callback = WINEVENTPROC(self._on_event)

    def _on_event(
        self,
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
            h = _hvalue(hwnd)
            if user32.GetWindowLongW(h, GWL_STYLE) & WS_CHILD:
                return
            self.events.append(WindowEventRecord(t=time.perf_counter(), event=event, hwnd=h))
        except Exception:
            # 回调异常不能抛回系统；缺失事件时等待逻辑会回退到 EnumWindows 时间。
            pass

    def start(self) -> None:
        self.hook = user32.SetWinEventHook(
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_SHOW,
            None,
            self._callback,
            self.pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
        if not self.hook:
            self.error = f"SetWinEventHook 失败，GetLastError={ctypes.get_last_error()}"

    def stop(self) -> None:
        if self.hook:
            user32.UnhookWinEvent(self.hook)
            self.hook = None

    def first_event_time(
        self,
        hwnd: int,
        event_id: int,
        since_t: Optional[float] = None,
    ) -> Optional[float]:
        for rec in self.events:
            if rec.hwnd != hwnd or rec.event != event_id:
                continue
            if since_t is not None and rec.t < since_t:
                continue
            return rec.t
        return None


def pump_messages() -> None:
    """派发当前线程消息，使 OUTOFCONTEXT 的 WinEvent 回调有机会执行。"""
    msg = MSG()
    while user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, PM_REMOVE):
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


def wait_message_slice(seconds: float) -> None:
    """等待消息入队或超时（供 WinEvent 回调及时执行）。"""
    if seconds <= 0:
        return
    ms = max(1, int(math.ceil(seconds * 1000.0)))
    user32.MsgWaitForMultipleObjects(0, None, False, ms, QS_ALLINPUT)


def _hvalue(hwnd: wintypes.HWND) -> int:
    return int(hwnd) if hwnd else 0


def get_window_text(hwnd: int) -> str:
    length = user32.GetWindowTextLengthW(hwnd)
    buf = ctypes.create_unicode_buffer(max(1, length) + 2)
    user32.GetWindowTextW(hwnd, buf, len(buf))
    return buf.value


def get_class_name(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, buf, len(buf))
    return buf.value


def collect_child_texts(hwnd: int) -> list[str]:
    texts: list[str] = []

    @ENUMWNDPROC
    def _cb(child: wintypes.HWND, _lparam: wintypes.LPARAM) -> bool:
        text = get_window_text(_hvalue(child))
        if text:
            texts.append(text)
        return True

    user32.EnumChildWindows(hwnd, _cb, 0)
    return texts


def enum_top_windows(pid: Optional[int] = None, visible_only: bool = True) -> list[WindowInfo]:
    windows: list[WindowInfo] = []

    @ENUMWNDPROC
    def _cb(hwnd: wintypes.HWND, _lparam: wintypes.LPARAM) -> bool:
        if visible_only and not user32.IsWindowVisible(hwnd):
            return True
        wpid = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(wpid))
        if pid is not None and wpid.value != pid:
            return True
        h = _hvalue(hwnd)
        windows.append(
            WindowInfo(
                hwnd=h,
                pid=wpid.value,
                title=get_window_text(h),
                cls=get_class_name(h),
            )
        )
        return True

    user32.EnumWindows(_cb, 0)
    return windows


def find_dialogs(pid: int, title: str = DIALOG_TITLE) -> list[WindowInfo]:
    return [
        w
        for w in enum_top_windows(pid=pid, visible_only=True)
        if w.title == title
    ]


@dataclass
class DialogDetection:
    window: WindowInfo
    t_created: Optional[float]
    t_shown: Optional[float]
    t_observed: float
    source: str

    @property
    def t_detect(self) -> float:
        # 以窗口真正显示（SHOW）为“弹窗出现”时间；缺失时回退到 CREATE / 轮询观测。
        if self.t_shown is not None:
            return self.t_shown
        if self.t_created is not None:
            return self.t_created
        return self.t_observed


def wait_for_dialog(
    pid: int,
    timeout_s: float,
    poll_s: float,
    monitor: Optional[WindowEventMonitor] = None,
    since_t: Optional[float] = None,
) -> Optional[DialogDetection]:
    """等待指定进程的弹窗；优先采用 SetWinEventHook 捕获的窗口事件时间。"""
    deadline = time.perf_counter() + timeout_s
    while True:
        pump_messages()
        found = find_dialogs(pid)
        now = time.perf_counter()
        if found:
            win = found[0]
            # 再短暂泵一下消息，让异步到达的 CREATE/SHOW 事件进入队列。
            settle_deadline = min(deadline, time.perf_counter() + 0.05)
            while monitor is not None and monitor.hook:
                pump_messages()
                has_created = monitor.first_event_time(win.hwnd, EVENT_OBJECT_CREATE, since_t) is not None
                has_shown = monitor.first_event_time(win.hwnd, EVENT_OBJECT_SHOW, since_t) is not None
                if has_shown:
                    break
                remaining = settle_deadline - time.perf_counter()
                if remaining <= 0:
                    break
                wait_message_slice(min(0.002, remaining))

            t_created = (
                monitor.first_event_time(win.hwnd, EVENT_OBJECT_CREATE, since_t)
                if monitor is not None
                else None
            )
            t_shown = (
                monitor.first_event_time(win.hwnd, EVENT_OBJECT_SHOW, since_t)
                if monitor is not None
                else None
            )
            t_observed = time.perf_counter()
            if t_shown is not None:
                source = "SetWinEventHook(EVENT_OBJECT_SHOW)"
            elif t_created is not None:
                source = "SetWinEventHook(EVENT_OBJECT_CREATE)"
            else:
                source = "EnumWindows 轮询回退"
            return DialogDetection(
                window=win,
                t_created=t_created,
                t_shown=t_shown,
                t_observed=t_observed,
                source=source,
            )
        if now >= deadline:
            return None
        wait_message_slice(min(poll_s, max(0.0, deadline - now)))


def wait_window_gone(hwnd: int, timeout_s: float) -> bool:
    deadline = time.perf_counter() + timeout_s
    while time.perf_counter() < deadline:
        pump_messages()
        if not user32.IsWindow(hwnd):
            return True
        wait_message_slice(0.002)
    return not user32.IsWindow(hwnd)


def close_dialog_with_no(hwnd: int) -> str:
    """点击询问框的“否”。不使用 WM_CLOSE/Esc，避免触发 auto_review_paused。"""
    attempts = [
        ("TDM_CLICK_BUTTON(IDNO)", TDM_CLICK_BUTTON, IDNO, 0),
        ("WM_COMMAND(IDNO)", WM_COMMAND, IDNO, 0),
    ]
    for label, msg, wparam, lparam in attempts:
        if not user32.PostMessageW(hwnd, msg, wparam, lparam):
            continue
        if wait_window_gone(hwnd, 0.5):
            return label
    if user32.IsWindow(hwnd):
        user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
        wait_window_gone(hwnd, 0.5)
        return "WM_CLOSE(取消，可能暂停自动询问)"
    return "already_gone"


def existing_app_instance() -> bool:
    """检查生产程序的全局单实例互斥体是否已被占用。"""
    h = kernel32.OpenMutexW(SYNCHRONIZE, False, MUTEX_NAME)
    if not h:
        return False
    kernel32.CloseHandle(h)
    return True


def find_process_ids(exe_names: set[str]) -> list[tuple[int, str]]:
    """按进程映像名查找进程，返回 [(pid, name)]。"""
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snap == INVALID_HANDLE_VALUE or not snap:
        return []
    hits: list[tuple[int, str]] = []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        ok = kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            name = entry.szExeFile
            if name.casefold() in exe_names:
                hits.append((int(entry.th32ProcessID), name))
            ok = kernel32.Process32NextW(snap, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snap)
    return hits


def read_json_retry(path: Path, attempts: int = 5) -> Optional[dict]:
    for _ in range(attempts):
        try:
            return json.loads(path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            time.sleep(0.01)
    return None


def safe_unlink(path: Path) -> None:
    for _ in range(20):
        try:
            if path.exists():
                path.unlink()
            return
        except OSError:
            time.sleep(0.02)


def project_root() -> Path:
    # 脚本位于 <repo>/test/st/ST-001/
    return Path(__file__).resolve().parents[3]


@dataclass
class RoundResult:
    scenario: str
    round_index: int
    file_name: str = ""
    create_ms: Optional[float] = None
    latency_ms: Optional[float] = None
    latency_create_ms: Optional[float] = None
    latency_show_ms: Optional[float] = None
    timing_source: Optional[str] = None
    total_ms: Optional[float] = None
    dialog_title: Optional[str] = None
    dialog_class: Optional[str] = None
    dialog_texts: list[str] = field(default_factory=list)
    close_method: Optional[str] = None
    ignored_confirmed: bool = False
    ignored_pruned: Optional[bool] = None
    log_found: bool = False
    timed_out: bool = False
    error: Optional[str] = None
    extra: dict = field(default_factory=dict)

    @property
    def success(self) -> bool:
        return (
            not self.error
            and not self.timed_out
            and self.latency_ms is not None
            and self.ignored_confirmed
        )


class Harness:
    """隔离的 ST 运行环境：独立 APPDATA、临时魔兽目录和嗅探目录。"""

    def __init__(self, exe: Path) -> None:
        self.exe = exe.resolve()
        self.temp_root = Path(tempfile.mkdtemp(prefix="w3pm-st-sniff-"))
        self.appdata = self.temp_root / "appdata"
        self.warcraft = self.temp_root / "warcraft"
        self.downloads = self.temp_root / "downloads"
        self.staging = self.temp_root / "staging"
        for d in (self.appdata, self.warcraft, self.downloads, self.staging):
            d.mkdir(parents=True, exist_ok=True)
        self.config_dir = self.appdata / "War3PluginManager"
        self.config_dir.mkdir(parents=True, exist_ok=True)
        self.config_path = self.config_dir / "config.json"
        self.log_path = self.config_dir / "operations.log"
        self.proc: Optional[subprocess.Popen] = None
        self.main_hwnd = 0

    def write_initial_config(self) -> None:
        cfg = {
            "warcraft_path": str(self.warcraft),
            "watch_roots": [str(self.downloads)],
            "protected": ["redist\\miles\\Mp3dec.asi"],
            "blocked": [],
            "blocked_initialized": True,
            "hidden": [],
            "ignored_sources": [],
            "sniff_names": ["ASI", "MIX", "PKG"],
            "ask_on_sniff": True,
            "auto_sniff": True,
            "delete_source_after_install": True,
            "run_dialog_enabled": False,
            "last_scan_at": None,
            "first_run_done": True,
            "window": {"w": 900, "h": 840, "x": 80, "y": 40},
        }
        self.config_path.write_text(
            json.dumps(cfg, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

    def read_config(self) -> Optional[dict]:
        return read_json_retry(self.config_path)

    def ignored_sources(self) -> list[str]:
        cfg = self.read_config()
        if not cfg:
            return []
        value = cfg.get("ignored_sources", [])
        return [str(x) for x in value] if isinstance(value, list) else []

    def log_text(self) -> str:
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def log_contains(self, needle: str) -> bool:
        return needle in self.log_text()

    def wait_ignored_state(self, path_text: str, present: bool, timeout_s: float) -> bool:
        deadline = time.perf_counter() + timeout_s
        target = path_text.casefold()
        while time.perf_counter() < deadline:
            pump_messages()
            values = [x.casefold() for x in self.ignored_sources()]
            if (target in values) == present:
                return True
            time.sleep(0.01)
        values = [x.casefold() for x in self.ignored_sources()]
        return (target in values) == present

    def start(self) -> None:
        if not self.exe.is_file():
            raise RuntimeError(
                f"找不到被测程序：{self.exe}\n"
                "请先执行 cargo build --release --target i686-pc-windows-msvc，或使用 --exe 指定路径。"
            )
        self.write_initial_config()
        env = os.environ.copy()
        # 生产代码通过 %APPDATA% 定位配置与日志，覆写后子进程完全隔离。
        env["APPDATA"] = str(self.appdata)
        self.proc = subprocess.Popen(
            [str(self.exe)],
            cwd=str(self.exe.parent),
            env=env,
        )

        # 等待主窗口出现。
        deadline = time.perf_counter() + 10.0
        main: Optional[WindowInfo] = None
        while time.perf_counter() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"被测程序提前退出，退出码 {self.proc.returncode}。"
                    "若已有 War3PluginManager 实例在运行，请先关闭它（单实例互斥体）。"
                )
            for win in enum_top_windows(pid=self.proc.pid, visible_only=True):
                if MAIN_TITLE_KEYWORD in win.title:
                    main = win
                    break
            if main is not None:
                break
            time.sleep(0.01)
        if main is None:
            raise RuntimeError("等待「魔兽插件管理器」主窗口超时。")
        self.main_hwnd = main.hwnd

        # 首次心跳会调用 poll() 并把 last_scan_at 从 null 写回配置，以此确认已就绪。
        deadline = time.perf_counter() + 6.0
        while time.perf_counter() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"被测程序在初始化阶段退出，退出码 {self.proc.returncode}")
            cfg = self.read_config()
            if cfg and cfg.get("last_scan_at") is not None:
                break
            time.sleep(0.01)
        else:
            raise RuntimeError("等待首次心跳（config.last_scan_at 写回）超时。")
        time.sleep(0.12)

    def close(self) -> None:
        proc = self.proc
        if proc is None:
            return
        if proc.poll() is None:
            # 先关掉可能残留的询问框（点“否”而不是取消）。
            for win in find_dialogs(proc.pid):
                close_dialog_with_no(win.hwnd)
            if self.main_hwnd and user32.IsWindow(self.main_hwnd):
                user32.PostMessageW(self.main_hwnd, WM_CLOSE, 0, 0)
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
        self.proc = None

    def remove_temp(self) -> None:
        for _ in range(15):
            try:
                shutil.rmtree(self.temp_root)
                return
            except FileNotFoundError:
                return
            except OSError:
                time.sleep(0.05)
        print(f"[警告] 临时目录删除失败：{self.temp_root}", file=sys.stderr)


class ExistingProcess:
    """已运行的目标进程占位；脚本不拥有其生命周期。"""

    def __init__(self, pid: int) -> None:
        self.pid = pid

    def poll(self) -> None:
        return None


class AttachHarness(Harness):
    """附着到已运行的 War3PluginManager.exe：真实配置、真实嗅探目录、不关闭目标进程。"""

    def __init__(
        self,
        pid: int,
        main_hwnd: int,
        downloads: Path,
        config_dir: Path,
    ) -> None:
        self.attached = True
        self.exe = None
        self.proc = ExistingProcess(pid)
        self.main_hwnd = main_hwnd
        self.downloads = downloads
        self.config_dir = config_dir
        self.appdata = config_dir.parent
        self.config_path = config_dir / "config.json"
        self.log_path = config_dir / "operations.log"
        self.staging = Path(tempfile.mkdtemp(prefix="w3pm-st-sniff-stage-"))
        self.temp_root = self.staging

    def start(self) -> None:
        # 目标已在运行；这里不做任何启动或配置写入。
        pass

    def close(self) -> None:
        # 不关闭用户正在使用的实例。
        pass


def expand_root_pattern(pattern: str) -> list[Path]:
    """复现生产代码 expand_root：替换 %USERPROFILE%，展开最后一段通配符。"""
    expanded = pattern.replace("%USERPROFILE%", os.environ.get("USERPROFILE", ""))
    path = Path(expanded)
    name = path.name
    if "*" not in name and "?" not in name:
        return [path]
    parent = path.parent
    if not parent.is_dir():
        return []
    out: list[Path] = []
    for child in parent.iterdir():
        if fnmatch.fnmatch(child.name.casefold(), name.casefold()):
            out.append(child)
    return out


def configured_watch_dirs(config: dict) -> list[Path]:
    out: list[Path] = []
    patterns = config.get("watch_roots", [])
    if not isinstance(patterns, list):
        return out
    for pattern in patterns:
        for path in expand_root_pattern(str(pattern)):
            if path.is_dir() and path not in out:
                out.append(path)
    return out


def wait_token_ignored_cleared(harness: Harness, token: str, timeout_s: float) -> bool:
    deadline = time.perf_counter() + timeout_s
    while time.perf_counter() < deadline:
        pump_messages()
        if not any(token in value for value in harness.ignored_sources()):
            return True
        time.sleep(0.05)
    return not any(token in value for value in harness.ignored_sources())


def execute_round(
    harness: Harness,
    scenario: str,
    round_no: int,
    token: str,
    timeout_s: float,
    poll_s: float,
    monitor: Optional[WindowEventMonitor] = None,
) -> RoundResult:
    """执行单轮：准备文件 → 等待弹窗 → 点击“否” → 清理。"""
    assert harness.proc is not None
    res = RoundResult(scenario=scenario, round_index=round_no)

    # 一轮开始前确认没有遗留询问框。
    leftover = find_dialogs(harness.proc.pid)
    if leftover:
        res.error = f"本轮开始前发现 {len(leftover)} 个残留询问框"
        for win in leftover:
            close_dialog_with_no(win.hwnd)
            harness.wait_ignored_state(win.title, False, 0.2)
        return res

    base = f"ST001_lat_{token}_{scenario.replace('-', '')}_{round_no:02d}"
    final_path = harness.downloads / f"{base}.asi"
    res.file_name = final_path.name

    t0: float
    t_created: float

    if scenario == "direct":
        t0 = time.perf_counter()
        with open(final_path, "wb") as f:
            f.write(TEST_PAYLOAD)
            f.flush()
        t_created = time.perf_counter()
    elif scenario == "rename":
        # 模拟下载器：先写临时扩展名（不在 sniff_names 内），稳定后再改名成 .asi。
        part_path = harness.downloads / f"{base}.asi.part"
        t_part = time.perf_counter()
        with open(part_path, "wb") as f:
            f.write(TEST_PAYLOAD)
            f.flush()

        # 等待约 2.5 个心跳周期，确认临时扩展名阶段不会弹窗。
        quiet_deadline = time.perf_counter() + 0.65
        early = wait_for_dialog(
            harness.proc.pid,
            max(0.0, quiet_deadline - time.perf_counter()),
            poll_s,
            monitor,
            t_part,
        )
        pump_messages()
        if early is not None or find_dialogs(harness.proc.pid):
            win = early.window if early is not None else find_dialogs(harness.proc.pid)[0]
            close_dialog_with_no(win.hwnd)
            harness.wait_ignored_state(str(part_path), True, 0.3)
            res.error = "临时扩展名 .part 阶段提前弹窗"
            res.close_method = "TDM_CLICK_BUTTON(IDNO)"
            safe_unlink(part_path)
            harness.wait_ignored_state(str(part_path), False, 0.3)
            return res

        t0 = time.perf_counter()
        os.replace(part_path, final_path)
        t_created = time.perf_counter()
    elif scenario == "old-mtime":
        # 在嗅探目录之外准备好文件并把修改时间设为 1 小时前，再原子移入嗅探目录，
        # 模拟从别处复制/移动一个保留旧时间戳的插件到 Downloads。
        staged = harness.staging / final_path.name
        staged.write_bytes(TEST_PAYLOAD)
        old_time = time.time() - 3600
        os.utime(staged, (old_time, old_time))
        t0 = time.perf_counter()
        os.replace(staged, final_path)
        t_created = time.perf_counter()
        res.extra["mtime_age_sec"] = int(time.time() - final_path.stat().st_mtime)
    else:
        raise ValueError(f"未知场景：{scenario}")

    res.create_ms = (t_created - t0) * 1000.0
    detection = wait_for_dialog(harness.proc.pid, timeout_s, poll_s, monitor, t0)

    if detection is None:
        res.timed_out = True
        res.log_found = harness.log_contains(final_path.name)
    else:
        dialog = detection.window
        t_detect = detection.t_detect
        res.latency_ms = (t_detect - t_created) * 1000.0
        res.total_ms = (t_detect - t0) * 1000.0
        if detection.t_created is not None:
            res.latency_create_ms = (detection.t_created - t_created) * 1000.0
        if detection.t_shown is not None:
            res.latency_show_ms = (detection.t_shown - t_created) * 1000.0
        res.timing_source = detection.source
        res.dialog_title = dialog.title
        res.dialog_class = dialog.cls
        res.dialog_texts = collect_child_texts(dialog.hwnd)[:30]
        res.log_found = harness.log_contains(final_path.name)

        res.close_method = close_dialog_with_no(dialog.hwnd)
        res.ignored_confirmed = harness.wait_ignored_state(str(final_path), True, 1.5)
        if not res.ignored_confirmed:
            res.error = (
                f"点击“否”后 ignored_sources 未出现该路径（close_method={res.close_method}）"
            )

    # 清理本轮创建的测试文件。
    safe_unlink(final_path)

    if not res.timed_out:
        # 删除后，下一次心跳会清理忽略名单；等待它被清理（仅信息性记录）。
        res.ignored_pruned = harness.wait_ignored_state(str(final_path), False, 1.2)
        # 检查有没有多余/残留的询问框。
        pump_messages()
        extra = find_dialogs(harness.proc.pid)
        if extra:
            msg = f"主弹窗关闭后出现多余的询问框（{len(extra)} 个）"
            res.error = f"{res.error}; {msg}" if res.error else msg
            for win in extra:
                close_dialog_with_no(win.hwnd)
            harness.wait_ignored_state(str(final_path), True, 0.3)
    else:
        # 超时后确认是否有迟到弹窗（避免污染下一轮）。
        late_start = time.perf_counter()
        late = wait_for_dialog(harness.proc.pid, 0.35, poll_s, monitor, late_start)
        if late is not None:
            close_dialog_with_no(late.window.hwnd)
            harness.wait_ignored_state(str(final_path), True, 0.5)
            safe_unlink(final_path)
            msg = "超过超时阈值后出现迟到弹窗"
            res.error = f"{res.error}; {msg}" if res.error else msg
        else:
            # 删除文件也可能形成一次目录变化，稳定一下再进入下一轮。
            time.sleep(0.08)

    return res


def percentile(sorted_values: list[float], ratio: float) -> float:
    if not sorted_values:
        raise ValueError("empty")
    index = min(len(sorted_values) - 1, max(0, math.ceil(ratio * len(sorted_values)) - 1))
    return sorted_values[index]


def summarize(results: list[RoundResult]) -> dict:
    latencies = sorted(r.latency_ms for r in results if r.latency_ms is not None)
    summary = {
        "total": len(results),
        "success": sum(1 for r in results if r.success),
        "timeouts": sum(1 for r in results if r.timed_out),
        "errors": sum(1 for r in results if r.error),
        "latencies_ms": latencies,
    }
    if latencies:
        summary.update(
            {
                "min_ms": latencies[0],
                "p50_ms": statistics.median(latencies),
                "mean_ms": sum(latencies) / len(latencies),
                "p95_ms": percentile(latencies, 0.95),
                "max_ms": latencies[-1],
            }
        )
    return summary


def fmt_ms(value: Optional[float]) -> str:
    return "-" if value is None else f"{value:.1f}"


def print_round(result: RoundResult) -> None:
    label = f"[{result.scenario} #{result.round_index}] {result.file_name}"
    if result.round_index == 1:
        print(f"\n--- 场景 {result.scenario} ---")
    print(label)
    print(
        f"  创建耗时={fmt_ms(result.create_ms)}ms，"
        f"弹窗延迟={fmt_ms(result.latency_ms)}ms，"
        f"创建开始→弹窗={fmt_ms(result.total_ms)}ms"
    )
    if result.timed_out:
        print(f"  结果=超时未弹出；日志发现记录={result.log_found}")
    else:
        print(
            f"  事件时间：CREATE={fmt_ms(result.latency_create_ms)}ms，"
            f"SHOW={fmt_ms(result.latency_show_ms)}ms（来源={result.timing_source}）"
        )
        print(
            f"  窗口类={result.dialog_class}，关闭方式={result.close_method}，"
            f"日志发现={result.log_found}，忽略确认={result.ignored_confirmed}，"
            f"忽略清理={result.ignored_pruned}"
        )
        if result.dialog_texts:
            shown = " | ".join(result.dialog_texts[:4])
            print(f"  窗口文本片段：{shown[:240]}")
    if result.error:
        print(f"  错误：{result.error}")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="ST-001：测量自动嗅探从创建新插件到弹出询问框的时间间隔",
    )
    parser.add_argument(
        "--exe",
        default=str(project_root() / "target" / "i686-pc-windows-msvc" / "release" / "War3PluginManager.exe"),
        help="被测 War3PluginManager.exe 路径（默认 release 构建产物；--attach 时忽略）",
    )
    parser.add_argument(
        "--attach",
        action="store_true",
        help="附着到已运行的 War3PluginManager.exe，使用真实配置和真实嗅探目录；不启动新进程",
    )
    parser.add_argument(
        "--pid",
        type=int,
        default=None,
        help="--attach 时指定目标进程 PID（默认自动查找唯一的 War3PluginManager.exe）",
    )
    parser.add_argument(
        "--watch-dir",
        default=None,
        help="--attach 时指定使用配置中的哪个嗅探目录（默认取第一个存在的嗅探目录，优先 Downloads）",
    )
    parser.add_argument(
        "--scenario",
        choices=["direct", "rename", "old-mtime", "all"],
        default="direct",
        help="测试场景：direct=直接写入 .asi；rename=.part 改名 .asi；old-mtime=旧时间戳移入；all=全部（默认 direct）",
    )
    parser.add_argument("--rounds", type=int, default=5, help="每种场景的轮数（默认 5）")
    parser.add_argument("--timeout-ms", type=float, default=5000.0, help="单轮等待弹窗超时毫秒（默认 5000）")
    parser.add_argument("--poll-ms", type=float, default=1.0, help="回退轮询间隔毫秒（默认 1.0；窗口事件为主）")
    parser.add_argument("--max-ms", type=float, default=None, help="可选：弹窗延迟阈值（毫秒），超过则失败")
    parser.add_argument("--json", dest="json_out", default=None, help="可选：将结果写入 JSON 文件")
    parser.add_argument("--keep-temp", action="store_true", help="保留临时目录供调试")
    return parser


def main(argv: Optional[list[str]] = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass

    args = build_parser().parse_args(argv)
    if args.rounds <= 0:
        print("[错误] --rounds 必须大于 0", file=sys.stderr)
        return 2
    if args.timeout_ms <= 0 or args.poll_ms <= 0:
        print("[错误] --timeout-ms 与 --poll-ms 必须大于 0", file=sys.stderr)
        return 2

    exe = Path(args.exe)
    if not exe.is_absolute():
        exe = (Path.cwd() / exe).resolve()

    if find_process_ids({"war3.exe"}):
        print("[错误] 检测到 War3.exe 正在运行，应用会拒绝嗅探弹窗；请先退出游戏。", file=sys.stderr)
        return 2
    if not args.attach and existing_app_instance():
        print(
            "[错误] 检测到已有 War3PluginManager 实例在运行："
            "隔离模式使用全局单实例互斥体，新实例会立即退出；请改用 --attach 附着运行中实例，或先退出应用。",
            file=sys.stderr,
        )
        return 2

    scenarios = ["direct", "rename", "old-mtime"] if args.scenario == "all" else [args.scenario]
    token = f"{int(time.time()) % 100000:05d}_{os.getpid() % 1000:03d}"

    if winmm is not None:
        winmm.timeBeginPeriod(1)
    harness: Optional[Harness] = None
    monitor: Optional[WindowEventMonitor] = None
    all_results: list[RoundResult] = []
    start_error: Optional[str] = None
    cleanup_keep = args.keep_temp
    started = False
    attached_ignored_before: Optional[list[str]] = None

    try:
        print("ST-001 自动嗅探延迟测量" + ("（附着已运行实例）" if args.attach else "（隔离实例）"))
        if args.attach:
            appdata = os.environ.get("APPDATA")
            if not appdata:
                raise RuntimeError("环境变量 APPDATA 为空，无法定位真实配置")
            config_dir = Path(appdata) / "War3PluginManager"
            if not (config_dir / "config.json").is_file():
                raise RuntimeError(f"找不到真实配置文件：{config_dir / 'config.json'}")
            cfg = read_json_retry(config_dir / "config.json", attempts=5)
            if not isinstance(cfg, dict) or not cfg:
                raise RuntimeError(f"真实配置解析失败：{config_dir / 'config.json'}")
            if not cfg.get("auto_sniff", True):
                raise RuntimeError("真实配置中 auto_sniff=false，自动嗅探已关闭；请先在应用「选项」中开启")
            if not cfg.get("ask_on_sniff", True):
                raise RuntimeError("真实配置中 ask_on_sniff=false，不会弹出询问框；请先在应用「选项」中开启“嗅探询问”")

            existing_dirs = configured_watch_dirs(cfg)
            if args.watch_dir:
                chosen = Path(args.watch_dir).resolve()
                if not chosen.is_dir():
                    raise RuntimeError(f"--watch-dir 不存在或不是目录：{chosen}")
                if not any(
                    os.path.normcase(str(chosen)) == os.path.normcase(str(d.resolve()))
                    for d in existing_dirs
                ):
                    raise RuntimeError(
                        f"--watch-dir 不在真实配置的嗅探目录范围内：{chosen}；"
                        f"当前存在的嗅探目录：{[str(d) for d in existing_dirs]}"
                    )
                watch_dir = chosen
            else:
                if not existing_dirs:
                    raise RuntimeError(
                        "真实配置的 watch_roots 展开后没有存在的目录："
                        f"{cfg.get('watch_roots')!r}"
                    )
                preferred = next((d for d in existing_dirs if d.name.casefold() == "downloads"), None)
                watch_dir = preferred or existing_dirs[0]

            candidates = [pid for pid, _ in find_process_ids({"war3pluginmanager.exe"})]
            if args.pid is not None:
                candidates = [p for p in candidates if p == args.pid]
                if not candidates:
                    raise RuntimeError(f"未找到 PID={args.pid} 的 War3PluginManager.exe 进程")
            target: Optional[tuple[int, WindowInfo]] = None
            for candidate_pid in candidates:
                main_wins = [
                    w for w in enum_top_windows(pid=candidate_pid, visible_only=True)
                    if MAIN_TITLE_KEYWORD in w.title
                ]
                if main_wins:
                    target = (candidate_pid, main_wins[0])
                    break
            if target is None:
                raise RuntimeError(
                    "未找到正在运行的 War3PluginManager.exe 主窗口；请先打开应用后再使用 --attach"
                )
            pid, main_win = target
            leftover = find_dialogs(pid)
            if leftover:
                raise RuntimeError(
                    f"目标实例当前已有 {len(leftover)} 个「发现新插件」询问框，请先在界面处理后再试"
                )

            harness = AttachHarness(pid, main_win.hwnd, watch_dir, config_dir)
            attached_ignored_before = list(harness.ignored_sources())
            print("  模式：附着已运行实例（不启动新进程、不写入配置；操作真实嗅探目录）")
            print(f"  目标实例：PID={pid}，主窗口 HWND=0x{main_win.hwnd:X}，标题={main_win.title!r}")
            print(f"  真实配置：{harness.config_path}")
            print(f"  真实嗅探目录：{harness.downloads}")
            if len(existing_dirs) > 1:
                print(f"  该配置存在的其他嗅探目录：{[str(d) for d in existing_dirs if d != watch_dir]}")
            print(f"  当前 ignored_sources 数量：{len(attached_ignored_before)}")
        else:
            harness = Harness(exe)
            print(f"  被测程序：{harness.exe}")
            print(f"  隔离目录：{harness.temp_root}")
            print(f"  嗅探目录：{harness.downloads}")

        print(
            f"  场景：{', '.join(scenarios)} × {args.rounds} 轮；"
            f"单轮超时={args.timeout_ms:g}ms；回退轮询间隔={args.poll_ms:g}ms"
        )
        harness.start()
        started = True
        monitor = WindowEventMonitor(harness.proc.pid)
        monitor.start()
        if monitor.error:
            print(f"  [警告] 窗口事件监听不可用：{monitor.error}；将回退到 EnumWindows 轮询")
        else:
            print(
                f"  窗口事件监听：SetWinEventHook(EVENT_OBJECT_CREATE..EVENT_OBJECT_SHOW, OUTOFCONTEXT) "
                f"已注册（目标 PID={harness.proc.pid}）"
            )
        kind = "目标实例" if args.attach else "测试实例"
        print(f"  {kind} PID={harness.proc.pid}，主窗口 HWND=0x{harness.main_hwnd:X}")

        timeout_s = args.timeout_ms / 1000.0
        poll_s = args.poll_ms / 1000.0
        for scenario in scenarios:
            for round_no in range(1, args.rounds + 1):
                result = execute_round(
                    harness,
                    scenario=scenario,
                    round_no=round_no,
                    token=token,
                    timeout_s=timeout_s,
                    poll_s=poll_s,
                    monitor=monitor,
                )
                all_results.append(result)
                print_round(result)

        if args.attach:
            # 仅删除本次 token 的残留测试文件，并等待生产程序把测试路径从 ignored_sources 清理掉。
            for leftover_file in harness.downloads.glob(f"ST001_lat_{token}_*"):
                safe_unlink(leftover_file)
            cleared = wait_token_ignored_cleared(harness, token, 6.0)
            if cleared:
                print(
                    f"\n[清理] 测试路径已从真实 ignored_sources 清理；"
                    f"当前 ignored_sources 数量：{len(harness.ignored_sources())}"
                )
            else:
                residual = [x for x in harness.ignored_sources() if token in x]
                msg = f"真实 ignored_sources 仍残留测试路径：{residual}"
                print(f"[警告] {msg}", file=sys.stderr)
                if start_error is None:
                    start_error = msg
    except Exception as exc:  # noqa: BLE001 - 脚本边界需输出可读错误
        start_error = f"{type(exc).__name__}: {exc}"
        print(f"[错误] {start_error}", file=sys.stderr)
    finally:
        hook_state = monitor.error if monitor is not None else "not_started"
        window_event_count = len(monitor.events) if monitor is not None else 0
        if monitor is not None:
            monitor.stop()
        if harness is not None:
            harness.close()
            if not args.attach and not started:
                # 启动阶段失败通常无运行进程，仍保留临时目录便于排查。
                cleanup_keep = True
            if cleanup_keep:
                print(f"[保留] 临时目录：{harness.temp_root}")
            else:
                harness.remove_temp()
        if winmm is not None:
            winmm.timeEndPeriod(1)

    summaries: dict[str, dict] = {}
    if all_results:
        print("\n==== 汇总 ====")
        print("场景       成功/总数   min(ms)  p50(ms)  mean(ms)  p95(ms)  max(ms)  超时")
        for scenario in scenarios:
            subset = [r for r in all_results if r.scenario == scenario]
            if not subset:
                continue
            summary = summarize(subset)
            summaries[scenario] = summary
            if "min_ms" in summary:
                print(
                    f"{scenario:<11}{summary['success']}/{summary['total']:<8}"
                    f"{summary['min_ms']:>8.1f} {summary['p50_ms']:>8.1f} "
                    f"{summary['mean_ms']:>8.1f} {summary['p95_ms']:>8.1f} "
                    f"{summary['max_ms']:>8.1f}  {summary['timeouts']}"
                )
            else:
                print(
                    f"{scenario:<11}{summary['success']}/{summary['total']:<8}"
                    f"{'-':>8} {'-':>8} {'-':>8} {'-':>8} {'-':>8}  {summary['timeouts']}"
                )

    passed = (
        start_error is None
        and bool(all_results)
        and all(r.success for r in all_results)
    )
    threshold_failures: list[str] = []
    if args.max_ms is not None and all_results:
        for r in all_results:
            if r.latency_ms is not None and r.latency_ms > args.max_ms:
                threshold_failures.append(f"{r.scenario}#{r.round_index}={r.latency_ms:.1f}ms")
        if threshold_failures:
            passed = False
            print(
                f"[失败] 超过阈值 {args.max_ms:g}ms：" + ", ".join(threshold_failures),
                file=sys.stderr,
            )

    if all_results:
        print(f"\n结论：{'通过' if passed else '未通过'}")
    elif start_error:
        print(f"\n结论：未执行（{start_error}）")

    if args.json_out:
        report = {
            "mode": "attach" if args.attach else "isolated",
            "exe": str(harness.exe) if harness is not None and getattr(harness, "exe", None) else None,
            "pid": harness.proc.pid if harness is not None else None,
            "config_path": str(harness.config_path) if harness is not None else None,
            "watch_dir": str(harness.downloads) if harness is not None else None,
            "scenario": args.scenario,
            "rounds": args.rounds,
            "timeout_ms": args.timeout_ms,
            "poll_ms": args.poll_ms,
            "max_ms": args.max_ms,
            "temp_root": str(harness.temp_root) if harness is not None else None,
            "temp_removed": (not cleanup_keep) if harness is not None else True,
            "passed": passed,
            "error": start_error,
            "window_event_hook": hook_state,
            "window_events_captured": window_event_count,
            "results": [asdict(r) for r in all_results],
            "summary": summaries,
        }
        out_path = Path(args.json_out)
        if out_path.parent and not out_path.parent.exists():
            out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
