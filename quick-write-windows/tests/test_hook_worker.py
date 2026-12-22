"""Tests for the isolated HookClient / hook_worker subprocess."""

import ctypes
import time
from pathlib import Path

from qw_win.app import HookClient
from qw_win.win_input import INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, user32


def test_hook_worker_receives_hold_and_release_modes(tmp_path: Path) -> None:
    cfg = tmp_path / "config.toml"
    cfg.write_text(
        '[[trigger]]\nhold = "f11"\ndelay = 0.1\nmode = "dictate"\n'
        '[[trigger]]\nhold = "f12"\ndelay = 0.1\nmode = "rewrite"\n',
        encoding="utf-8",
    )

    events: list[tuple[str, object]] = []
    client = HookClient(
        config_path=cfg,
        on_start=lambda hf, mode: events.append(("start", (hf, mode))),
        on_stop=lambda: events.append(("stop", None)),
        on_cancel=lambda: events.append(("cancel", None)),
    )
    client.start()
    try:
        down = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=0x7A, wScan=0x57, dwFlags=0))
        user32.SendInput(1, ctypes.byref(down), ctypes.sizeof(INPUT))
        time.sleep(0.20)
        up = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=0x7A, wScan=0x57, dwFlags=KEYEVENTF_KEYUP))
        user32.SendInput(1, ctypes.byref(up), ctypes.sizeof(INPUT))
        time.sleep(0.10)

        f12_down = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=0x7B, wScan=0x58, dwFlags=0))
        user32.SendInput(1, ctypes.byref(f12_down), ctypes.sizeof(INPUT))
        time.sleep(0.20)
        f12_up = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=0x7B, wScan=0x58, dwFlags=KEYEVENTF_KEYUP))
        user32.SendInput(1, ctypes.byref(f12_up), ctypes.sizeof(INPUT))
        time.sleep(0.10)
    finally:
        client.stop()

    assert events == [
        ("start", (False, "dictate")),
        ("stop", None),
        ("start", (False, "rewrite")),
        ("stop", None),
    ]
