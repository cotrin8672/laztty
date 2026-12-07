# Win32 private desktop and compositor capture for WebView GUI checks.

import ctypes as ct
import msvcrt
import os
import subprocess
import threading
import time
from ctypes import wintypes as wt
from uuid import uuid4

from PIL import Image

DESKTOP_RIGHTS = 0x00C7  # DESKTOP_SWITCHDESKTOP is deliberately absent.
WAIT_TIMEOUT = 258


def api(dll, name, returned, *params):
    fn = getattr(dll, name)
    fn.restype = returned
    fn.argtypes = list(params)
    return fn


class Startup(ct.Structure):
    _fields_ = [("cb", wt.DWORD), ("reserved", wt.LPWSTR), ("desktop", wt.LPWSTR),
                ("title", wt.LPWSTR)]
    _fields_ += [(name, wt.DWORD) for name in ["x", "y", "xs", "ys", "xc", "yc", "fill", "flags"]]
    _fields_ += [("show", wt.WORD), ("count", wt.WORD), ("bytes", ct.c_void_p),
                 ("stdin", wt.HANDLE), ("stdout", wt.HANDLE), ("stderr", wt.HANDLE)]


class Process(ct.Structure):
    _fields_ = [("process", wt.HANDLE), ("thread", wt.HANDLE), ("pid", wt.DWORD),
                ("tid", wt.DWORD)]


class GuiThreadInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("flags", wt.DWORD)]
    _fields_ += [(name, wt.HWND) for name in ["active", "focus", "capture", "menu", "move", "caret"]]
    _fields_ += [("caret_rect", wt.RECT)]


class BitmapInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("width", wt.LONG), ("height", wt.LONG),
                ("planes", wt.WORD), ("bits", wt.WORD)]
    _fields_ += [(name, wt.DWORD) for name in ["compression", "image_size", "xppm", "yppm", "used", "important"]]


u = ct.WinDLL("user32", use_last_error=True)
k = ct.WinDLL("kernel32", use_last_error=True)
g = ct.WinDLL("gdi32", use_last_error=True)
WindowEnum = ct.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
create_process = api(k, "CreateProcessW", wt.BOOL, wt.LPCWSTR, wt.LPWSTR, ct.c_void_p, ct.c_void_p,
                     wt.BOOL, wt.DWORD, ct.c_void_p, wt.LPCWSTR, ct.POINTER(Startup), ct.POINTER(Process))
wait_process = api(k, "WaitForSingleObject", wt.DWORD, wt.HANDLE, wt.DWORD)
exit_code = api(k, "GetExitCodeProcess", wt.BOOL, wt.HANDLE, ct.POINTER(wt.DWORD))
terminate = api(k, "TerminateProcess", wt.BOOL, wt.HANDLE, wt.UINT)
close_handle = api(k, "CloseHandle", wt.BOOL, wt.HANDLE)
current_thread = api(k, "GetCurrentThreadId", wt.DWORD)
create_desktop = api(u, "CreateDesktopW", wt.HANDLE, wt.LPCWSTR, ct.c_void_p, ct.c_void_p,
                     wt.DWORD, wt.DWORD, ct.c_void_p)
close_desktop = api(u, "CloseDesktop", wt.BOOL, wt.HANDLE)
input_desktop = api(u, "OpenInputDesktop", wt.HANDLE, wt.DWORD, wt.BOOL, wt.DWORD)
set_thread_desktop = api(u, "SetThreadDesktop", wt.BOOL, wt.HANDLE)
station = api(u, "GetProcessWindowStation", wt.HANDLE)
user_object = api(u, "GetUserObjectInformationW", wt.BOOL, wt.HANDLE, ct.c_int, ct.c_void_p,
                  wt.DWORD, ct.POINTER(wt.DWORD))
enum_desktop = api(u, "EnumDesktopWindows", wt.BOOL, wt.HANDLE, WindowEnum, wt.LPARAM)
owner = api(u, "GetWindowThreadProcessId", wt.DWORD, wt.HWND, ct.POINTER(wt.DWORD))
window_class = api(u, "GetClassNameW", ct.c_int, wt.HWND, wt.LPWSTR, ct.c_int)
thread_dpi = api(u, "SetThreadDpiAwarenessContext", wt.HANDLE, wt.HANDLE)
client_to_screen = api(u, "ClientToScreen", wt.BOOL, wt.HWND, ct.POINTER(wt.POINT))
client_rect = api(u, "GetClientRect", wt.BOOL, wt.HWND, ct.POINTER(wt.RECT))
map_key = api(u, "MapVirtualKeyW", wt.UINT, wt.UINT, wt.UINT)
window_rect = api(u, "GetWindowRect", wt.BOOL, wt.HWND, ct.POINTER(wt.RECT))
window_pos = api(u, "SetWindowPos", wt.BOOL, wt.HWND, wt.HWND, *([ct.c_int] * 4), wt.UINT)
gui_info = api(u, "GetGUIThreadInfo", wt.BOOL, wt.DWORD, ct.POINTER(GuiThreadInfo))
attach_thread = api(u, "AttachThreadInput", wt.BOOL, wt.DWORD, wt.DWORD, wt.BOOL)
set_active = api(u, "SetActiveWindow", wt.HWND, wt.HWND)
set_focus = api(u, "SetFocus", wt.HWND, wt.HWND)
peek = api(u, "PeekMessageW", wt.BOOL, ct.POINTER(wt.MSG), wt.HWND, wt.UINT, wt.UINT, wt.UINT)
post = api(u, "PostMessageW", wt.BOOL, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM)
send = api(u, "SendMessageTimeoutW", ct.c_ssize_t, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM,
           wt.UINT, wt.UINT, ct.POINTER(ct.c_size_t))
