"""Isolated lightweight process for the Win32 WH_KEYBOARD_LL hook.

Running the hook outside the main process guarantees that heavy model loads or
CTranslate2 inference never stall the Python GIL past Windows' LowLevelHooksTimeout.
"""

from __future__ import annotations

import json
import queue
import sys
import threading
import time
from pathlib import Path

from .config import VK_NAMES, load_config
from .state import DictationStateMachine
from .win_input import KeyboardHook


class _PipeEmitter:
    """Non-blocking stdout JSON-line writer so the WH_KEYBOARD_LL hook never blocks on I/O."""

    def __init__(self) -> None:
        self._q: queue.SimpleQueue[str | None] = queue.SimpleQueue()
        self._thread = threading.Thread(target=self._drain, name="HookPipeWriter", daemon=True)
        self._thread.start()

    def emit(self, payload: dict[str, object]) -> None:
        self._q.put(json.dumps(payload) + "\n")

    def close(self) -> None:
        self._q.put(None)
        self._thread.join(timeout=1.0)

    def _drain(self) -> None:
        while True:
            line = self._q.get()
            if line is None:
                return
            try:
                sys.stdout.write(line)
                sys.stdout.flush()
            except OSError:
                return


class _PipeCallbacks:
    def __init__(self, emitter: _PipeEmitter, modes: dict[int, str], get_vk) -> None:
        self._emitter = emitter
        self._modes = modes
        self._get_vk = get_vk

    def on_start(self, hands_free: bool) -> None:
        vk = self._get_vk()
        mode = self._modes.get(vk, "dictate") if vk is not None else "dictate"
        self._emitter.emit({"event": "start", "hands_free": hands_free, "mode": mode})

    def on_stop(self) -> None:
        self._emitter.emit({"event": "stop"})

    def on_cancel(self) -> None:
        self._emitter.emit({"event": "cancel"})


def run_worker(config_path: str | Path | None = None) -> None:
    """Run the keyboard hook worker communicating over stdin/stdout JSON lines."""
    cfg = load_config(config_path)
    emitter = _PipeEmitter()
    sm_ref: list[DictationStateMachine] = []
    sm = DictationStateMachine(
        triggers=cfg.triggers,
        callbacks=_PipeCallbacks(emitter, cfg.trigger_modes, lambda: sm_ref[0].active_trigger if sm_ref else None),
        hands_free_limit=cfg.hands_free_limit,
    )
    sm_ref.append(sm)
    triggers = set(cfg.triggers)
    trigger_down: set[int] = set()

    def _on_key(vk: int, down: bool) -> bool:
        if vk in triggers:
            if down and vk not in trigger_down:
                trigger_down.add(vk)
                emitter.emit({"event": "trigger", "vk": vk, "name": VK_NAMES.get(vk, hex(vk))})
            elif not down:
                trigger_down.discard(vk)
        return sm.handle_key(vk, down)

    hook = KeyboardHook(_on_key)
    hook.start()
    emitter.emit({"event": "ready", "triggers": [VK_NAMES.get(vk, hex(vk)) for vk in cfg.triggers]})

    try:
        for raw_line in sys.stdin:
            line = raw_line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            cmd = msg.get("cmd")
            if cmd == "enable":
                sm.set_enabled(bool(msg.get("value", True)))
            elif cmd == "reset":
                trigger_down.clear()
                sm.reset()
            elif cmd == "quit":
                break
    finally:
        hook.stop()
        emitter.close()


def run_key_test() -> None:
    """Print every key transition detected by WH_KEYBOARD_LL until Ctrl+C."""
    print("Presiona teclas para ver su vkCode (Ctrl+C para salir)...", flush=True)

    def _on_key(vk: int, down: bool) -> bool:
        state = "DOWN" if down else "UP"
        name = VK_NAMES.get(vk, f"vk={hex(vk)}")
        print(f"{state:4s} {name} (0x{vk:02X} / {vk})", flush=True)
        return False

    hook = KeyboardHook(_on_key)
    hook.start()
    try:
        while True:
            time.sleep(0.5)
    except KeyboardInterrupt:
        pass
    finally:
        hook.stop()


def main(argv: list[str] | None = None) -> None:
    args = sys.argv[1:] if argv is None else argv
    if "--test-keys" in args:
        run_key_test()
        return
    cfg_path = args[0] if args else None
    run_worker(cfg_path)


if __name__ == "__main__":
    main()
