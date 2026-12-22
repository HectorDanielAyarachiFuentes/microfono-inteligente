"""Main orchestrator tying hook worker, audio recording, Gemini/Whisper, pill, tray, and paste."""

from __future__ import annotations

import ctypes
import json
import logging
import os
import queue
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Callable

from .audio import AudioRecorder
from .config import AppConfig, VK_NAMES, ensure_config_file, load_config, resolve_config_path
from .gemini_engine import GeminiTranscriber
from .pill import FloatingPill
from .transcriber import WhisperTranscriber
from .tray import TrayController
from .win_input import (
    get_clipboard_text,
    get_foreground_window_info,
    send_paste_chord,
    set_clipboard_text,
)

log = logging.getLogger("qw-win")
CREATE_NO_WINDOW = 0x08000000


def _short_error(exc: Exception) -> str:
    msg = str(exc)
    if "503" in msg or "UNAVAILABLE" in msg:
        return "Gemini saturado (503) · reintentá"
    if "429" in msg or "RESOURCE_EXHAUSTED" in msg:
        return "Límite de cuota Gemini (429)"
    if "API_KEY_INVALID" in msg or "401" in msg or "403" in msg:
        return "API key de Gemini inválida"
    if "504" in msg or "timed out" in msg.lower() or "DEADLINE_EXCEEDED" in msg:
        return "Tiempo de espera agotado (ver red)"
    first = msg.splitlines()[0] if msg else type(exc).__name__
    return first[:48]


def default_log_path() -> Path:
    base = os.environ.get("LOCALAPPDATA")
    if base:
        return Path(base) / "quick-write" / "qw-win.log"
    return Path.home() / "qw-win.log"


def setup_logging(log_path: Path | None = None) -> Path:
    target = log_path or default_log_path()
    target.parent.mkdir(parents=True, exist_ok=True)
    # Under pythonw.exe stdout/stderr are None; route them to devnull so third-party libs never crash
    if sys.stdout is None:
        sys.stdout = open(os.devnull, "w", encoding="utf-8")
    if sys.stderr is None:
        sys.stderr = open(os.devnull, "w", encoding="utf-8")
    handlers: list[logging.Handler] = [
        logging.FileHandler(target, encoding="utf-8"),
    ]
    if sys.stderr is not None and sys.stderr.name != os.devnull:
        handlers.append(logging.StreamHandler(sys.stderr))
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s.%(msecs)03d %(levelname)s %(message)s",
        datefmt="%H:%M:%S",
        handlers=handlers,
    )
    return target


