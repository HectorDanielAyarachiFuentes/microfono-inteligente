"""System tray icon and menu using pystray and Pillow."""

from __future__ import annotations

import threading
from typing import Callable

import pystray
from PIL import Image, ImageDraw

STATE_COLORS: dict[str, str] = {
    "loading": "#F59E0B",
    "ready": "#10B981",
    "listening": "#EF4444",
    "transcribing": "#3B82F6",
    "paused": "#71717A",
    "error": "#DC2626",
}


def _make_icon(color: str) -> Image.Image:
    size = 64
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)
    draw.ellipse((4, 4, size - 4, size - 4), fill="#18181B", outline=color, width=5)
    # Minimalist microphone glyph
    draw.rounded_rectangle((25, 16, 39, 36), radius=7, fill=color)
    draw.arc((20, 22, 44, 42), start=0, end=180, fill=color, width=3)
    draw.line((32, 42, 32, 49), fill=color, width=3)
    draw.line((25, 49, 39, 49), fill=color, width=3)
    return img


class TrayController:
    """Manages the Windows system tray icon and interactive context menu."""

    def __init__(
        self,
        get_status: Callable[[], str],
        is_enabled: Callable[[], bool],
        get_language: Callable[[], str],
        get_provider: Callable[[], str],
        on_toggle_enabled: Callable[[], None],
        on_set_language: Callable[[str], None],
        on_set_provider: Callable[[str], None],
        on_open_config: Callable[[], None],
        on_reload_config: Callable[[], None],
        on_open_log: Callable[[], None],
        on_quit: Callable[[], None],
    ) -> None:
        self._get_status = get_status
        self._is_enabled = is_enabled
        self._get_language = get_language
        self._get_provider = get_provider
        self._on_toggle_enabled = on_toggle_enabled
        self._on_set_language = on_set_language
        self._on_set_provider = on_set_provider
        self._on_open_config = on_open_config
        self._on_reload_config = on_reload_config
        self._on_open_log = on_open_log
        self._on_quit = on_quit

        self._icons = {name: _make_icon(hex_color) for name, hex_color in STATE_COLORS.items()}
        self._icon: pystray.Icon | None = None

    def start(self) -> None:
        """Start the tray icon in a background thread."""
        menu = pystray.Menu(
            pystray.MenuItem(lambda _: self._get_status(), None, enabled=False),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem(
                lambda _: "Pausar dictado" if self._is_enabled() else "Reanudar dictado",
                lambda _icon, _item: self._on_toggle_enabled(),
            ),
            pystray.MenuItem(
                "Motor",
                pystray.Menu(
                    self._provider_item("Automático (Gemini si hay key)", "auto"),
                    self._provider_item("Gemini API", "gemini"),
                    self._provider_item("Whisper local", "whisper"),
                ),
            ),
            pystray.MenuItem(
                "Idioma",
                pystray.Menu(
                    self._lang_item("Español", "es"),
                    self._lang_item("English", "en"),
                    self._lang_item("Português", "pt"),
                    self._lang_item("Automático", "auto"),
                ),
            ),
            pystray.MenuItem("Abrir config.toml", lambda _icon, _item: self._on_open_config()),
            pystray.MenuItem("Recargar config.toml", lambda _icon, _item: self._on_reload_config()),
            pystray.MenuItem("Abrir log", lambda _icon, _item: self._on_open_log()),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem("Salir", lambda _icon, _item: self._on_quit()),
        )
        self._icon = pystray.Icon(
            "quick-write-windows",
            self._icons["loading"],
            "Quick Write Windows",
            menu,
        )
        threading.Thread(target=self._icon.run, name="TrayIcon", daemon=True).start()

    def _lang_item(self, label: str, code: str) -> pystray.MenuItem:
        return pystray.MenuItem(
            label,
            lambda _icon, _item: self._on_set_language(code),
            checked=lambda _: self._get_language() == code,
            radio=True,
        )

    def _provider_item(self, label: str, code: str) -> pystray.MenuItem:
        return pystray.MenuItem(
            label,
            lambda _icon, _item: self._on_set_provider(code),
            checked=lambda _: self._get_provider() == code,
            radio=True,
        )

    def set_state(self, state: str, tooltip: str | None = None) -> None:
        """Update the tray icon color and tooltip."""
        if self._icon is None:
            return
        self._icon.icon = self._icons.get(state, self._icons["ready"])
        if tooltip:
            self._icon.title = tooltip[:120]
        try:
            self._icon.update_menu()
        except Exception:
            pass

    def stop(self) -> None:
        """Remove the tray icon."""
        if self._icon is not None:
            try:
                self._icon.stop()
            except Exception:
                pass
            self._icon = None
