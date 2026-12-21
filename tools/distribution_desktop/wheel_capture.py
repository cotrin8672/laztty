"""Observe composited client pixels without asking the window's event thread to repaint."""

from contextlib import contextmanager
import ctypes as ct
from ctypes import wintypes as wt

from PIL import Image

from .window import (
    BitmapInfo, api, check, client_to_screen, create_dc, create_dib, delete_dc, delete_object,
    gdi32, gdi_flush, input_desktop_name, select_object, user32,
)
from .pointer_evidence import use_hosted_cursor_alignment


@contextmanager
def visible_client(window):
    """Only called from the cursor-aligned worker on a disposable hosted desktop."""
    if (not use_hosted_cursor_alignment(True) or not window.desktop_name.startswith("laztty_verification_")
            or input_desktop_name() != window.desktop_name):
        raise RuntimeError("Composited capture requires the owned hosted input desktop")
    window.require_owner()
    width, height = window.size()
    origin = wt.POINT(0, 0)
    check(client_to_screen(window.hwnd, ct.byref(origin)))
    get_window = api(user32, "WindowFromPoint", wt.HWND, wt.POINT)
    root = api(user32, "GetAncestor", wt.HWND, wt.HWND, wt.UINT)
    points = [wt.POINT(origin.x + x, origin.y + y)
              for x in (0, width - 1) for y in (0, height - 1)]
    if any(root(get_window(pt), 2) != window.hwnd for pt in points):
        raise RuntimeError(f"Owned client at {origin.x},{origin.y} ({width}x{height}) is not fully visible")
    get_dc = api(user32, "GetDC", wt.HDC, wt.HWND)
    release_dc = api(user32, "ReleaseDC", ct.c_int, wt.HWND, wt.HDC)
    copy = api(gdi32, "BitBlt", wt.BOOL, wt.HDC, ct.c_int, ct.c_int, ct.c_int, ct.c_int,
               wt.HDC, ct.c_int, ct.c_int, wt.DWORD)
    screen = check(get_dc(None))
    try:
        dc = check(create_dc(screen))
        try:
            pixels = ct.c_void_p()
            info = BitmapInfo(ct.sizeof(BitmapInfo), width, -height, 1, 32, 0)
            bitmap = check(create_dib(dc, ct.byref(info), 0, ct.byref(pixels), None, 0))
            try:
                previous = check(select_object(dc, bitmap))
                try:
                    def capture():
                        # Copy only the client rectangle; never capture a developer's desktop.
                        if input_desktop_name() != window.desktop_name:
                            raise RuntimeError("Lost the private input desktop during wheel capture")
                        check(copy(dc, 0, 0, width, height, screen, origin.x, origin.y, 0x40CC0020))
                        check(gdi_flush())
                        return Image.frombytes("RGB", (width, height),
                                               ct.string_at(pixels, width * height * 4), "raw", "BGRX")
                    yield capture
                finally:
                    select_object(dc, previous)
            finally:
                delete_object(bitmap)
        finally:
            delete_dc(dc)
    finally:
        release_dc(None, screen)