class HookClient:
    """Supervises the isolated qw_win.hook_worker subprocess and restarts it if needed."""

    def __init__(
        self,
        config_path: Path,
        on_start: Callable[[bool, str], None],
        on_stop: Callable[[], None],
        on_cancel: Callable[[], None],
    ) -> None:
        self._config_path = config_path
        self._on_start = on_start
        self._on_stop = on_stop
        self._on_cancel = on_cancel

        self._lock = threading.Lock()
        self._proc: subprocess.Popen[str] | None = None
        self._stopping = False
        self._enabled = True
        self._ready = threading.Event()

    def start(self) -> None:
        self._stopping = False
        self._ready.clear()
        threading.Thread(target=self._supervise, name="HookSupervisor", daemon=True).start()
        self._ready.wait(timeout=5.0)

    def restart(self) -> None:
        """Restart the hook subprocess so updated trigger config takes effect."""
        self.stop()
        self.start()

    def set_enabled(self, enabled: bool) -> None:
        self._enabled = enabled
        self._send({"cmd": "enable", "value": enabled})

    def reset(self) -> None:
        self._send({"cmd": "reset"})

    def stop(self) -> None:
        self._stopping = True
        self._send({"cmd": "quit"})
        with self._lock:
            proc = self._proc
            self._proc = None
        if proc is not None:
            try:
                proc.wait(timeout=1.5)
            except subprocess.TimeoutExpired:
                proc.kill()

    def _send(self, payload: dict[str, object]) -> None:
        with self._lock:
            proc = self._proc
        if proc is None or proc.stdin is None or proc.poll() is not None:
            return
        try:
            proc.stdin.write(json.dumps(payload) + "\n")
            proc.stdin.flush()
        except OSError:
            pass

    def _supervise(self) -> None:
        while not self._stopping:
            cmd = [sys.executable, "-m", "qw_win.hook_worker"]
            if self._config_path.is_file():
                cmd.append(str(self._config_path))
            proc = subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                creationflags=CREATE_NO_WINDOW,
            )
            with self._lock:
                self._proc = proc
            if not self._enabled:
                self._send({"cmd": "enable", "value": False})

            assert proc.stdout is not None
            for raw_line in proc.stdout:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    continue
                ev = msg.get("event")
                if ev == "ready":
                    triggers = ", ".join(str(t) for t in msg.get("triggers", []))
                    log.info("Hook active on triggers: %s", triggers)
                    self._ready.set()
                elif ev == "trigger":
                    log.info("Trigger pressed: %s", msg.get("name"))
                elif ev == "start":
                    self._on_start(
                        bool(msg.get("hands_free", False)),
                        str(msg.get("mode", "dictate")),
                    )
                elif ev == "stop":
                    self._on_stop()
                elif ev == "cancel":
                    self._on_cancel()

            rc = proc.wait()
            err_text = ""
            if proc.stderr is not None:
                err_text = proc.stderr.read().strip()
            if self._stopping:
                return
            log.warning(
                "Hook worker exited unexpectedly (code=%s)%s; restarting...",
                rc,
                f": {err_text}" if err_text else "",
            )
            time.sleep(0.5)


