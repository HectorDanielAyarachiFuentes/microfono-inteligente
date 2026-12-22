"""Non-focus-stealing floating pill overlay for status, waveform, and copy-card fallback."""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import queue
import threading
import tkinter as tk
from typing import Callable

from .win_input import set_clipboard_text

user32 = ctypes.WinDLL("user32", use_last_error=True)

GWL_EXSTYLE = -20
WS_EX_TOPMOST = 0x00000008
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_NOACTIVATE = 0x08000000

SW_HIDE = 0
SW_SHOWNOACTIVATE = 4
HWND_TOPMOST = wt.HWND(-1)
SWP_NOSIZE = 0x0001
SWP_NOMOVE = 0x0002
SWP_NOACTIVATE = 0x0010
SWP_SHOWWINDOW = 0x0040

GA_ROOT = 2
MONITOR_DEFAULTTONEAREST = 2
SPI_GETWORKAREA = 0x0030
TRANSPARENT_BG = "#010203"


class MONITORINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", wt.DWORD),
        ("rcMonitor", wt.RECT),
        ("rcWork", wt.RECT),
        ("dwFlags", wt.DWORD),
    ]


user32.GetAncestor.argtypes = [wt.HWND, wt.UINT]
user32.GetAncestor.restype = wt.HWND
user32.GetWindowLongPtrW.argtypes = [wt.HWND, ctypes.c_int]
user32.GetWindowLongPtrW.restype = ctypes.c_ssize_t
user32.SetWindowLongPtrW.argtypes = [wt.HWND, ctypes.c_int, ctypes.c_ssize_t]
user32.SetWindowLongPtrW.restype = ctypes.c_ssize_t
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
user32.ShowWindow.restype = wt.BOOL
user32.SetWindowPos.argtypes = [
    wt.HWND,
    wt.HWND,
    ctypes.c_int,
    ctypes.c_int,
    ctypes.c_int,
    ctypes.c_int,
    wt.UINT,
]
user32.SetWindowPos.restype = wt.BOOL
user32.MonitorFromWindow.argtypes = [wt.HWND, wt.DWORD]
user32.MonitorFromWindow.restype = wt.HMONITOR
user32.GetMonitorInfoW.argtypes = [wt.HMONITOR, ctypes.POINTER(MONITORINFO)]
user32.GetMonitorInfoW.restype = wt.BOOL
user32.SystemParametersInfoW.argtypes = [wt.UINT, wt.UINT, ctypes.c_void_p, wt.UINT]
user32.SystemParametersInfoW.restype = wt.BOOL
user32.GetForegroundWindow.argtypes = []
user32.GetForegroundWindow.restype = wt.HWND


def _active_work_area() -> tuple[int, int, int, int]:
    """Return (left, top, right, bottom) of the monitor holding the foreground window."""
    fg = user32.GetForegroundWindow()
    if fg:
        mon = user32.MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        if mon:
            mi = MONITORINFO(cbSize=ctypes.sizeof(MONITORINFO))
            if user32.GetMonitorInfoW(mon, ctypes.byref(mi)):
                r = mi.rcWork
                return (r.left, r.top, r.right, r.bottom)
    rc = wt.RECT()
    if user32.SystemParametersInfoW(SPI_GETWORKAREA, 0, ctypes.byref(rc), 0):
        return (rc.left, rc.top, rc.right, rc.bottom)
    return (0, 0, 1920, 1080)


