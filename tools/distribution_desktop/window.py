"""Launch, drive and capture the owned window on a separate Windows desktop."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import ctypes as ct
import msvcrt
import os
from pathlib import Path
import subprocess
import threading
import time
from ctypes import wintypes as wt
from uuid import uuid4

from PIL import Image, ImageChops
import psutil

from distribution_desktop.pointer_evidence import (
    align_cursor_with_retry, enable_native_pointer_log, use_hosted_cursor_alignment,
)
from win32_harness import ProbeTimeout, timeout_scale


def api(dll, name, result, *params):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = params
    return function


def check(value):
    if not value:
        raise ct.WinError(ct.get_last_error())
    return value


class StartupInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("reserved", wt.LPWSTR), ("desktop", wt.LPWSTR),
                ("title", wt.LPWSTR)]
    _fields_ += [(name, wt.DWORD) for name in
                 ("x", "y", "width", "height", "columns", "rows", "fill", "flags")]
    _fields_ += [("show", wt.WORD), ("reserved_count", wt.WORD), ("reserved_bytes", ct.c_void_p),
                 ("stdin", wt.HANDLE), ("stdout", wt.HANDLE), ("stderr", wt.HANDLE)]


class ProcessInfo(ct.Structure):
    _fields_ = [("process", wt.HANDLE), ("thread", wt.HANDLE), ("pid", wt.DWORD), ("tid", wt.DWORD)]


class GuiThreadInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("flags", wt.DWORD)]
    _fields_ += [(name, wt.HWND) for name in ("active", "focus", "capture", "menu", "move", "caret")]
    _fields_ += [("caret_rect", wt.RECT)]


class BitmapInfo(ct.Structure):
    _fields_ = [("size", wt.DWORD), ("width", wt.LONG), ("height", wt.LONG),
                ("planes", wt.WORD), ("bits", wt.WORD)]
    _fields_ += [(name, wt.DWORD) for name in
                 ("compression", "image_size", "xppm", "yppm", "used", "important")]


user32 = ct.WinDLL("user32", use_last_error=True)
kernel32 = ct.WinDLL("kernel32", use_last_error=True)
gdi32 = ct.WinDLL("gdi32", use_last_error=True)
WindowEnum = ct.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
create_process = api(kernel32, "CreateProcessW", wt.BOOL, wt.LPCWSTR, wt.LPWSTR, ct.c_void_p,
                     ct.c_void_p, wt.BOOL, wt.DWORD, ct.c_void_p, wt.LPCWSTR,
                     ct.POINTER(StartupInfo), ct.POINTER(ProcessInfo))
wait_process = api(kernel32, "WaitForSingleObject", wt.DWORD, wt.HANDLE, wt.DWORD)
get_exit_code = api(kernel32, "GetExitCodeProcess", wt.BOOL, wt.HANDLE, ct.POINTER(wt.DWORD))
terminate = api(kernel32, "TerminateProcess", wt.BOOL, wt.HANDLE, wt.UINT)
close_handle = api(kernel32, "CloseHandle", wt.BOOL, wt.HANDLE)
current_thread = api(kernel32, "GetCurrentThreadId", wt.DWORD)
create_desktop = api(user32, "CreateDesktopW", wt.HANDLE, wt.LPCWSTR, ct.c_void_p, ct.c_void_p,
                     wt.DWORD, wt.DWORD, ct.c_void_p)
close_desktop = api(user32, "CloseDesktop", wt.BOOL, wt.HANDLE)
open_input_desktop = api(user32, "OpenInputDesktop", wt.HANDLE, wt.DWORD, wt.BOOL, wt.DWORD)
set_thread_desktop = api(user32, "SetThreadDesktop", wt.BOOL, wt.HANDLE)
window_station = api(user32, "GetProcessWindowStation", wt.HANDLE)
user_object = api(user32, "GetUserObjectInformationW", wt.BOOL, wt.HANDLE, ct.c_int, ct.c_void_p,
                  wt.DWORD, ct.POINTER(wt.DWORD))
enum_desktop = api(user32, "EnumDesktopWindows", wt.BOOL, wt.HANDLE, WindowEnum, wt.LPARAM)
owner = api(user32, "GetWindowThreadProcessId", wt.DWORD, wt.HWND, ct.POINTER(wt.DWORD))
window_class = api(user32, "GetClassNameW", ct.c_int, wt.HWND, wt.LPWSTR, ct.c_int)
set_thread_dpi = api(user32, "SetThreadDpiAwarenessContext", wt.HANDLE, wt.HANDLE)
system_parameters = api(user32, "SystemParametersInfoW", wt.BOOL, wt.UINT, wt.UINT, ct.c_void_p, wt.UINT)
window_dpi = api(user32, "GetDpiForWindow", wt.UINT, wt.HWND)
client_to_screen = api(user32, "ClientToScreen", wt.BOOL, wt.HWND, ct.POINTER(wt.POINT))
client_rect = api(user32, "GetClientRect", wt.BOOL, wt.HWND, ct.POINTER(wt.RECT))
map_key = api(user32, "MapVirtualKeyW", wt.UINT, wt.UINT, wt.UINT)
gui_info = api(user32, "GetGUIThreadInfo", wt.BOOL, wt.DWORD, ct.POINTER(GuiThreadInfo))
is_child = api(user32, "IsChild", wt.BOOL, wt.HWND, wt.HWND)
attach_thread = api(user32, "AttachThreadInput", wt.BOOL, wt.DWORD, wt.DWORD, wt.BOOL)
set_active = api(user32, "SetActiveWindow", wt.HWND, wt.HWND)
set_focus = api(user32, "SetFocus", wt.HWND, wt.HWND)
peek = api(user32, "PeekMessageW", wt.BOOL, ct.POINTER(wt.MSG), wt.HWND, wt.UINT, wt.UINT, wt.UINT)
post = api(user32, "PostMessageW", wt.BOOL, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM)
send = api(user32, "SendMessageTimeoutW", ct.c_ssize_t, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM,
           wt.UINT, wt.UINT, ct.POINTER(ct.c_size_t))
print_window = api(user32, "PrintWindow", wt.BOOL, wt.HWND, wt.HDC, wt.UINT)
create_dc = api(gdi32, "CreateCompatibleDC", wt.HDC, wt.HDC)
delete_dc = api(gdi32, "DeleteDC", wt.BOOL, wt.HDC)
create_dib = api(gdi32, "CreateDIBSection", wt.HANDLE, wt.HDC, ct.POINTER(BitmapInfo), wt.UINT,
                 ct.POINTER(ct.c_void_p), wt.HANDLE, wt.DWORD)
gdi_flush = api(gdi32, "GdiFlush", wt.BOOL)
select_object = api(gdi32, "SelectObject", wt.HANDLE, wt.HDC, wt.HANDLE)
delete_object = api(gdi32, "DeleteObject", wt.BOOL, wt.HANDLE)

DESKTOP_RIGHTS = 0x00C7  # Excludes DESKTOP_SWITCHDESKTOP.
DESKTOP_SWITCHDESKTOP = 0x100
WAIT_TIMEOUT = 258
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_MOUSEWHEEL = 0x020A
SPI_GETCLIENTAREAANIMATION = 0x1042
SPI_SETCLIENTAREAANIMATION = 0x1043


def object_name(handle):
    name = ct.create_unicode_buffer(128)
    check(user_object(handle, 2, name, ct.sizeof(name), None))
    return name.value


def input_desktop_name():
    handle = check(open_input_desktop(0, False, 1))
    try:
        return object_name(handle)
    finally:
        close_desktop(handle)


def file_version(path):
    version = ct.WinDLL("version", use_last_error=True)
    size = api(version, "GetFileVersionInfoSizeW", wt.DWORD, wt.LPCWSTR, ct.POINTER(wt.DWORD))
    read = api(version, "GetFileVersionInfoW", wt.BOOL, wt.LPCWSTR, wt.DWORD, wt.DWORD, ct.c_void_p)
    query = api(version, "VerQueryValueW", wt.BOOL, ct.c_void_p, wt.LPCWSTR,
                ct.POINTER(ct.c_void_p), ct.POINTER(wt.UINT))
    count = check(size(str(path), None))
    data = ct.create_string_buffer(count)
    check(read(str(path), 0, count, data))
    fixed = ct.c_void_p()
    length = wt.UINT()
    check(query(data, "\\", ct.byref(fixed), ct.byref(length)))
    signature, _, ms, ls = (wt.DWORD * 4).from_address(fixed.value)
    if signature != 0xFEEF04BD:
        raise RuntimeError(f"Invalid fixed version resource in {path}")
    return f"{ms >> 16}.{ms & 0xFFFF}.{ls >> 16}.{ls & 0xFFFF}"


def pack_point(x, y):
    return (x & 0xFFFF) | ((y & 0xFFFF) << 16)


def bounds(frame, color):
    masks = [channel.point([255 if abs(level - target) <= 3 else 0 for level in range(256)])
             for channel, target in zip(frame.split(), color)]
    return ImageChops.multiply(ImageChops.multiply(masks[0], masks[1]), masks[2]).getbbox()


def child_processes(pid):
    try:
        return psutil.Process(pid).children(recursive=True)
    except psutil.NoSuchProcess:
        return []


def cef_profile(process, case):
    """Identify a broker by its disposable profile, not by executable name alone."""
    try:
        if process.name().casefold() != "laztty-cef.exe":
            return None
        if not Path(process.exe()).resolve().is_relative_to(case.resolve()):
            return None
        if any(arg.startswith("--type=") for arg in process.cmdline()):
            return None
        directory = process.environ().get("LAZTTY_CEF_PROFILE")
        if directory:
            profile = Path(directory).resolve()
            root = case.resolve() / "laztty" / "offline-webviews"
            if (profile.name == "profile" and profile.parent.name.startswith("attach-")
                    and profile.parent.parent == root):
                return profile
    except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
        pass
    return None


def cef_broker(window, case):
    candidates = [(child, profile) for child in psutil.Process(window.pid).children()
                  if (profile := cef_profile(child, case)) and profile.is_dir()]
    if len(candidates) != 1:
        raise RuntimeError(f"Expected one private CEF broker for GUI {window.pid}, found {candidates}")
    broker, profile = candidates[0]
    expected = Path(psutil.Process(window.pid).exe()).with_name("cef") / "laztty-cef.exe"
    if not expected.samefile(broker.exe()):
        raise RuntimeError(f"Expected CEF broker {expected}, found {broker.exe()}")
    return broker, profile


def private_webviews(case):
    # Keep the old profile match for benchmarks against WebView2 baselines.
    processes = set()
    root = case.resolve()
    for process in psutil.process_iter(["name"]):
        if process.info["name"] == "laztty-cef.exe" and cef_profile(process, case):
            processes.add(process)
            try:
                processes.update(process.children(recursive=True))
            except psutil.NoSuchProcess:
                pass
            continue
        if process.info["name"] != "msedgewebview2.exe":
            continue
        try:
            for arg in process.cmdline():
                if not arg.startswith("--user-data-dir="):
                    continue
                profile = Path(arg.removeprefix("--user-data-dir=").strip('"')).resolve()
                if profile.is_relative_to(root):
                    processes.add(process)
                    processes.update(process.children(recursive=True))
                break
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            continue
    return processes


def reap(children):
    _, pending = psutil.wait_procs(children, timeout=5)
    for process in pending:
        try:
            process.kill()
        except psutil.NoSuchProcess:
            pass
    _, pending = psutil.wait_procs(pending, timeout=3)
    if pending:
        raise RuntimeError(f"Test window descendants did not exit: {[process.pid for process in pending]}")


def client_area_animations():
    enabled = wt.BOOL()
    check(system_parameters(SPI_GETCLIENTAREAANIMATION, 0, ct.byref(enabled), 0))
    return bool(enabled.value)


@contextmanager
def enable_client_area_animations():
    previous = client_area_animations()
    if not previous:
        # Set the session value without writing the user profile or broadcasting a change.
        check(system_parameters(SPI_SETCLIENTAREAANIMATION, 0, ct.c_void_p(1), 0))
    try:
        if not client_area_animations():
            raise RuntimeError("Could not enable Windows client area animations for the test")
        yield
    finally:
        if not previous:
            check(system_parameters(SPI_SETCLIENTAREAANIMATION, 0, None, 0))


def start_on_desktop(process, desktop_name, binary, launch, case, env, log_path):
    startup = StartupInfo(ct.sizeof(StartupInfo))
    startup.desktop = f"{object_name(window_station())}\\{desktop_name}"
    startup.flags = 0x100  # STARTF_USESTDHANDLES
    entries = (f"{key}={env[key]}" for key in sorted(env, key=str.upper))
    environment = ct.create_unicode_buffer("\0".join(entries) + "\0\0")
    command = ct.create_unicode_buffer(subprocess.list2cmdline(launch))
    with log_path.open("wb") as log, open(os.devnull, "rb") as null:
        startup.stdin = msvcrt.get_osfhandle(null.fileno())
        startup.stdout = startup.stderr = msvcrt.get_osfhandle(log.fileno())
        os.set_handle_inheritable(startup.stdin, True)
        os.set_handle_inheritable(startup.stdout, True)
        # Match session_pipe::launch for the managed server. CREATE_NO_WINDOW
        # would give the console-subsystem binary a hidden conhost child even
        # before recovery has started any shell.
        flags = (subprocess.DETACHED_PROCESS if launch[1:2] == ["__session-server"]
                 else subprocess.CREATE_NO_WINDOW)
        check(create_process(str(binary), command, None, None, True, flags | 0x400,  # CREATE_UNICODE_ENVIRONMENT
                             environment, str(case), ct.byref(startup), ct.byref(process)))


def capture_client(hwnd):
    rect = wt.RECT()
    check(client_rect(hwnd, ct.byref(rect)))
    width, height = rect.right, rect.bottom
    info = BitmapInfo(ct.sizeof(BitmapInfo), width, -height, 1, 32, 0)
    memory = ct.c_void_p()
    dc = check(create_dc(None))
    try:
        bitmap = check(create_dib(dc, ct.byref(info), 0, ct.byref(memory), None, 0))
        try:
            previous = check(select_object(dc, bitmap))
            try:
                # PW_CLIENTONLY | PW_RENDERFULLCONTENT
                check(print_window(hwnd, dc, 3))
                # CreateDIBSection requires synchronization before reading the
                # shared bitmap bits directly, even after PrintWindow returns.
                check(gdi_flush())
                return Image.frombytes("RGB", (width, height),
                                       ct.string_at(memory, width * height * 4), "raw", "BGRX")
            finally:
                select_object(dc, previous)
        finally:
            delete_object(bitmap)
    finally:
        delete_dc(dc)


def private_environment(case, port, *, webview_profile_override=True):
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
    env["LOCALAPPDATA"] = str(case)
    if webview_profile_override:
        env["WEBVIEW2_USER_DATA_FOLDER"] = str(case / "profile")
    return env


class PrivateWindow:
    def __init__(self, binary, case, log_path, port, *, arguments=(), desktop_name=None,
                 input_trace=None, trace_filter="warn", webview_profile_override=True, environment=None):
        self.process = ProcessInfo()
        self.hwnd = None
        # CreateDesktopW opens another handle when the server already owns this desktop.
        self.desktop_name = desktop_name or f"laztty_verification_{uuid4().hex}"
        self.desktop = check(create_desktop(self.desktop_name, None, None, 0, DESKTOP_RIGHTS, None))
        try:
            env = (private_environment(case, port, webview_profile_override=webview_profile_override)
                   if environment is None else dict(environment))
            if input_trace is not None:
                enable_native_pointer_log(env, input_trace, base_filter=trace_filter)
            launch = [str(binary), *arguments, "--config-file", str(case / "laztty.ts")]
            start_on_desktop(self.process, self.desktop_name, binary, launch, case, env, log_path)
            self.hwnd = self.until(self.owned_window, "LazttyWindow on the private desktop")
            self.thread_id = check(owner(self.hwnd, None))
        except BaseException:
            self.close()
            raise

    @property
    def pid(self):
        return self.process.pid

    def owned_window(self):
        windows = []

        @WindowEnum
        def visit(candidate, _):
            pid = wt.DWORD()
            owner(candidate, ct.byref(pid))
            if pid.value == self.pid:
                name = ct.create_unicode_buffer(128)
                window_class(candidate, name, len(name))
                if name.value == "LazttyWindow":
                    windows.append(candidate)
            return True

        ct.set_last_error(0)
        if not enum_desktop(self.desktop, visit, 0) and ct.get_last_error():
            raise ct.WinError(ct.get_last_error())
        return windows[0] if len(windows) == 1 else None

    def until(self, predicate, description, timeout=12):
        deadline = time.monotonic() + timeout * timeout_scale()
        while time.monotonic() < deadline:
            if wait_process(self.process.process, 0) != WAIT_TIMEOUT:
                raise RuntimeError(f"Laztty exited before {description}")
            result = predicate()
            if result:
                return result
            time.sleep(0.02)
        raise ProbeTimeout(f"Timed out waiting for {description}")

    def require_owner(self):
        if self.owned_window() != self.hwnd:
            raise RuntimeError("The test no longer owns its Laztty window")

    def focus_terminal(self):
        self.require_owner()
        errors = []

        def focus():
            try:
                check(set_thread_desktop(self.desktop))
                # AttachThreadInput requires an initialized message queue in both threads.
                peek(ct.byref(wt.MSG()), None, 0, 0, 0)
                caller = current_thread()
                check(attach_thread(caller, self.thread_id, True))
                try:
                    set_active(self.hwnd)
                    set_focus(self.hwnd)
                finally:
                    check(attach_thread(caller, self.thread_id, False))
                state = GuiThreadInfo(ct.sizeof(GuiThreadInfo))
                check(gui_info(self.thread_id, ct.byref(state)))
                if state.focus != self.hwnd:
                    raise RuntimeError("Focus did not reach the owned window on the private desktop")
            except Exception as error:
                errors.append(error)

        thread = threading.Thread(target=focus, daemon=True)
        thread.start()
        thread.join(3)
        if thread.is_alive():
            raise RuntimeError("Timed out focusing the private desktop window")
        if errors:
            raise errors[0]

    def message(self, message, wparam=0, lparam=0):
        self.require_owner()
        check(send(self.hwnd, message, wparam, lparam, 2, 1000, None))

    def click(self, point):
        messages = (WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP)
        self.require_owner()
        # Queue a complete gesture. Synchronous sends on the private desktop
        # can interleave a synthetic pointer leave before the press.
        for message in messages:
            check(post(self.hwnd, message, int(message == WM_LBUTTONDOWN), pack_point(*point)))
        return messages

    def aligned_click(self, enabled, *, after=None):
        return self.aligned_pointer(enabled, self.click, after=after)

    @contextmanager
    def aligned_pointer(self, enabled, gesture, *, after=None):
        if not use_hosted_cursor_alignment(enabled):
            if after is not None:
                raise RuntimeError("A hosted pointer callback requires the isolated input desktop")
            yield gesture
            return
        self.require_owner()
        original_name = input_desktop_name()
        if not self.desktop_name.startswith("laztty_verification_") or self.desktop_name == original_name:
            raise RuntimeError("Expected this test's initially inactive desktop")
        switch = api(user32, "SwitchDesktop", wt.BOOL, wt.HANDLE)
        open_desktop = api(user32, "OpenDesktopW", wt.HANDLE, wt.LPCWSTR, wt.DWORD, wt.BOOL, wt.DWORD)
        set_cursor = api(user32, "SetCursorPos", wt.BOOL, ct.c_int, ct.c_int)
        get_cursor = api(user32, "GetCursorPos", wt.BOOL, ct.POINTER(wt.POINT))
        from_point = api(user32, "WindowFromPoint", wt.HWND, wt.POINT)
        root = api(user32, "GetAncestor", wt.HWND, wt.HWND, wt.UINT)
        previous = wt.POINT()
        check(get_cursor(ct.byref(previous)))
        original = check(open_input_desktop(0, False, DESKTOP_SWITCHDESKTOP))
        target = None
        active = False
        try:
            target = check(open_desktop(self.desktop_name, 0, False, DESKTOP_SWITCHDESKTOP))
            check(switch(target))
            active = True
            self.focus_terminal()

            def read_cursor():
                cursor = wt.POINT()
                check(get_cursor(ct.byref(cursor)))
                return (cursor.x, cursor.y)

            def align_and_post(point):
                check(set_thread_desktop(self.desktop))
                check(set_thread_dpi(ct.c_void_p(-4)))
                self.require_owner()
                screen = wt.POINT(*point)
                check(client_to_screen(self.hwnd, ct.byref(screen)))
                if input_desktop_name() != self.desktop_name or root(from_point(screen), 2) != self.hwnd:
                    raise RuntimeError("Cursor alignment target is not the owned window on the test input desktop")
                align_cursor_with_retry(
                    lambda x, y: check(set_cursor(x, y)),
                    read_cursor,
                    (screen.x, screen.y),
                    verify=lambda pos: root(from_point(wt.POINT(*pos)), 2) == self.hwnd,
                    error_message="Windows cursor did not reach the owned test point",
                )
                # Keep the original native button path. A fake move on a
                # non-input desktop can let WM_MOUSELEAVE beat the press.
                print(f"Aligned hosted cursor to owned window at {point}", flush=True)
                result = gesture(point)
                if after is not None:
                    # Only this worker is attached to the input desktop.
                    after()
                return result

            with ThreadPoolExecutor(max_workers=1) as worker:
                yield lambda point: worker.submit(align_and_post, point).result()
        finally:
            try:
                if active:
                    check(switch(original))
                    if input_desktop_name() != original_name:
                        raise RuntimeError("The original Windows input desktop was not restored")
                    align_cursor_with_retry(
                        lambda x, y: check(set_cursor(x, y)),
                        read_cursor,
                        (previous.x, previous.y),
                        error_message="The original Windows cursor position was not restored",
                    )
                    print("Restored hosted input desktop and cursor", flush=True)
            finally:
                try:
                    if target is not None:
                        check(close_desktop(target))
                finally:
                    check(close_desktop(original))

    def owned_focus(self):
        self.require_owner()
        state = GuiThreadInfo(ct.sizeof(GuiThreadInfo))
        check(gui_info(self.thread_id, ct.byref(state)))
        if state.focus == self.hwnd or (state.focus and is_child(self.hwnd, state.focus)):
            return state.focus
        return None

    def key(self, vk):
        self.require_owner()
        hwnd = self.hwnd
        scan = check(map_key(vk, 0))
        # Queue keys with other input without switching the input desktop.
        check(post(hwnd, 0x0100, vk, 1 | (scan << 16)))
        check(post(hwnd, 0x0101, vk, 1 | (scan << 16) | (3 << 30)))

    def wheel(self, point, delta):
        self.require_owner()
        screen = wt.POINT(*point)
        check(client_to_screen(self.hwnd, ct.byref(screen)))
        # winit suppresses repeated positions. Keep the first move outside the
        # client so it cannot arm TrackMouseEvent and queue WM_MOUSELEAVE
        # between the target move and wheel on the inactive desktop.
        outside = pack_point(-1, point[1])
        target = pack_point(*point)
        location = pack_point(screen.x, screen.y)
        rotation = (delta & 0xFFFF) << 16
        check(post(self.hwnd, WM_MOUSEMOVE, 0, outside))
        check(post(self.hwnd, WM_MOUSEMOVE, 0, target))
        check(post(self.hwnd, WM_MOUSEWHEEL, rotation, location))
        return (WM_MOUSEMOVE, WM_MOUSEMOVE, WM_MOUSEWHEEL)

    def wheel_at_cursor(self, point, delta):
        # aligned_pointer already moved the real cursor, checked the rooted HWND and
        # keeps the private desktop active. Do not synthesize an outside/inside pair.
        self.require_owner()
        screen = wt.POINT(*point)
        check(client_to_screen(self.hwnd, ct.byref(screen)))
        check(post(self.hwnd, WM_MOUSEMOVE, 0, pack_point(*point)))
        check(post(self.hwnd, WM_MOUSEWHEEL, (delta & 0xFFFF) << 16, pack_point(screen.x, screen.y)))
        return (WM_MOUSEMOVE, WM_MOUSEWHEEL)

    def size(self):
        self.require_owner()
        rect = wt.RECT()
        check(client_rect(self.hwnd, ct.byref(rect)))
        return rect.right, rect.bottom

    def resize_client(self, width, height):
        old_width, old_height = self.size()
        rect = wt.RECT()
        check(user32.GetWindowRect(self.hwnd, ct.byref(rect)))
        check(user32.SetWindowPos(self.hwnd, None, 0, 0,
                                  rect.right - rect.left + width - old_width,
                                  rect.bottom - rect.top + height - old_height, 0x16))
        self.until(lambda: self.size() == (width, height), "requested client size")

    def dpi(self):
        return check(window_dpi(self.hwnd))

    def capture(self):
        self.require_owner()
        return capture_client(self.hwnd)

    def close(self):
        status = None
        try:
            if self.process.process:
                if wait_process(self.process.process, 0) == WAIT_TIMEOUT:
                    if self.hwnd and self.owned_window() == self.hwnd:
                        post(self.hwnd, 0x0010, 0, 0)  # WM_CLOSE
                    if wait_process(self.process.process, 3000) == WAIT_TIMEOUT:
                        # The process can exit between the wait and TerminateProcess.
                        if not terminate(self.process.process, 1):
                            error = ct.get_last_error()
                            if wait_process(self.process.process, 0) == WAIT_TIMEOUT:
                                raise ct.WinError(error)
                        wait_process(self.process.process, 3000)
                code = wt.DWORD()
                check(get_exit_code(self.process.process, ct.byref(code)))
                status = code.value
        finally:
            for handle in (self.process.thread, self.process.process):
                if handle:
                    close_handle(handle)
            close_desktop(self.desktop)
        return status