class QuickWriteApp:
    """Coordinates trigger hook worker, audio capture, Gemini/Whisper backends, UI, and pasting."""

    def __init__(self, config: AppConfig, config_path: Path, log_path: Path) -> None:
        self.config = config
        self.config_path = config_path
        self.log_path = log_path

        self._enabled = True
        self._recording = False
        self._active_mode = "dictate"
        self._rewrite_clipboard: str | None = None
        self._status_text = "Iniciando..."
        self._jobs: queue.Queue[tuple[str, object]] = queue.Queue()
        self._stop_event = threading.Event()
        self._restore_timer: threading.Timer | None = None
        self._restore_token = 0

        self.pill = FloatingPill(on_quit=self.quit)
        self.recorder = AudioRecorder(
            sample_rate=config.audio.sample_rate,
            min_duration=config.audio.min_duration,
            device=config.audio.device,
            on_level=self.pill.update_level,
        )
        self.gemini = GeminiTranscriber(config.gemini)
        self.transcriber = WhisperTranscriber(config.whisper)
        self.hook = HookClient(
            config_path=config_path,
            on_start=self.on_start,
            on_stop=self.on_stop,
            on_cancel=self.on_cancel,
        )
        self.tray = TrayController(
            get_status=lambda: self._status_text,
            is_enabled=lambda: self._enabled,
            get_language=lambda: self.config.whisper.language,
            get_provider=lambda: self.config.backend.provider,
            on_toggle_enabled=self.toggle_enabled,
            on_set_language=self.set_language,
            on_set_provider=self.set_provider,
            on_open_config=self.open_config,
            on_reload_config=self.reload_config,
            on_open_log=self.open_log,
            on_quit=self.quit,
        )

    def _should_use_gemini(self) -> bool:
        provider = self.config.backend.provider
        if provider == "whisper":
            return False
        if provider == "gemini":
            return self.gemini.is_configured or not self.config.backend.fallback_to_whisper
        # "auto"
        return self.gemini.is_configured

    def _active_backend_label(self) -> str:
        if self._should_use_gemini() and self.gemini.is_configured:
            return self.gemini.backend_summary
        return self.transcriber.backend_summary

    def on_start(self, hands_free: bool, mode: str = "dictate") -> None:
        self._recording = True
        self._jobs.put(("start", (hands_free, mode)))

    def on_stop(self) -> None:
        self._recording = False
        self._jobs.put(("stop", None))

    def on_cancel(self) -> None:
        self._recording = False
        self._jobs.put(("cancel", None))

    def toggle_enabled(self) -> None:
        self._enabled = not self._enabled
        self.hook.set_enabled(self._enabled)
        if self._enabled:
            self._set_idle_status()
        else:
            self._recording = False
            self._status_text = "Pausado"
            self.tray.set_state("paused", "Quick Write (Pausado)")
            self.pill.hide()

    def set_language(self, lang: str) -> None:
        self.transcriber.set_language(lang)
        self.config.whisper.language = lang
        self.pill.show_notice(f"Idioma: {lang}", 1600)
        self.tray.set_state("ready" if self._enabled else "paused")

    def set_provider(self, provider: str) -> None:
        self.config.backend.provider = provider
        if provider == "gemini" and not self.gemini.is_configured:
            self.pill.show_notice("Falta GEMINI_API_KEY en config.toml", 2600)
        elif provider == "whisper" and not self.transcriber.is_loaded:
            threading.Thread(target=self._preload_whisper, name="WhisperPreload", daemon=True).start()
            self.pill.show_notice("Cargando Whisper local...", 2000)
        else:
            self.pill.show_notice(f"Motor: {self._active_backend_label()}", 1800)
        self._set_idle_status()

    def open_config(self) -> None:
        path = ensure_config_file(self.config_path)
        os.startfile(str(path))  # type: ignore[attr-defined]

    def reload_config(self) -> None:
        try:
            new_cfg = load_config(self.config_path)
        except Exception as exc:
            log.exception("Failed to reload config")
            self.pill.show_notice(f"Error en config.toml: {exc}", 3200)
            return

        self.config = new_cfg
        self.recorder.sample_rate = new_cfg.audio.sample_rate
        self.recorder.min_duration = new_cfg.audio.min_duration
        self.recorder.device = new_cfg.audio.device
        self.gemini = GeminiTranscriber(new_cfg.gemini)
        self.transcriber = WhisperTranscriber(new_cfg.whisper)
        self.hook.restart()
        self._set_idle_status()
        self.pill.show_notice(f"Config recargada · {self._active_backend_label()}", 2200)
        if not self._should_use_gemini():
            threading.Thread(target=self._preload_whisper, name="WhisperPreload", daemon=True).start()

    def open_log(self) -> None:
        if self.log_path.exists():
            os.startfile(str(self.log_path))  # type: ignore[attr-defined]

    def run(self) -> None:
        """Start worker, backend init, hook worker, tray icon, and pill mainloop."""
        self._enable_dpi_awareness()
        worker = threading.Thread(target=self._worker_loop, name="QuickWriteWorker", daemon=True)
        worker.start()

        def _bootstrap() -> None:
            self.tray.start()
            self.hook.start()
            threading.Thread(target=self._init_backend, name="BackendInit", daemon=True).start()

        self.pill.run_mainloop(on_ready=_bootstrap)

    def quit(self) -> None:
        if self._stop_event.is_set():
            return
        self._stop_event.set()
        self._jobs.put(("quit", None))
        self.hook.stop()
        self.recorder.cancel()
        self.tray.stop()
        self.pill.shutdown()

    def _enable_dpi_awareness(self) -> None:
        try:
            ctypes.WinDLL("shcore").SetProcessDpiAwareness(1)
        except Exception:
            try:
                ctypes.WinDLL("user32").SetProcessDPIAware()
            except Exception:
                pass

    def _init_backend(self) -> None:
        trigger_names = ", ".join(VK_NAMES.get(vk, hex(vk)) for vk in self.config.triggers)
        if self._should_use_gemini() and self.gemini.is_configured:
            self._set_idle_status()
            log.info("Using %s", self.gemini.backend_summary)
            self.pill.show_notice(f"Listo · {self.gemini.backend_summary} ({trigger_names})", 2600)
            return

        if self.config.backend.provider == "gemini" and not self.gemini.is_configured:
            log.warning("GEMINI_API_KEY missing; falling back to local Whisper")
            if not self.config.backend.fallback_to_whisper:
                self._update_status("error", "Falta GEMINI_API_KEY")
                self.pill.show_notice("Agregá GEMINI_API_KEY en config.toml", 3600)
                return

        self._preload_whisper(announce_triggers=trigger_names)

    def _preload_whisper(self, announce_triggers: str | None = None) -> None:
        try:
            self.transcriber.ensure_loaded(
                on_status=lambda msg: self._update_status("loading", msg)
            )
            self._set_idle_status()
            if announce_triggers:
                suffix = " (sin GEMINI_API_KEY)" if self.config.backend.provider == "gemini" else ""
                self.pill.show_notice(
                    f"Listo · Mantené {announce_triggers} para dictar{suffix}", 2600
                )
        except Exception as exc:
            log.exception("Failed to load Whisper model")
            self._status_text = f"Error cargando modelo: {exc}"
            self.tray.set_state("error", self._status_text)
            self.pill.show_notice("Error al cargar faster-whisper (ver log)", 4000)

    def _set_idle_status(self) -> None:
        if not self._enabled:
            return
        backend = self._active_backend_label()
        self._status_text = f"Listo · {backend}"
        self.tray.set_state("ready", f"Quick Write · {backend}")

    def _update_status(self, icon_state: str, msg: str) -> None:
        self._status_text = msg
        self.tray.set_state(icon_state, msg)

    def _worker_loop(self) -> None:
        while not self._stop_event.is_set():
            cmd, payload = self._jobs.get()
            if cmd == "quit":
                return
            elif cmd == "start":
                hands_free, mode = payload  # type: ignore[misc]
                self._handle_start(bool(hands_free), str(mode))
            elif cmd == "stop":
                self._handle_stop()
            elif cmd == "cancel":
                self._handle_cancel()

    def _handle_start(self, hands_free: bool, mode: str) -> None:
        if not self._recording:
            return
        self._cancel_restore_timer()
        self._active_mode = mode
        if mode == "rewrite" and self.config.backend.rewrite_with_clipboard:
            self._rewrite_clipboard = get_clipboard_text()
        else:
            self._rewrite_clipboard = None

        try:
            self.recorder.start()
        except Exception as exc:
            log.exception("Could not start audio recording")
            self._recording = False
            self.hook.reset()
            self.pill.show_notice(f"Error de micrófono: {exc}", 3200)
            self._set_idle_status()
            return

        self._update_status("listening", "Modo IA..." if mode == "rewrite" else "Escuchando...")
        self.pill.show_listening(hands_free=hands_free, mode=mode)
        log.info("Recording started (mode=%s, hands_free=%s)", mode, hands_free)

    def _handle_cancel(self) -> None:
        self.recorder.cancel()
        self._rewrite_clipboard = None
        self.pill.hide()
        self._set_idle_status()
        log.info("Recording cancelled")

    def _handle_stop(self) -> None:
        audio = self.recorder.stop()
        mode = self._active_mode
        clipboard_ctx = self._rewrite_clipboard
        self._rewrite_clipboard = None

        if audio is None:
            self.pill.hide()
            self._set_idle_status()
            log.info("Recording discarded (too short or silent)")
            return

        target_win = get_foreground_window_info()
        use_gemini = self._should_use_gemini()

        if mode == "rewrite" and not self.gemini.is_configured:
            self.pill.show_notice("Modo IA requiere GEMINI_API_KEY en config.toml", 3000)
            self._set_idle_status()
            return

        if use_gemini:
            status_msg = "Generando con Gemini..." if mode == "rewrite" else "Transcribiendo..."
        else:
            status_msg = (
                "Transcribiendo..."
                if self.transcriber.is_loaded
                else f"Cargando {self.config.whisper.model}..."
            )
        self._update_status("transcribing", status_msg)
        self.pill.show_transcribing(status_msg, mode=mode)

        try:
            text = self._process_audio(audio, mode, use_gemini, clipboard_ctx)
        except Exception as exc:
            log.exception("Audio processing failed")
            self.pill.show_notice(_short_error(exc), 3200)
            self._set_idle_status()
            return

        if not text:
            self.pill.show_notice("No se detectó voz", 1800)
            self._set_idle_status()
            return

        self._deliver_text(text, target_win)
        self._set_idle_status()

    def _process_audio(
        self,
        audio,
        mode: str,
        use_gemini: bool,
        clipboard_ctx: str | None,
    ) -> str:
        if use_gemini and self.gemini.is_configured:
            try:
                return self.gemini.process_audio(
                    audio=audio,
                    sample_rate=self.config.audio.sample_rate,
                    language=self.config.whisper.language,
                    mode=mode,
                    initial_prompt=self.config.whisper.initial_prompt,
                    clipboard_context=clipboard_ctx,
                )
            except Exception as exc:
                if mode == "dictate" and self.config.backend.fallback_to_whisper:
                    log.warning("Gemini API failed (%s); falling back to local Whisper", exc)
                    self.pill.show_transcribing("Fallback a Whisper local...", mode=mode)
                    return self.transcriber.transcribe(audio)
                raise

        if mode == "rewrite":
            raise RuntimeError("El modo IA requiere Gemini API")
        return self.transcriber.transcribe(audio)

    def _deliver_text(self, text: str, target_win) -> None:
        if target_win and target_win.is_terminal and not self.config.dictate_in_terminals:
            log.info("Terminal %s blocked by config; showing copy card", target_win.exe_name)
            self.pill.show_copy_card(text, header=f"Terminal ({target_win.exe_name}) bloqueada")
            return

        saved_clipboard = get_clipboard_text() if self.config.restore_clipboard else None

        if not set_clipboard_text(text):
            log.warning("Could not write clipboard; showing copy card")
            self.pill.show_copy_card(text, header="No se pudo usar el portapapeles")
            return

        time.sleep(0.05)
        shortcut = (
            self.config.terminal_paste
            if (target_win and target_win.is_terminal)
            else "ctrl+v"
        )
        try:
            send_paste_chord(shortcut)
            self.pill.hide()
            log.info(
                "Pasted %d chars into %s via %s",
                len(text),
                target_win.exe_name if target_win else "unknown",
                shortcut,
            )
        except Exception as exc:
            log.exception("SendInput paste failed (%s)", exc)
            self.pill.show_copy_card(text, header="Copiado · Pegá con Ctrl+V")
            return

        if self.config.restore_clipboard and saved_clipboard is not None:
            self._schedule_clipboard_restore(saved_clipboard)

    def _cancel_restore_timer(self) -> None:
        if self._restore_timer is not None:
            self._restore_timer.cancel()
            self._restore_timer = None

    def _schedule_clipboard_restore(self, saved_text: str) -> None:
        self._cancel_restore_timer()
        self._restore_token += 1
        token = self._restore_token

        def _restore() -> None:
            if token == self._restore_token and not self._recording:
                set_clipboard_text(saved_text)
                log.info("Restored previous clipboard text")

        t = threading.Timer(self.config.restore_delay, _restore)
        t.daemon = True
        t.start()
        self._restore_timer = t


def main(argv: list[str] | None = None) -> None:
    args = sys.argv[1:] if argv is None else argv
    explicit_cfg = args[0] if args else None
    cfg_path = resolve_config_path(explicit_cfg)
    log_path = setup_logging()
    config = load_config(cfg_path)
    log.info("Starting quick-write-windows (config=%s)", cfg_path)
    app = QuickWriteApp(config=config, config_path=cfg_path, log_path=log_path)
    app.run()
