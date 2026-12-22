"""Configuration loading and validation for quick-write-windows."""

from __future__ import annotations

import os
import shutil
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

KEYS: dict[str, int] = {
    "left-ctrl": 0xA2,
    "right-ctrl": 0xA3,
    "left-shift": 0xA0,
    "right-shift": 0xA1,
    "left-alt": 0xA4,
    "right-alt": 0xA5,
    "left-super": 0x5B,
    "left-win": 0x5B,
    "right-super": 0x5C,
    "right-win": 0x5C,
    "caps-lock": 0x14,
    "menu": 0x5D,
    "insert": 0x2D,
    "pause": 0x13,
    "scroll-lock": 0x91,
    **{f"f{n}": 0x6F + n for n in range(1, 13)},
}

VK_NAMES: dict[int, str] = {
    0xA2: "left-ctrl",
    0xA3: "right-ctrl",
    0xA0: "left-shift",
    0xA1: "right-shift",
    0xA4: "left-alt",
    0xA5: "right-alt",
    0x5B: "left-super",
    0x5C: "right-super",
    0x14: "caps-lock",
    0x5D: "menu",
    0x2D: "insert",
    0x13: "pause",
    0x91: "scroll-lock",
    **{0x6F + n: f"f{n}" for n in range(1, 13)},
}

VALID_TERMINAL_PASTES = ("ctrl+shift+v", "ctrl+v", "shift+insert")
VALID_MODES = ("dictate", "rewrite")
VALID_PROVIDERS = ("auto", "gemini", "whisper")
VALID_THINKING_LEVELS = ("minimal", "low", "medium", "high")
VALID_WHISPER_MODELS = (
    "tiny",
    "tiny.en",
    "base",
    "base.en",
    "small",
    "small.en",
    "medium",
    "medium.en",
    "large-v2",
    "large-v3",
    "large-v3-turbo",
    "turbo",
)


@dataclass
class TriggerConfig:
    """Single key trigger configuration."""

    hold: str = "right-shift"
    delay: float = 0.25
    mode: str = "dictate"


@dataclass
class BackendConfig:
    """Transcription backend selection and fallback behavior."""

    provider: str = "auto"
    fallback_to_whisper: bool = True
    rewrite_with_clipboard: bool = False


@dataclass
class GeminiConfig:
    """Settings for Google Gemini API audio dictation and rewrite mode."""

    api_key: str = ""
    model: str = "gemini-helium"
    fallback_models: list[str] = field(
        default_factory=lambda: ["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"]
    )
    thinking_level: str = "minimal"
    timeout: float = 15.0

    def effective_api_key(self) -> str:
        """Return explicit config api_key or GEMINI_API_KEY from environment."""
        return self.api_key.strip() or os.environ.get("GEMINI_API_KEY", "").strip()


@dataclass
class WhisperConfig:
    """Settings for the local faster-whisper transcription engine."""

    model: str = "small"
    language: str = "es"
    device: str = "auto"
    compute_type: str = "auto"
    beam_size: int = 5
    initial_prompt: str = ""


@dataclass
class AudioConfig:
    """Microphone capture settings."""

    device: str = ""
    sample_rate: int = 16000
    min_duration: float = 0.25


@dataclass
class AppConfig:
    """Complete application configuration."""

    triggers: dict[int, float] = field(default_factory=lambda: {KEYS["right-shift"]: 0.25})
    trigger_modes: dict[int, str] = field(default_factory=lambda: {KEYS["right-shift"]: "dictate"})
    dictate_in_terminals: bool = False
    terminal_paste: str = "ctrl+shift+v"
    restore_clipboard: bool = True
    restore_delay: float = 1.5
    hands_free_limit: float = 115.0
    backend: BackendConfig = field(default_factory=BackendConfig)
    gemini: GeminiConfig = field(default_factory=GeminiConfig)
    whisper: WhisperConfig = field(default_factory=WhisperConfig)
    audio: AudioConfig = field(default_factory=AudioConfig)


def project_root() -> Path:
    """Return the root directory of quick-write-windows."""
    return Path(__file__).resolve().parent.parent


def default_config_paths() -> list[Path]:
    """Return candidate configuration paths in priority order."""
    candidates = [project_root() / "config.toml"]
    appdata = os.environ.get("APPDATA")
    if appdata:
        candidates.append(Path(appdata) / "quick-write" / "config.toml")
    return candidates


def resolve_config_path(explicit: str | Path | None = None) -> Path:
    """Find an existing config file path or return the default location."""
    if explicit is not None:
        return Path(explicit)
    for candidate in default_config_paths():
        if candidate.is_file():
            return candidate
    return default_config_paths()[0]


def ensure_config_file(path: Path | None = None) -> Path:
    """Create config.toml from config.example.toml if it does not exist yet."""
    target = resolve_config_path(path)
    if not target.exists():
        target.parent.mkdir(parents=True, exist_ok=True)
        example = project_root() / "config.example.toml"
        if example.is_file():
            shutil.copyfile(example, target)
        else:
            target.write_text("", encoding="utf-8")
    return target


