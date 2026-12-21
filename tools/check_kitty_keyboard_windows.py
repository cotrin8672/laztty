# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Check a laztty distribution's Kitty keyboard input on a private Windows desktop."""
import argparse
import os
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
from hashlib import sha256
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from uuid import uuid4

from win32_harness import wait_until

CSI = "\x1b["
WM_SETFOCUS, WM_KILLFOCUS, WM_NCACTIVATE = 0x07, 0x08, 0x86
WM_KEYDOWN, WM_KEYUP = 0x100, 0x101
WM_IME_CHAR = 0x286
VK_TAB, VK_SHIFT, VK_CONTROL = 0x09, 0x10, 0x11
VK_ESCAPE, VK_SPACE, VK_LSHIFT, VK_LCONTROL = 0x1B, 0x20, 0xA0, 0xA2
VK_F6 = 0x75
FOCUS_EVENTS_ON, FOCUS_EVENTS_OFF = CSI + "?1004h", CSI + "?1004l"
QUERY = CSI + "?u"

user = ctypes.WinDLL("user32", use_last_error=True)
kernel = ctypes.WinDLL("kernel32", use_last_error=True)


def signature(dll, name, result, *parameters):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = parameters
    return function


def checked(result, operation):
    if not result:
        error = ctypes.get_last_error()
        raise OSError(error, f"{operation}: {ctypes.FormatError(error).strip()}")
    return result


class StartupInfo(ctypes.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("lpReserved", w.LPWSTR), ("lpDesktop", w.LPWSTR),
        ("lpTitle", w.LPWSTR), ("dwX", w.DWORD), ("dwY", w.DWORD),
        ("dwXSize", w.DWORD), ("dwYSize", w.DWORD), ("dwXCountChars", w.DWORD),
        ("dwYCountChars", w.DWORD), ("dwFillAttribute", w.DWORD), ("dwFlags", w.DWORD),
        ("wShowWindow", w.WORD), ("cbReserved2", w.WORD), ("lpReserved2", ctypes.c_void_p),
        ("hStdInput", w.HANDLE), ("hStdOutput", w.HANDLE), ("hStdError", w.HANDLE),
    ]


class ProcessInformation(ctypes.Structure):
    _fields_ = [
        ("hProcess", w.HANDLE), ("hThread", w.HANDLE),
        ("dwProcessId", w.DWORD), ("dwThreadId", w.DWORD),
    ]


