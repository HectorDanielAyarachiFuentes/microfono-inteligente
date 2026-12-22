"""Tests for Windows terminal detection, paste delivery, and clipboard restore."""

from pathlib import Path

from qw_win.app import QuickWriteApp
from qw_win.config import AppConfig
from qw_win.win_input import PASTE_CHORDS, WindowInfo, is_terminal_window


def test_terminal_detection() -> None:
    assert is_terminal_window("WindowsTerminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS") is True
    assert is_terminal_window("powershell.exe", "ConsoleWindowClass") is True
    assert is_terminal_window("pwsh.exe", "ConsoleWindowClass") is True
    assert is_terminal_window("alacritty.exe", "Window Class") is True
    assert is_terminal_window("antigravity.exe", "Chrome_WidgetWin_1") is False
    assert is_terminal_window("notepad.exe", "Notepad") is False


def test_paste_chords_defined() -> None:
    assert "ctrl+v" in PASTE_CHORDS
    assert "ctrl+shift+v" in PASTE_CHORDS
    assert "shift+insert" in PASTE_CHORDS


def test_deliver_text_blocks_terminal_and_shows_copy_card(monkeypatch, tmp_path: Path) -> None:
    cfg = AppConfig(dictate_in_terminals=False)
    app = QuickWriteApp(cfg, tmp_path / "config.toml", tmp_path / "qw.log")
    shown: list[tuple[str, str]] = []
    monkeypatch.setattr(app.pill, "show_copy_card", lambda text, header="": shown.append((header, text)))

    term = WindowInfo(1, 100, "windowsterminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS", "PowerShell", True)
    app._deliver_text("hola mundo", term)
    assert len(shown) == 1
    assert shown[0][1] == "hola mundo"
    assert "windowsterminal.exe" in shown[0][0]


def test_deliver_text_pastes_into_terminal_when_enabled(monkeypatch, tmp_path: Path) -> None:
    cfg = AppConfig(dictate_in_terminals=True, terminal_paste="ctrl+shift+v", restore_clipboard=True)
    app = QuickWriteApp(cfg, tmp_path / "config.toml", tmp_path / "qw.log")

    writes: list[str] = []
    chords: list[str] = []
    scheduled: list[str] = []

    monkeypatch.setattr("qw_win.app.get_clipboard_text", lambda: "previo")
    monkeypatch.setattr("qw_win.app.set_clipboard_text", lambda txt: writes.append(txt) or True)
    monkeypatch.setattr("qw_win.app.send_paste_chord", lambda sc: chords.append(sc))
    monkeypatch.setattr("qw_win.app.time.sleep", lambda _s: None)
    monkeypatch.setattr(app.pill, "hide", lambda: None)
    monkeypatch.setattr(app, "_schedule_clipboard_restore", lambda prev: scheduled.append(prev))

    term = WindowInfo(1, 100, "windowsterminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS", "PowerShell", True)
    app._deliver_text("git status", term)

    assert writes == ["git status"]
    assert chords == ["ctrl+shift+v"]
    assert scheduled == ["previo"]


def test_deliver_text_pastes_into_normal_app_with_ctrl_v(monkeypatch, tmp_path: Path) -> None:
    cfg = AppConfig(dictate_in_terminals=False, restore_clipboard=False)
    app = QuickWriteApp(cfg, tmp_path / "config.toml", tmp_path / "qw.log")

    writes: list[str] = []
    chords: list[str] = []
    monkeypatch.setattr("qw_win.app.set_clipboard_text", lambda txt: writes.append(txt) or True)
    monkeypatch.setattr("qw_win.app.send_paste_chord", lambda sc: chords.append(sc))
    monkeypatch.setattr("qw_win.app.time.sleep", lambda _s: None)
    monkeypatch.setattr(app.pill, "hide", lambda: None)

    win = WindowInfo(2, 200, "antigravity.exe", "Chrome_WidgetWin_1", "Antigravity", False)
    app._deliver_text("implementar tests", win)

    assert writes == ["implementar tests"]
    assert chords == ["ctrl+v"]