print_window = api(u, "PrintWindow", wt.BOOL, wt.HWND, wt.HDC, wt.UINT)
create_dc = api(g, "CreateCompatibleDC", wt.HDC, wt.HDC)
delete_dc = api(g, "DeleteDC", wt.BOOL, wt.HDC)
create_dib = api(g, "CreateDIBSection", wt.HANDLE, wt.HDC, ct.POINTER(BitmapInfo), wt.UINT,
                 ct.POINTER(ct.c_void_p), wt.HANDLE, wt.DWORD)
select_object = api(g, "SelectObject", wt.HANDLE, wt.HDC, wt.HANDLE)
delete_object = api(g, "DeleteObject", wt.BOOL, wt.HANDLE)


def object_name(handle):
    name = ct.create_unicode_buffer(128)
    assert handle and user_object(handle, 2, name, ct.sizeof(name), None), ct.WinError(ct.get_last_error())
    return name.value


def input_desktop_name():
    handle = input_desktop(0, False, 1)
    try:
        return object_name(handle)
    finally:
        if handle:
            close_desktop(handle)


def packed(x, y):
    return (x & 0xFFFF) | (y & 0xFFFF) << 16


class PrivateWindow:
    def __init__(self, binary, case, port, active_desktop):
        if not __debug__:
            raise RuntimeError("Run the private desktop check without Python optimization")
        self.process = Process()
        self.hwnd = None
        name = f"laztty_webview_{uuid4().hex}"
        assert name != active_desktop
        self.desktop = create_desktop(name, None, None, 0, DESKTOP_RIGHTS, None)
        assert self.desktop, ct.WinError(ct.get_last_error())
        self.desktop_name = name
        try:
            startup = Startup(ct.sizeof(Startup))
            startup.desktop = f"{object_name(station())}\\{name}"
            startup.flags = 0x100  # STARTF_USESTDHANDLES.
            env = dict(os.environ, LOCALAPPDATA=str(case), WEBVIEW2_USER_DATA_FOLDER=str(case / "profile"),
                       WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=
                       f"--remote-debugging-port={port} --remote-debugging-address=127.0.0.1")
            env.pop("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", None)
            env.pop("ORZMA_SOCK", None)
            env.pop("ORZMA_TOKEN", None)
            entries = (f"{key}={env[key]}" for key in sorted(env, key=str.upper))
            environment = ct.create_unicode_buffer("\0".join(entries) + "\0\0")
            launch = [str(binary), "--config-file", str(case / "laztty.ts")]
            command = ct.create_unicode_buffer(subprocess.list2cmdline(launch))
            with (case / "process.log").open("wb") as log, open(os.devnull, "rb") as null:
                startup.stdin = msvcrt.get_osfhandle(null.fileno())
                startup.stdout = startup.stderr = msvcrt.get_osfhandle(log.fileno())
                for handle in (startup.stdin, startup.stdout):
                    os.set_handle_inheritable(handle, True)
                assert create_process(str(binary), command, None, None, True, 0x08000400,
                                      ct.cast(environment, ct.c_void_p), str(case),
                                      ct.byref(startup), ct.byref(self.process)), ct.WinError(ct.get_last_error())
            self.hwnd = self.until(self.owned_window, "one LazttyWindow on the private desktop")
            self.thread = owner(self.hwnd, None)
            assert object_name(self.desktop) == name
            assert input_desktop_name() == active_desktop
        except BaseException:
            self.close()
            raise

    def owned_window(self):
        matches = []

        @WindowEnum
        def visit(candidate, _unused):
            pid = wt.DWORD()
            owner(candidate, ct.byref(pid))
            if pid.value == self.process.pid:
                name = ct.create_unicode_buffer(128)
                window_class(candidate, name, len(name))
                if name.value == "LazttyWindow":
                    matches.append(candidate)
            return True

        enum_desktop(self.desktop, visit, 0)
        return matches[0] if len(matches) == 1 else None

    def until(self, predicate, description, timeout=12):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            assert wait_process(self.process.process, 0) == WAIT_TIMEOUT, f"Exited before {description}"
            value = predicate()
            if value:
                return value
            time.sleep(0.04)
        raise AssertionError(f"Timed out waiting for {description}")

    def on_private_desktop(self, action):
        answer = []

        def run():
            try:
                assert set_thread_desktop(self.desktop), ct.WinError(ct.get_last_error())
                answer.append((True, action()))
            except (AssertionError, OSError) as error:
                answer.append((False, error))

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        thread.join(3)
        assert answer, "The private-desktop focus query timed out"
        success, result = answer[0]
        if not success:
            raise result
        return result

    def focus(self):
        def read():
            state = GuiThreadInfo(ct.sizeof(GuiThreadInfo))
            assert gui_info(self.thread, ct.byref(state)), ct.WinError(ct.get_last_error())
            return state.focus

        return self.on_private_desktop(read)

    def focus_terminal(self):
        assert self.owned_window() == self.hwnd

        def focus():
            msg = wt.MSG()
            peek(ct.byref(msg), None, 0, 0, 0)
            caller = current_thread()
            assert attach_thread(caller, self.thread, True), ct.WinError(ct.get_last_error())
            try:
                set_active(self.hwnd)
                set_focus(self.hwnd)
            finally:
                attach_thread(caller, self.thread, False)

        self.on_private_desktop(focus)
        assert self.focus() == self.hwnd, "Private focus did not reach the owned terminal"

    def message(self, what, wp=0, lp=0):
        assert self.owned_window() == self.hwnd
        assert send(self.hwnd, what, wp, lp, 2, 1000, None), ct.WinError(ct.get_last_error())

    def click(self, point):
        lp = packed(*point)
        messages = ((0x0200, 0), (0x0201, 1), (0x0202, 0))
        for msg, mask in messages:
            self.message(msg, mask, lp)
        return [msg for msg, _ in messages]

    def key(self, vk):
        scan = map_key(vk, 0)
        assert scan
        self.message(0x0100, vk, 1 | scan << 16)
        self.message(0x0101, vk, 1 | scan << 16 | 3 << 30)

    def wheel(self, point, ticks):
        return self.wheel_delta(point, ticks * 120)

    def wheel_delta(self, point, delta, flags=0):
        assert -32768 <= delta <= 32767
        self.message(0x0200, 0, packed(*point))
        screen = wt.POINT(*point)
        assert client_to_screen(self.hwnd, ct.byref(screen))
        self.message(0x020A, ((delta & 0xFFFF) << 16) | flags, packed(screen.x, screen.y))
        return [0x0200, 0x020A]

    def client_size(self):
        assert self.owned_window() == self.hwnd
        rect = wt.RECT()
        assert client_rect(self.hwnd, ct.byref(rect)), ct.WinError(ct.get_last_error())
        return rect.right, rect.bottom

    def resize(self, width, height):
        old_width, old_height = self.client_size()
        outer = wt.RECT()
        assert window_rect(self.hwnd, ct.byref(outer)), ct.WinError(ct.get_last_error())
        outer_width = outer.right - outer.left - old_width + width
        outer_height = outer.bottom - outer.top - old_height + height
        assert window_pos(self.hwnd, None, 0, 0, outer_width, outer_height, 0x0016), ct.WinError(ct.get_last_error())
        self.until(lambda: self.client_size() == (width, height), "requested client size")

    def capture(self):
        width, height = self.client_size()
        info = BitmapInfo(ct.sizeof(BitmapInfo), width, -height, 1, 32, 0)
        memory = ct.c_void_p()
        dc = create_dc(None)
        assert dc
        bitmap = create_dib(dc, ct.byref(info), 0, ct.byref(memory), None, 0)
        if not bitmap:
            delete_dc(dc)
            raise ct.WinError(ct.get_last_error())
        old = select_object(dc, bitmap)
        try:
            assert print_window(self.hwnd, dc, 3), ct.WinError(ct.get_last_error())
            return Image.frombytes("RGB", (width, height), ct.string_at(memory, width * height * 4),
                                   "raw", "BGRX")
        finally:
            select_object(dc, old)
            delete_object(bitmap)
            delete_dc(dc)

    def close(self):
        stopped = None
        if self.process.process:
            if wait_process(self.process.process, 0) == WAIT_TIMEOUT:
                if self.hwnd and self.owned_window() == self.hwnd:
                    post(self.hwnd, 0x0010, 0, 0)
                if wait_process(self.process.process, 2500) == WAIT_TIMEOUT:
                    terminate(self.process.process, 1)
                    wait_process(self.process.process, 2500)
            code = wt.DWORD()
            if exit_code(self.process.process, ct.byref(code)):
                stopped = code.value
            close_handle(self.process.thread)
            close_handle(self.process.process)
            self.process = Process()
        if self.desktop:
            close_desktop(self.desktop)
            self.desktop = None
        return stopped