class FloatingPill:
    """Thread-safe controller for a non-activating floating pill built on tkinter."""

    def __init__(self, on_quit: Callable[[], None] | None = None) -> None:
        self._on_quit = on_quit
        self._commands: queue.Queue[tuple[str, object]] = queue.Queue()
        self._root: tk.Tk | None = None
        self._win: tk.Toplevel | None = None
        self._hwnd: int | None = None
        self._canvas: tk.Canvas | None = None

        self._mode = "hidden"
        self._action_mode = "dictate"
        self._label = ""
        self._copy_text = ""
        self._level = 0.0
        self._bars = [0.15] * 7
        self._tick = 0
        self._hide_after_id: str | None = None
        self._copy_btn_bounds: tuple[int, int, int, int] | None = None
        self._close_btn_bounds: tuple[int, int, int, int] | None = None

    def show_listening(self, hands_free: bool = False, mode: str = "dictate") -> None:
        if mode == "rewrite":
            label = "Modo IA (manos libres · Esc cancela)" if hands_free else "Modo IA (hablá tu orden)..."
        else:
            label = "Escuchando (manos libres · Esc cancela)" if hands_free else "Escuchando..."
        self._commands.put(("show", ("listening", label, "", mode)))

    def show_transcribing(self, message: str = "Transcribiendo...", mode: str = "dictate") -> None:
        self._commands.put(("show", ("transcribing", message, "", mode)))

    def show_notice(self, message: str, duration_ms: int = 2400) -> None:
        self._commands.put(("notice", (message, duration_ms)))

    def show_copy_card(self, text: str, header: str = "Terminal bloqueada") -> None:
        self._commands.put(("copy_card", (header, text)))

    def update_level(self, level: float) -> None:
        self._commands.put(("level", max(0.0, min(1.0, float(level)))))

    def hide(self) -> None:
        self._commands.put(("hide", None))

    def shutdown(self) -> None:
        self._commands.put(("quit", None))

    def run_mainloop(self, on_ready: Callable[[], None] | None = None) -> None:
        """Run the Tk mainloop on the main thread."""
        self._root = tk.Tk()
        self._root.withdraw()

        self._win = tk.Toplevel(self._root)
        self._win.overrideredirect(True)
        self._win.attributes("-topmost", True)
        self._win.configure(bg=TRANSPARENT_BG)
        self._win.attributes("-transparentcolor", TRANSPARENT_BG)

        self._canvas = tk.Canvas(
            self._win,
            width=300,
            height=46,
            bg=TRANSPARENT_BG,
            highlightthickness=0,
            bd=0,
        )
        self._canvas.pack(fill="both", expand=True)
        self._canvas.bind("<Button-1>", self._on_canvas_click)

        self._win.update_idletasks()
        raw_id = self._win.winfo_id()
        self._hwnd = int(user32.GetAncestor(raw_id, GA_ROOT) or raw_id)
        self._apply_noactivate_style()
        self._hide_window()

        if on_ready is not None:
            threading.Thread(target=on_ready, daemon=True).start()

        self._poll()
        self._root.mainloop()

    def _apply_noactivate_style(self) -> None:
        if not self._hwnd:
            return
        style = user32.GetWindowLongPtrW(self._hwnd, GWL_EXSTYLE)
        style |= WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST
        user32.SetWindowLongPtrW(self._hwnd, GWL_EXSTYLE, style)

    def _poll(self) -> None:
        assert self._root is not None
        while True:
            try:
                cmd, payload = self._commands.get_nowait()
            except queue.Empty:
                break
            if cmd == "quit":
                self._root.quit()
                return
            elif cmd == "hide":
                self._cancel_auto_hide()
                self._mode = "hidden"
                self._hide_window()
            elif cmd == "level":
                self._level = float(payload)
            elif cmd == "show":
                self._cancel_auto_hide()
                mode, label, copy_text, action_mode = payload  # type: ignore[misc]
                self._mode = mode
                self._action_mode = action_mode
                self._label = label
                self._copy_text = copy_text
                self._render()
                self._show_window_noactivate()
            elif cmd == "notice":
                self._cancel_auto_hide()
                msg, duration_ms = payload  # type: ignore[misc]
                self._mode = "notice"
                self._label = msg
                self._copy_text = ""
                self._render()
                self._show_window_noactivate()
                self._hide_after_id = self._root.after(int(duration_ms), self._auto_hide)
            elif cmd == "copy_card":
                self._cancel_auto_hide()
                header, text = payload  # type: ignore[misc]
                self._mode = "copy"
                self._label = header
                self._copy_text = text
                self._render()
                self._show_window_noactivate()
                self._hide_after_id = self._root.after(15000, self._auto_hide)

        if self._mode in ("listening", "transcribing"):
            self._tick = (self._tick + 1) % 1000
            if self._mode == "listening":
                self._bars = self._bars[1:] + [max(0.15, self._level)]
            self._render()

        self._root.after(45, self._poll)

    def _auto_hide(self) -> None:
        self._hide_after_id = None
        self._mode = "hidden"
        self._hide_window()

    def _cancel_auto_hide(self) -> None:
        if self._hide_after_id is not None and self._root is not None:
            self._root.after_cancel(self._hide_after_id)
            self._hide_after_id = None

    def _show_window_noactivate(self) -> None:
        if not self._win or not self._hwnd:
            return
        w = int(self._canvas["width"]) if self._canvas else 300
        h = int(self._canvas["height"]) if self._canvas else 46
        left, top, right, bottom = _active_work_area()
        x = left + max(0, (right - left - w) // 2)
        y = max(top + 16, bottom - h - 24)
        self._win.geometry(f"{w}x{h}+{x}+{y}")
        if self._win.state() == "withdrawn":
            self._apply_noactivate_style()
            self._win.deiconify()
        self._win.update_idletasks()
        self._apply_noactivate_style()
        user32.ShowWindow(self._hwnd, SW_SHOWNOACTIVATE)
        user32.SetWindowPos(
            self._hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )

    def _hide_window(self) -> None:
        if self._hwnd:
            user32.ShowWindow(self._hwnd, SW_HIDE)
        if self._win:
            self._win.withdraw()

    def _on_canvas_click(self, event: tk.Event) -> None:
        if self._mode != "copy":
            return
        x, y = event.x, event.y
        if self._copy_btn_bounds and _in_bounds(x, y, self._copy_btn_bounds):
            if self._copy_text:
                set_clipboard_text(self._copy_text)
            self._cancel_auto_hide()
            self._mode = "notice"
            self._label = "Texto copiado al portapapeles"
            self._render()
            self._show_window_noactivate()
            if self._root is not None:
                self._hide_after_id = self._root.after(1500, self._auto_hide)
        elif self._close_btn_bounds and _in_bounds(x, y, self._close_btn_bounds):
            self._cancel_auto_hide()
            self._mode = "hidden"
            self._hide_window()

    def _render(self) -> None:
        c = self._canvas
        if c is None or self._win is None:
            return
        c.delete("all")
        self._copy_btn_bounds = None
        self._close_btn_bounds = None

        if self._mode == "copy":
            w, h = 420, 88
            c.configure(width=w, height=h)
            _draw_rounded_rect(c, 2, 2, w - 2, h - 2, 16, fill="#18181B", outline="#3F3F46", width=1.5)
            c.create_text(18, 22, text=self._label, fill="#F59E0B", anchor="w", font=("Segoe UI", 9, "bold"))
            preview = self._copy_text.replace("\n", " ").strip()
            if len(preview) > 48:
                preview = preview[:45] + "..."
            c.create_text(18, 52, text=preview or "(vacío)", fill="#E4E4E7", anchor="w", font=("Segoe UI", 10))

            # Copy button
            bx1, by1, bx2, by2 = w - 116, 26, w - 42, 62
            _draw_rounded_rect(c, bx1, by1, bx2, by2, 10, fill="#2563EB", outline="#3B82F6", width=1)
            c.create_text((bx1 + bx2) // 2, (by1 + by2) // 2, text="Copiar", fill="#FFFFFF", font=("Segoe UI", 9, "bold"))
            self._copy_btn_bounds = (bx1, by1, bx2, by2)

            # Close button
            cx1, cy1, cx2, cy2 = w - 34, 26, w - 12, 62
            c.create_text((cx1 + cx2) // 2, (cy1 + cy2) // 2, text="✕", fill="#A1A1AA", font=("Segoe UI", 10, "bold"))
            self._close_btn_bounds = (cx1, cy1, cx2, cy2)
            return

        w = max(230, min(420, 96 + len(self._label) * 7))
        h = 44
        c.configure(width=w, height=h)
        _draw_rounded_rect(c, 2, 2, w - 2, h - 2, 20, fill="#18181B", outline="#3F3F46", width=1.5)

        if self._mode == "listening":
            if self._action_mode == "rewrite":
                dot_color = "#A855F7" if (self._tick // 8) % 2 == 0 else "#C084FC"
            else:
                dot_color = "#EF4444" if (self._tick // 8) % 2 == 0 else "#F87171"
            c.create_oval(16, 17, 26, 27, fill=dot_color, outline="")
            for idx, lvl in enumerate(self._bars):
                bx = 34 + idx * 5
                bh = max(4, int(lvl * 18))
                by1 = 22 - bh // 2
                by2 = 22 + (bh + 1) // 2
                c.create_line(bx, by1, bx, by2, fill="#F4F4F5", width=2.5, capstyle=tk.ROUND)
            c.create_text(76, 22, text=self._label, fill="#F4F4F5", anchor="w", font=("Segoe UI", 10, "bold"))
        elif self._mode == "transcribing":
            active_dot = "#A855F7" if self._action_mode == "rewrite" else "#60A5FA"
            phase = self._tick % 12
            for idx in range(3):
                r = 4 if (phase // 4) == idx else 2.5
                color = active_dot if (phase // 4) == idx else "#52525B"
                cx = 20 + idx * 10
                c.create_oval(cx - r, 22 - r, cx + r, 22 + r, fill=color, outline="")
            c.create_text(54, 22, text=self._label, fill="#E4E4E7", anchor="w", font=("Segoe UI", 10, "bold"))
        else:
            c.create_oval(16, 17, 26, 27, fill="#10B981", outline="")
            c.create_text(36, 22, text=self._label, fill="#E4E4E7", anchor="w", font=("Segoe UI", 10))


def _in_bounds(x: int, y: int, box: tuple[int, int, int, int]) -> bool:
    return box[0] <= x <= box[2] and box[1] <= y <= box[3]


def _draw_rounded_rect(
    canvas: tk.Canvas,
    x1: int,
    y1: int,
    x2: int,
    y2: int,
    r: int,
    **kwargs,
) -> int:
    points = [
        x1 + r, y1,
        x2 - r, y1,
        x2, y1,
        x2, y1 + r,
        x2, y2 - r,
        x2, y2,
        x2 - r, y2,
        x1 + r, y2,
        x1, y2,
        x1, y2 - r,
        x1, y1 + r,
        x1, y1,
    ]
    return canvas.create_polygon(points, smooth=True, **kwargs)
