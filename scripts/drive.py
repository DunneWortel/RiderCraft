# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow"]
# ///
"""Drives a running RiderCraft window without touching the real mouse.

uv run scripts/drive.py shot out.png | click X Y | move X Y | type TEXT
    | dclick X Y | rclick X Y | wheel X Y NOTCHES | wheel X Y ctrl+NOTCHES
    | key NAME | key ctrl+shift+f | wait SECONDS
    | size W H | place X Y | window TITLE | menu ITEM | dialog BUTTON
    | activate | close   (chainable)
`window` picks another program, such as Rider's window for a comparison.
`menu` and `dialog` read the native one that is open, or answer it: `menu Rename…`,
`dialog Cancel`. With `-` they only list what is there.
Coordinates are pixels in the screenshot; key names are those in KEYS.
"""

import contextlib, ctypes, sys, time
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
u.FindWindowExW.argtypes = [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR]
u.FindWindowExW.restype = u.SendMessageW.restype = ctypes.c_void_p
u.SendMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
u.GetMenuItemCount.argtypes = [w.HMENU]
u.GetMenuState.argtypes = [w.HMENU, w.UINT, w.UINT]
u.GetMenuStringW.argtypes = [w.HMENU, w.UINT, w.LPWSTR, ctypes.c_int, w.UINT]
u.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]


title = "RiderCraft"
KEYS = {"backspace": 0x08, "enter": 0x0D, "escape": 0x1B, "delete": 0x2E, "tab": 0x09, "left": 0x25, "right": 0x27, "end": 0x23, "home": 0x24, "up": 0x26, "down": 0x28,
        "break": 0x03, **{f"f{n}": 0x6F + n for n in range(1, 13)}, "space": 0x20, "\\": 0xDC, "=": 0xBB, "-": 0xBD}
MODIFIERS = {"ctrl": 0x11, "shift": 0x10, "alt": 0x12}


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


def popup(kind):
    """The native menu or dialog that is open in the window's process."""
    def process(hwnd):
        pid = w.DWORD()
        u.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        return pid.value

    ours, hwnd = process(find()), None
    while hwnd := u.FindWindowExW(None, hwnd, kind, None):
        if process(hwnd) == ours and u.IsWindowVisible(hwnd):
            return hwnd
    print("none is open")


def menu(choice):
    if not (hwnd := popup("#32768")):
        return
    items = u.SendMessageW(hwnd, 0x1E1, 0, 0)  # MN_GETHMENU
    for at in range(u.GetMenuItemCount(items)):
        text = ctypes.create_unicode_buffer(200)
        u.GetMenuStringW(items, at, text, 200, 0x400)
        name, off = text.value.split("\t")[0].replace("&", ""), u.GetMenuState(items, at, 0x400) & 3
        if choice == "-":
            print("  off" if off else "     ", repr(text.value))
        elif choice == name:
            for _ in range(at + 1 - sum(u.GetMenuState(items, i, 0x400) & 0x800 != 0 for i in range(at))):
                press(find(), KEYS["down"])
            return press(find(), KEYS["enter"])


def dialog(choice):
    if not (hwnd := popup("#32770")):
        return

    @ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def each(child, _):
        text, kind = ctypes.create_unicode_buffer(400), ctypes.create_unicode_buffer(50)
        u.GetWindowTextW(child, text, 400)
        u.GetClassNameW(child, kind, 50)
        if choice == "-" and text.value:
            print("     ", kind.value, repr(text.value))
        elif kind.value == "Button" and text.value.replace("&", "") == choice:
            u.PostMessageW(child, 0xF5, 0, 0)  # BM_CLICK
        return True

    u.EnumChildWindows(hwnd, each, 0)


def mouse(hwnd, x, y, *messages):
    at = y << 16 | x
    for message, buttons in messages:
        u.PostMessageW(hwnd, message, buttons, at)
        time.sleep(0.05)


def chord(hwnd, keys):
    """Presses `ctrl+x`."""
    *held, key = keys.split("+")
    key = KEYS.get(key) or ord(key.upper())
    with holding(hwnd, held):
        press(hwnd, key, "alt" in held and "ctrl" not in held)


def wheel(hwnd, x, y, notches):
    """Turns the wheel, away from the user if positive."""
    *held, notches = notches.split("+")
    at = w.POINT(x, y)
    u.ClientToScreen(hwnd, ctypes.byref(at))
    mouse(hwnd, x, y, (0x200, 0))
    with holding(hwnd, held):
        keys = (int(notches) * 120 & 0xFFFF) << 16 | (8 if held else 0)
        u.PostMessageW(hwnd, 0x20A, keys, (at.y & 0xFFFF) << 16 | at.x & 0xFFFF)


@contextlib.contextmanager
def holding(hwnd, names):
    """Holds modifiers, for the window's thread alone."""
    held = [MODIFIERS[name] for name in names]
    if not held:
        yield
        return
    us, them = ctypes.WinDLL("kernel32").GetCurrentThreadId(), u.GetWindowThreadProcessId(hwnd, None)
    if not u.AttachThreadInput(us, them, True):
        sys.exit("could not set the modifier keys")
    state = (ctypes.c_ubyte * 256)()
    try:
        for code in held:
            state[code] = 0x80
        u.SetKeyboardState(state)
        yield
        time.sleep(0.15)
    finally:
        u.SetKeyboardState((ctypes.c_ubyte * 256)())
        u.AttachThreadInput(us, them, False)


def press(hwnd, key, system=False):
    scan = u.MapVirtualKeyW(key, 0) << 16 | 1
    if key in range(0x23, 0x29):
        scan |= 1 << 24  # an extended key, not the number pad's
    if system:
        scan |= 1 << 29  # Alt is down
    u.PostMessageW(hwnd, 0x104 if system else 0x100, key, scan)
    u.PostMessageW(hwnd, 0x105 if system else 0x101, key, scan | 3 << 30)  # 3: was down, now released
    time.sleep(0.05)


args = iter(sys.argv[1:])
for verb in args:
    if verb == "wait":
        find()
        time.sleep(float(next(args)))
    elif verb == "window":
        title = next(args)
    elif verb == "place":  # on the desktop; left of the main screen is negative
        u.SetWindowPos(find(), None, int(next(args)), int(next(args)), 0, 0, 0x15)
    elif verb == "size":
        u.SetWindowPos(find(), None, 0, 0, int(next(args)), int(next(args)), 0x16)  # keep place, order and focus
    elif verb == "activate":  # as if coming back from another program
        u.SendMessageW(find(), 0x6, 0, 0)
        u.SendMessageW(find(), 0x6, 1, 0)
    elif verb == "close":  # as the window's own button does
        u.PostMessageW(find(), 0x10, 0, 0)
    elif verb == "shot":
        shot(find(), next(args))
    elif verb == "click":
        mouse(find(), int(next(args)), int(next(args)), (0x200, 0), (0x201, 1), (0x202, 0))
    elif verb == "dclick":
        down = [(0x200, 0), (0x201, 1), (0x202, 0), (0x201, 1), (0x202, 0)]
        mouse(find(), int(next(args)), int(next(args)), *down)
    elif verb == "rclick":
        mouse(find(), int(next(args)), int(next(args)), (0x200, 0), (0x204, 2), (0x205, 0))
    elif verb == "menu":
        menu(next(args))
    elif verb == "dialog":
        dialog(next(args))
    elif verb == "wheel":
        wheel(find(), int(next(args)), int(next(args)), next(args))
    elif verb == "move":
        mouse(find(), int(next(args)), int(next(args)), (0x200, 0))
    elif verb == "key":
        chord(find(), next(args))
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
