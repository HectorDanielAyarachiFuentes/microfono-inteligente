"""Tests for TOML configuration parsing and validation."""

from pathlib import Path
import pytest

from qw_win.config import KEYS, load_config


def test_defaults_when_missing(tmp_path: Path) -> None:
    cfg = load_config(tmp_path / "does-not-exist.toml")
    assert cfg.triggers == {KEYS["right-shift"]: 0.25}
    assert cfg.trigger_modes == {KEYS["right-shift"]: "dictate"}
    assert cfg.dictate_in_terminals is False
    assert cfg.terminal_paste == "ctrl+shift+v"
    assert cfg.restore_clipboard is True
    assert cfg.backend.provider == "auto"
    assert cfg.gemini.model == "gemini-helium"
    assert cfg.whisper.model == "small"
    assert cfg.whisper.language == "es"


def test_loads_custom_toml(tmp_path: Path) -> None:
    p = tmp_path / "config.toml"
    p.write_text(
        """
dictate_in_terminals = true
terminal_paste = "shift+insert"
restore_clipboard = false
restore_delay = 0.5
hands_free_limit = 60

[[trigger]]
hold = "right-ctrl"
delay = 0

[[trigger]]
hold = "f9"
delay = 0.2

[whisper]
model = "base"
language = "es"
device = "cpu"
compute_type = "int8"
beam_size = 3
initial_prompt = "Antigravity, Hyprland"

[audio]
device = "HAYLOU"
sample_rate = 16000
min_duration = 0.4
""",
        encoding="utf-8",
    )
    cfg = load_config(p)
    assert cfg.dictate_in_terminals is True
    assert cfg.terminal_paste == "shift+insert"
    assert cfg.restore_clipboard is False
    assert cfg.restore_delay == 0.5
    assert cfg.hands_free_limit == 60
    assert cfg.triggers == {KEYS["right-ctrl"]: 0.0, KEYS["f9"]: 0.2}
    assert cfg.whisper.model == "base"
    assert cfg.whisper.language == "es"
    assert cfg.whisper.device == "cpu"
    assert cfg.whisper.beam_size == 3
    assert cfg.whisper.initial_prompt == "Antigravity, Hyprland"
    assert cfg.audio.device == "HAYLOU"
    assert cfg.audio.min_duration == 0.4


def test_invalid_trigger_key_raises(tmp_path: Path) -> None:
    p = tmp_path / "config.toml"
    p.write_text('[[trigger]]\nhold = "spacebar"\n', encoding="utf-8")
    with pytest.raises(ValueError, match="unknown trigger key"):
        load_config(p)


def test_invalid_terminal_paste_raises(tmp_path: Path) -> None:
    p = tmp_path / "config.toml"
    p.write_text('terminal_paste = "alt+f4"\n', encoding="utf-8")
    with pytest.raises(ValueError, match="terminal_paste"):
        load_config(p)


def test_gemini_and_mode_config(tmp_path: Path) -> None:
    p = tmp_path / "config.toml"
    p.write_text(
        """
[[trigger]]
hold = "right-ctrl"
delay = 0.2
mode = "rewrite"

[backend]
provider = "gemini"
fallback_to_whisper = false
rewrite_with_clipboard = false

[gemini]
api_key = "test-key"
model = "gemini-3.8-flash"
thinking_level = "low"
timeout = 15.0
""",
        encoding="utf-8",
    )
    cfg = load_config(p)
    assert cfg.trigger_modes == {KEYS["right-ctrl"]: "rewrite"}
    assert cfg.backend.provider == "gemini"
    assert cfg.backend.fallback_to_whisper is False
    assert cfg.backend.rewrite_with_clipboard is False
    assert cfg.gemini.effective_api_key() == "test-key"
    assert cfg.gemini.model == "gemini-3.8-flash"
    assert cfg.gemini.thinking_level == "low"


def test_invalid_trigger_mode_raises(tmp_path: Path) -> None:
    p = tmp_path / "config.toml"
    p.write_text('[[trigger]]\nhold = "right-shift"\nmode = "magic"\n', encoding="utf-8")
    with pytest.raises(ValueError, match="trigger mode"):
        load_config(p)
