# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow"]
# ///
"""Drives a running Halyard window without touching the real mouse.

uv run scripts/drive.py shot out.png | click X Y | wait SECONDS   (chainable)
Coordinates are pixels in the screenshot.
"""

import ctypes, sys, time
from ctypes import wintypes as w

from PIL import Image

u, g = ctypes.WinDLL("user32"), ctypes.WinDLL("gdi32")
u.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
for f in (u.GetDC, g.CreateCompatibleDC, g.CreateCompatibleBitmap, g.SelectObject):
    f.restype = ctypes.c_void_p
u.GetDC.argtypes = [w.HWND]
g.CreateCompatibleDC.argtypes = [w.HDC]
g.CreateCompatibleBitmap.argtypes = [w.HDC, ctypes.c_int, ctypes.c_int]
g.SelectObject.argtypes = [w.HDC, ctypes.c_void_p]
g.GetDIBits.argtypes = [w.HDC, ctypes.c_void_p, w.UINT, w.UINT, ctypes.c_void_p, ctypes.c_void_p, w.UINT]
u.PrintWindow.argtypes = [w.HWND, w.HDC, w.UINT]
u.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]


def find():
    hwnd = u.FindWindowW(None, "Halyard")
    return hwnd or sys.exit("no Halyard window")


def shot(hwnd, path):
    r = w.RECT()
    u.GetClientRect(hwnd, ctypes.byref(r))
    dc = u.GetDC(hwnd)
    mem = g.CreateCompatibleDC(dc)
    bitmap = g.CreateCompatibleBitmap(dc, r.right, r.bottom)
    g.SelectObject(mem, bitmap)
    u.PrintWindow(hwnd, mem, 3)  # client area, including GPU content
    header = (ctypes.c_uint32 * 10)(40, r.right, (-r.bottom) & 0xFFFFFFFF, 1 | 32 << 16)
    pixels = ctypes.create_string_buffer(r.right * r.bottom * 4)
    g.GetDIBits(mem, bitmap, 0, r.bottom, pixels, header, 0)
    Image.frombuffer("RGB", (r.right, r.bottom), pixels, "raw", "BGRX").save(path)
    print(path, r.right, r.bottom)


def click(hwnd, x, y):
    at = y << 16 | x
    for message, buttons in ((0x200, 0), (0x201, 1), (0x202, 0)):
        u.PostMessageW(hwnd, message, buttons, at)
        time.sleep(0.05)


args = iter(sys.argv[1:])
for verb in args:
    if verb == "wait":
        time.sleep(float(next(args)))
    elif verb == "shot":
        shot(find(), next(args))
    elif verb == "click":
        click(find(), int(next(args)), int(next(args)))