@contextmanager
def private_desktop(name=None):
    create = signature(user, "CreateDesktopW", w.HANDLE,
                       w.LPCWSTR, w.LPCWSTR, ctypes.c_void_p, w.DWORD, w.DWORD, ctypes.c_void_p)
    get = signature(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
    set_desktop = signature(user, "SetThreadDesktop", w.BOOL, w.HANDLE)
    close = signature(user, "CloseDesktop", w.BOOL, w.HANDLE)
    original = checked(get(kernel.GetCurrentThreadId()), "GetThreadDesktop")
    name = name or f"laztty-keyboard-{uuid4().hex}"
    handle = checked(create(name, None, None, 0, 0x01FF, None), "CreateDesktopW")
    try:
        checked(set_desktop(handle), "SetThreadDesktop")
        yield name, handle
    finally:
        checked(set_desktop(original), "Restore thread desktop")
        checked(close(handle), "CloseDesktop")


@contextmanager
def launch(command, desktop_name, directory):
    create = signature(kernel, "CreateProcessW", w.BOOL, w.LPCWSTR, w.LPWSTR,
                       ctypes.c_void_p, ctypes.c_void_p, w.BOOL, w.DWORD, ctypes.c_void_p,
                       w.LPCWSTR, ctypes.POINTER(StartupInfo), ctypes.POINTER(ProcessInformation))
    close = signature(kernel, "CloseHandle", w.BOOL, w.HANDLE)
    wait = signature(kernel, "WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)
    terminate = signature(kernel, "TerminateProcess", w.BOOL, w.HANDLE, w.UINT)
    exit_code = signature(kernel, "GetExitCodeProcess", w.BOOL, w.HANDLE, ctypes.POINTER(w.DWORD))
    startup = StartupInfo(cb=ctypes.sizeof(StartupInfo), lpDesktop=desktop_name)
    proc = ProcessInformation()
    command_line = ctypes.create_unicode_buffer(subprocess.list2cmdline(command))
    checked(create(command[0], command_line, None, None, False, 0, None, str(directory),
                   ctypes.byref(startup), ctypes.byref(proc)), "CreateProcessW")
    close(proc.hThread)
    try:
        yield proc
        if wait(proc.hProcess, 5_000) != 0:
            raise RuntimeError("The test window did not exit after the console child finished")
        status = w.DWORD()
        checked(exit_code(proc.hProcess, ctypes.byref(status)), "GetExitCodeProcess")
        if status.value:
            raise RuntimeError(f"The test window exited with status {status.value}")
    finally:
        if wait(proc.hProcess, 2_000) == 0x102:
            terminate(proc.hProcess, 1)
            wait(proc.hProcess, 2_000)
        close(proc.hProcess)


def find_window(desktop, pid):
    callback_type = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    enumerate_windows = signature(user, "EnumDesktopWindows", w.BOOL,
                                  w.HANDLE, callback_type, w.LPARAM)
    owner = signature(user, "GetWindowThreadProcessId", w.DWORD, w.HWND, ctypes.POINTER(w.DWORD))
    class_name = signature(user, "GetClassNameW", ctypes.c_int, w.HWND, w.LPWSTR, ctypes.c_int)
    found = []

    @callback_type
    def visit(hwnd, _):
        process = w.DWORD()
        thread = owner(hwnd, ctypes.byref(process))
        if process.value == pid:
            name = ctypes.create_unicode_buffer(128)
            if class_name(hwnd, name, len(name)) and name.value == "LazttyWindow":
                found.append((hwnd, thread))
        return True

    ctypes.set_last_error(0)
    if not enumerate_windows(desktop, visit, 0) and ctypes.get_last_error():
        checked(False, "EnumDesktopWindows")
    return found[0] if found else None


def loaded_conpty(process, expected):
    modules = (w.HMODULE * 512)()
    size = w.DWORD()
    enumerate_modules = signature(kernel, "K32EnumProcessModules", w.BOOL,
                                  w.HANDLE, ctypes.POINTER(w.HMODULE), w.DWORD, ctypes.POINTER(w.DWORD))
    module_path = signature(kernel, "K32GetModuleFileNameExW", w.DWORD,
                            w.HANDLE, w.HMODULE, w.LPWSTR, w.DWORD)
    checked(enumerate_modules(process, modules, ctypes.sizeof(modules), ctypes.byref(size)),
            "K32EnumProcessModules")
    path = ctypes.create_unicode_buffer(32_768)
    for module in modules[:size.value // ctypes.sizeof(w.HMODULE)]:
        if module_path(process, module, path, len(path)) and Path(path.value) == expected:
            return True
    return False


@contextmanager
def attached_keyboard(thread):
    peek = signature(user, "PeekMessageW", w.BOOL, ctypes.POINTER(w.MSG), w.HWND,
                     w.UINT, w.UINT, w.UINT)
    attach = signature(user, "AttachThreadInput", w.BOOL, w.DWORD, w.DWORD, w.BOOL)
    peek(ctypes.byref(w.MSG()), None, 0, 0, 0)
    current = kernel.GetCurrentThreadId()
    checked(attach(current, thread, True), "Attach keyboard to test window")
    try:
        yield
    finally:
        attach(current, thread, False)


def focus(hwnd):
    set_active = signature(user, "SetActiveWindow", w.HWND, w.HWND)
    get_active = signature(user, "GetActiveWindow", w.HWND)
    set_focus = signature(user, "SetFocus", w.HWND, w.HWND)
    get_focus = signature(user, "GetFocus", w.HWND)
    set_active(hwnd)
    set_focus(hwnd)
    if get_active() != hwnd or get_focus() != hwnd:
        raise RuntimeError("Could not focus the test window on its isolated desktop")


def post(hwnd, message, key, flags):
    post_message = signature(user, "PostMessageW", w.BOOL, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
    checked(post_message(hwnd, message, key, flags), f"PostMessageW {message:#x}")


def key(hwnd, vk, *, repeat=1, previously_down=False, release=False):
    scan = user.MapVirtualKeyW(vk, 4)  # MAPVK_VK_TO_VSC_EX
    flags = repeat | ((scan & 0xFF) << 16)
    if scan & 0xFF00:
        flags |= 1 << 24
    if previously_down or release:
        flags |= 1 << 30
    if release:
        flags |= 1 << 31
    post(hwnd, WM_KEYUP if release else WM_KEYDOWN, vk, flags)


def tap(hwnd, vk):
    key(hwnd, vk)
    key(hwnd, vk, release=True)


@contextmanager
def hold_modifier(hwnd, vk, side):
    # Posted messages do not change the input queue's modifier state.
    set_state = signature(user, "SetKeyboardState", w.BOOL, ctypes.POINTER(w.BYTE))
    state = (w.BYTE * 256)()
    state[vk] = state[side] = 0x80
    checked(set_state(state), "Set modifier state on the isolated input queue")
    try:
        key(hwnd, vk)
        yield
    finally:
        checked(set_state((w.BYTE * 256)()), "Clear modifier state on the isolated input queue")
        key(hwnd, vk, release=True)


def read_capture(directory):
    error = directory / "console-error"
    if error.exists():
        raise RuntimeError(error.read_text(encoding="utf-8"))
    path = directory / "received.utf16"
    if path.exists():
        return path.read_bytes().decode("utf-16-le", errors="backslashreplace")
    return ""


def console_child(directory):
    (directory / "pty-owner").write_text(str(os.getppid()), encoding="ascii")
    set_mode = signature(kernel, "SetConsoleMode", w.BOOL, w.HANDLE, w.DWORD)
    stdout = signature(kernel, "GetStdHandle", w.HANDLE, w.DWORD)(-11)
    stdin = kernel.GetStdHandle(-10)
    read = signature(kernel, "ReadConsoleW", w.BOOL,
                     w.HANDLE, ctypes.c_void_p, w.DWORD, ctypes.POINTER(w.DWORD), ctypes.c_void_p)
    write = signature(kernel, "WriteConsoleW", w.BOOL,
                      w.HANDLE, w.LPCWSTR, w.DWORD, ctypes.POINTER(w.DWORD), ctypes.c_void_p)
    checked(set_mode(stdin, 0x0200), "Enable raw virtual terminal input")
    checked(set_mode(stdout, 0x0007), "Enable virtual terminal output")

    def capture():
        try:
            buffer = (ctypes.c_char * 1024)()
            count = w.DWORD()
            with (directory / "received.utf16").open("wb", buffering=0) as stream:
                while True:
                    checked(read(stdin, buffer, len(buffer) // 2, ctypes.byref(count), None),
                            "ReadConsoleW")
                    stream.write(buffer[:count.value * 2])
        except OSError:
            (directory / "console-error").write_text(traceback.format_exc(), encoding="utf-8")

    threading.Thread(target=capture, daemon=True).start()
    requests = (
        QUERY,
        CSI + ">3u" + QUERY,
        CSI + ">31u" + QUERY,
        FOCUS_EVENTS_ON + QUERY,
        FOCUS_EVENTS_OFF + CSI + "<2u" + QUERY,
    )
    finished = (directory / "finish").exists
    for index, request in enumerate(requests):
        requested = (directory / f"request-{index}").exists
        wait_until(lambda: requested() or finished(), 30, f"test request {index}")
        if finished():
            return
        checked(write(stdout, request, len(request), ctypes.byref(w.DWORD()), None), "WriteConsoleW")
    wait_until(finished, 30, "test completion")


def verify(directory, hwnd, mapped_interrupt):
    create_window = signature(user, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR,
                              w.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                              w.HWND, w.HMENU, w.HINSTANCE, ctypes.c_void_p)
    destroy_window = signature(user, "DestroyWindow", w.BOOL, w.HWND)
    alternate = checked(create_window(0, "STATIC", "Isolated focus target", 0x90000000,
                                      0, 0, 100, 100, None, None, None, None), "Create focus target")
    try:
        run_checks(directory, hwnd, alternate, mapped_interrupt)
    finally:
        destroy_window(alternate)


def run_checks(directory, hwnd, alternate, mapped_interrupt):
    # A copy_or_interrupt mapping on Ctrl+C reports the same key as unbound Ctrl+C.
    ctrl_c = "Mapped Ctrl+C" if mapped_interrupt else "Ctrl+C"
    offset = 0
    failures = []

    def check_input(label, expected, send):
        nonlocal offset
        send()

        def observed():
            return read_capture(directory)[offset:]

        deadline = time.monotonic() + 3
        actual = observed()
        while len(actual) < len(expected) and expected.startswith(actual) and time.monotonic() < deadline:
            time.sleep(0.004)
            actual = observed()
        # Catch rejected releases and duplicate text that can arrive after the expected prefix.
        time.sleep(0.12)
        actual = observed()
        offset += len(actual)
        print(f"{label}: {ascii(actual)}", flush=True)
        if actual != expected:
            failures.append(f"{label}: expected {ascii(expected)}, got {ascii(actual)}")

    def query(index, flags):
        check_input(f"Kitty flags {flags}", CSI + f"?{flags}u",
                    (directory / f"request-{index}").touch)

    def repeat(vk):
        key(hwnd, vk)
        key(hwnd, vk, repeat=2, previously_down=True)
        key(hwnd, vk, release=True)

    def terminal_focus(focused):
        focus(hwnd if focused else alternate)
        # An inactive desktop can change its input queue's focus without
        # delivering the active-focus notifications winit uses.
        post(hwnd, WM_NCACTIVATE, int(focused), 0)
        post(hwnd, WM_SETFOCUS if focused else WM_KILLFOCUS, alternate, 0)

    ime_text = "日本語"

    def committed_text():
        for char in ime_text:
            post(hwnd, WM_IME_CHAR, ord(char), 1)

    terminal_focus(True)
    query(0, 0)
    check_input("Legacy plain text and native repeat count", "aaa", lambda: repeat(ord("A")))
    with hold_modifier(hwnd, VK_CONTROL, VK_LCONTROL):
        check_input("Legacy Ctrl+I", "\t", lambda: tap(hwnd, ord("I")))
        check_input(f"Legacy {ctrl_c}", "\x03", lambda: tap(hwnd, ord("C")))
    if mapped_interrupt:
        check_input("Legacy F6 mapped to interrupt", "\x03", lambda: tap(hwnd, VK_F6))
    def tab_and_sequence():
        for vk in (VK_TAB, 0x77, 0x78):  # Tab, F8, F9
            tap(hwnd, vk)

    check_input("Legacy Tab and F8/F9 string mapping", "\tseq\x1b", tab_and_sequence)
    query(1, 3)
    with hold_modifier(hwnd, 0x5B, 0x5B):  # VK_LWIN is kitty Super.
        check_input("Configured Super+Y is handled by laztty", "bound-super",
                    lambda: tap(hwnd, ord("Y")))
        check_input("Unbound Super+V preserves the modifier and bypasses plain V",
                    CSI + "118;9u" + CSI + "118;9:3u", lambda: tap(hwnd, ord("V")))
    with hold_modifier(hwnd, VK_CONTROL, VK_LCONTROL):
        check_input("Ctrl+I press and release", CSI + "105;5u" + CSI + "105;5:3u",
                    lambda: tap(hwnd, ord("I")))
        check_input(f"{ctrl_c} press and release", CSI + "99;5u" + CSI + "99;5:3u",
                    lambda: tap(hwnd, ord("C")))
        check_input(f"{ctrl_c} press, two repeats and release",
                    CSI + "99;5u" + (CSI + "99;5:2u") * 2 + CSI + "99;5:3u", lambda: repeat(ord("C")))
        check_input("Ctrl+Space press, two repeats and release",
                    CSI + "32;5u" + (CSI + "32;5:2u") * 2 + CSI + "32;5:3u", lambda: repeat(VK_SPACE))
    if mapped_interrupt:
        # The release keeps the key identity reported by the press, with the actual modifiers.
        check_input("F6 mapped to interrupt reports Ctrl+C", CSI + "99;5u" + CSI + "99;1:3u",
                    lambda: tap(hwnd, VK_F6))
    check_input("Tab with disambiguation", "\t", lambda: tap(hwnd, VK_TAB))
    escape = CSI + "27u"
    check_input("Escape press, two repeats and release",
                escape + (CSI + "27;1:2u") * 2 + CSI + "27;1:3u", lambda: repeat(VK_ESCAPE))
    with hold_modifier(hwnd, VK_SHIFT, VK_LSHIFT):
        check_input("Shift+A with disambiguation", "A", lambda: tap(hwnd, ord("A")))
    check_input("Posted IME character messages with disambiguation", ime_text, committed_text)
    query(2, 31)
    a_press = CSI + "97;;97u"
    check_input("Printable press, associated text, two repeats and release",
                a_press + (CSI + "97;1:2;97u") * 2 + CSI + "97;1:3u", lambda: repeat(ord("A")))
    check_input("Tab with all keys reported", CSI + "9u" + CSI + "9;1:3u", lambda: tap(hwnd, VK_TAB))
    with hold_modifier(hwnd, VK_SHIFT, VK_LSHIFT):
        check_input("Shift and A with alternate key and associated text",
                    CSI + "57441;2u" + CSI + "97:65;2;65u" + CSI + "97:65;2:3u",
                    lambda: tap(hwnd, ord("A")))
    check_input("Shift release", CSI + "57441;1:3u", lambda: None)
    with hold_modifier(hwnd, VK_CONTROL, VK_LCONTROL):
        # A control character is never reported as associated text.
        check_input(f"Ctrl and {ctrl_c} with all keys reported",
                    CSI + "57442;5u" + CSI + "99;5u" + CSI + "99;5:3u", lambda: tap(hwnd, ord("C")))
    check_input("Ctrl release", CSI + "57442;1:3u", lambda: None)
    check_input("Posted IME character messages with all keys reported",
                "".join(CSI + f"0;;{ord(char)}u" for char in ime_text), committed_text)
    query(3, 31)
    check_input("Held key before losing focus", a_press, lambda: key(hwnd, ord("A")))
    check_input("Held key released on focus loss", CSI + "97;1:3u" + CSI + "O",
                lambda: terminal_focus(False))
    check_input("Focus restored", CSI + "I", lambda: terminal_focus(True))
    check_input("Stale key-up after restoring focus", "", lambda: key(hwnd, ord("A"), release=True))
    check_input("Fresh key after restoring focus", a_press + CSI + "97;1:3u", lambda: tap(hwnd, ord("A")))
    query(4, 0)
    check_input("Plain text after popping flags", "a", lambda: tap(hwnd, ord("A")))
    if failures:
        raise RuntimeError("\n".join(failures))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/windows-x64/daily/laztty.exe"))
    parser.add_argument("--named", action="store_true", help="exercise a named session through its GUI")
    parser.add_argument("--mapped-interrupt", action="store_true",
                        help="map Ctrl+C and F6 to copy_or_interrupt")
    parser.add_argument("--console-child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.console_child:
        try:
            console_child(args.console_child)
        except Exception:
            (args.console_child / "console-error").write_text(traceback.format_exc(), encoding="utf-8")
            raise
        return

    binary = args.binary.resolve(strict=True)
    bundled = binary.parent / "conpty.dll"
    for artifact in (binary, bundled, binary.parent / "OpenConsole.exe"):
        print(f"{artifact.name} SHA-256 {sha256(artifact.read_bytes()).hexdigest()}", flush=True)
    print(f"Windows build {sys.getwindowsversion().build}", flush=True)
    session = ["session", "new", f"keyboard-{uuid4().hex}"] if args.named else []
    with tempfile.TemporaryDirectory(prefix="laztty-keyboard-") as temp, private_desktop() as desktop:
        directory = Path(temp)
        config = directory / "keyboard.lua"
        interrupt = """keymap.set('n', '<C-c>', act.copy_or_interrupt())
keymap.set('n', '<F6>', act.copy_or_interrupt())
""" if args.mapped_interrupt else ""
        config.write_text("""local laztty = require 'laztty'
local act, keymap = laztty.action, laztty.keymap
keymap.set('n', '<A-F4>', act.toggle_maximize_window())
keymap.set('n', '<D-y>', act.send_string('bound-super'))
keymap.set('n', 'v', act.send_string('bound-plain'))
keymap.set('n', '<F8><F9>', 'seq<Esc>')
""" + interrupt + "return {}\n", encoding="utf-8")
        command = [str(binary), *session, "--config-file", str(config), "--", sys._base_executable,
                   str(Path(__file__).resolve()), "--console-child", temp]
        name, handle = desktop
        with launch(command, name, directory) as proc:
            try:
                hwnd, thread = wait_until(lambda: find_window(handle, proc.dwProcessId), 12,
                                          "test window on the private desktop")
                owner = directory / "pty-owner"
                wait_until(lambda: owner.exists() and owner.stat().st_size, 10, "PTY child startup")
                pid = int(owner.read_text(encoding="ascii"))
                assert (pid != proc.dwProcessId) == args.named, (pid, proc.dwProcessId)
                open_process = signature(kernel, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
                process = checked(open_process(0x0410, False, pid), "Open PTY owner")
                try:
                    assert loaded_conpty(process, bundled), (pid, bundled)
                finally:
                    kernel.CloseHandle(process)
                with attached_keyboard(thread):
                    verify(directory, hwnd, args.mapped_interrupt)
                    maximized = signature(user, "IsZoomed", w.BOOL, w.HWND)
                    is_window = signature(user, "IsWindow", w.BOOL, w.HWND)
                    before = maximized(hwnd)
                    post(hwnd, 0x0104, 0x73, 0x203E0001)  # WM_SYSKEYDOWN, Alt+F4
                    wait_until(lambda: is_window(hwnd) and maximized(hwnd) != before, 5,
                               "Alt+F4 executes its configured action")
            finally:
                (directory / "finish").touch()


if __name__ == "__main__":
    main()