def load_config(path: str | Path | None = None) -> AppConfig:
    """Load and validate configuration from TOML, falling back to defaults."""
    resolved = resolve_config_path(path)
    if not resolved.is_file():
        return AppConfig()

    with resolved.open("rb") as f:
        raw = tomllib.load(f)

    triggers: dict[int, float] = {}
    trigger_modes: dict[int, str] = {}
    raw_triggers = raw.get("trigger") or [{"hold": "right-shift", "delay": 0.25, "mode": "dictate"}]
    if not isinstance(raw_triggers, list):
        raise ValueError(f"{resolved}: [[trigger]] must be a list of tables")

    for entry in raw_triggers:
        if not isinstance(entry, dict):
            raise ValueError(f"{resolved}: each [[trigger]] entry must be a table")
        hold = str(entry.get("hold", "")).strip().lower()
        if hold not in KEYS:
            raise ValueError(
                f"{resolved}: unknown trigger key {hold!r}; valid keys: {', '.join(KEYS)}"
            )
        delay = float(entry.get("delay", 0.25))
        if delay < 0:
            raise ValueError(f"{resolved}: trigger delay must be >= 0 (got {delay})")
        mode = str(entry.get("mode", "dictate")).strip().lower()
        if mode not in VALID_MODES:
            raise ValueError(
                f"{resolved}: trigger mode must be one of {VALID_MODES}, got {mode!r}"
            )
        vk = KEYS[hold]
        triggers[vk] = delay
        trigger_modes[vk] = mode

    terminal_paste = str(raw.get("terminal_paste", "ctrl+shift+v")).strip().lower()
    if terminal_paste not in VALID_TERMINAL_PASTES:
        raise ValueError(
            f"{resolved}: terminal_paste must be one of {VALID_TERMINAL_PASTES}, got {terminal_paste!r}"
        )

    restore_delay = float(raw.get("restore_delay", 1.5))
    if restore_delay < 0:
        raise ValueError(f"{resolved}: restore_delay must be >= 0")

    hands_free_limit = float(raw.get("hands_free_limit", 115.0))
    if hands_free_limit <= 0:
        raise ValueError(f"{resolved}: hands_free_limit must be > 0")

    b_raw = raw.get("backend") or {}
    provider = str(b_raw.get("provider", "auto")).strip().lower() or "auto"
    if provider not in VALID_PROVIDERS:
        raise ValueError(
            f"{resolved}: backend.provider must be one of {VALID_PROVIDERS}, got {provider!r}"
        )
    backend = BackendConfig(
        provider=provider,
        fallback_to_whisper=bool(b_raw.get("fallback_to_whisper", True)),
        rewrite_with_clipboard=bool(b_raw.get("rewrite_with_clipboard", False)),
    )

    g_raw = raw.get("gemini") or {}
    thinking = str(g_raw.get("thinking_level", "minimal")).strip().lower() or "minimal"
    if thinking not in VALID_THINKING_LEVELS:
        raise ValueError(
            f"{resolved}: gemini.thinking_level must be one of {VALID_THINKING_LEVELS}, got {thinking!r}"
        )
    raw_fb = g_raw.get("fallback_models")
    if raw_fb is None:
        fallback_models = ["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"]
    else:
        fallback_models = [str(m).strip() for m in raw_fb if str(m).strip()]

    gemini = GeminiConfig(
        api_key=str(g_raw.get("api_key", "")).strip(),
        model=str(g_raw.get("model", "gemini-helium")).strip() or "gemini-helium",
        fallback_models=fallback_models,
        thinking_level=thinking,
        timeout=max(2.0, float(g_raw.get("timeout", 15.0))),
    )

    w_raw = raw.get("whisper") or {}
    whisper = WhisperConfig(
        model=str(w_raw.get("model", "small")).strip(),
        language=str(w_raw.get("language", "es")).strip().lower() or "es",
        device=str(w_raw.get("device", "auto")).strip().lower() or "auto",
        compute_type=str(w_raw.get("compute_type", "auto")).strip().lower() or "auto",
        beam_size=max(1, int(w_raw.get("beam_size", 5))),
        initial_prompt=str(w_raw.get("initial_prompt", "")),
    )

    a_raw = raw.get("audio") or {}
    audio = AudioConfig(
        device=str(a_raw.get("device", "")).strip(),
        sample_rate=max(8000, int(a_raw.get("sample_rate", 16000))),
        min_duration=max(0.05, float(a_raw.get("min_duration", 0.25))),
    )

    return AppConfig(
        triggers=triggers,
        trigger_modes=trigger_modes,
        dictate_in_terminals=bool(raw.get("dictate_in_terminals", False)),
        terminal_paste=terminal_paste,
        restore_clipboard=bool(raw.get("restore_clipboard", True)),
        restore_delay=restore_delay,
        hands_free_limit=hands_free_limit,
        backend=backend,
        gemini=gemini,
        whisper=whisper,
        audio=audio,
    )
