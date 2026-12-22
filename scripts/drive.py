# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow"]
# ///
"""Drives a running RiderCraft window without touching the real mouse.

uv run scripts/drive.py shot out.png | click X Y | move X Y | type TEXT
    | key NAME | wait SECONDS | size W H | window TITLE   (chainable)
`window` picks another program, such as Rider's window for a comparison.
Coordinates are pixels in the screenshot; key names are those in KEYS.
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


title = "RiderCraft"
KEYS = {"backspace": 0x08, "enter": 0x0D, "escape": 0x1B, "end": 0x23, "home": 0x24, "up": 0x26, "down": 0x28, "f12": 0x7B}


def find():
    # The first start of a new build is slow.
    for _ in range(80):
        if hwnd := u.FindWindowW(None, title):
            return hwnd
        time.sleep(0.25)
    sys.exit(f"no {title} window")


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


def mouse(hwnd, x, y, *messages):
    at = y << 16 | x
    for message, buttons in messages:
        u.PostMessageW(hwnd, message, buttons, at)
        time.sleep(0.05)


def press(hwnd, key):
    scan = u.MapVirtualKeyW(key, 0) << 16 | 1
    if key in range(0x23, 0x29):
        scan |= 1 << 24  # an extended key, not the number pad's
    u.PostMessageW(hwnd, 0x100, key, scan)
    u.PostMessageW(hwnd, 0x101, key, scan)
    time.sleep(0.05)


args = iter(sys.argv[1:])
for verb in args:
    if verb == "wait":
        find()
        time.sleep(float(next(args)))
    elif verb == "window":
        title = next(args)
    elif verb == "size":
        u.SetWindowPos(find(), None, 0, 0, int(next(args)), int(next(args)), 0x16)  # keep place, order and focus
    elif verb == "shot":
        shot(find(), next(args))
    elif verb == "click":
        mouse(find(), int(next(args)), int(next(args)), (0x200, 0), (0x201, 1), (0x202, 0))
    elif verb == "move":
        mouse(find(), int(next(args)), int(next(args)), (0x200, 0))
    elif verb == "key":
        press(find(), KEYS[next(args)])
    elif verb == "type":
        hwnd = find()
        for char in next(args):
            if char == "\n":
                press(hwnd, KEYS["enter"])
            else:
                u.PostMessageW(hwnd, 0x102, ord(char), 1)
            time.sleep(0.02)
    else:
        sys.exit(f"unknown command {verb}")
