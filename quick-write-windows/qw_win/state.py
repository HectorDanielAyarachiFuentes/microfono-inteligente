"""Trigger state machine reproducing quick-write hold, double-tap, and cancel UX."""

from __future__ import annotations

import threading
import time
from typing import Callable, Protocol

VK_ESCAPE = 0x1B
TAP_THRESHOLD = 0.25
DOUBLE_TAP_WINDOW = 0.40
STRAY_WINDOW = 0.80


class TimerHandle(Protocol):
    """Handle for cancelling a scheduled callback."""

    def cancel(self) -> None: ...


class StateCallbacks(Protocol):
    """Callbacks invoked by DictationStateMachine on state transitions."""

    def on_start(self, hands_free: bool) -> None: ...
    def on_stop(self) -> None: ...
    def on_cancel(self) -> None: ...


def _default_timer(delay: float, fn: Callable[[], None]) -> TimerHandle:
    t = threading.Timer(delay, fn)
    t.daemon = True
    t.start()
    return t


class DictationStateMachine:
    """Tracks trigger hold, double-tap hands-free mode, stray keys, and Escape cancel."""

    def __init__(
        self,
        triggers: dict[int, float],
        callbacks: StateCallbacks,
        hands_free_limit: float = 115.0,
        time_fn: Callable[[], float] = time.monotonic,
        timer_fn: Callable[[float, Callable[[], None]], TimerHandle] = _default_timer,
    ) -> None:
        self.triggers = dict(triggers)
        self.callbacks = callbacks
        self.hands_free_limit = hands_free_limit
        self._time = time_fn
        self._timer = timer_fn

        self._lock = threading.RLock()
        self._physically_down: set[int] = set()
        self._consumed_escape = False
        self._enabled = True

        self._pending: int | None = None
        self._held_trigger: int | None = None
        self._latched: int | None = None
        self._seq = 0
        self._tap_at = 0.0
        self._tap_vk: int | None = None
        self._press_at = 0.0
        self._armed_at = 0.0
        self._pending_timer: TimerHandle | None = None
        self._limit_timer: TimerHandle | None = None

    @property
    def is_recording(self) -> bool:
        """Return True while dictation is actively recording."""
        with self._lock:
            return self._held_trigger is not None or self._latched is not None

    @property
    def is_hands_free(self) -> bool:
        """Return True while latched in hands-free mode."""
        with self._lock:
            return self._latched is not None

    @property
    def active_trigger(self) -> int | None:
        """Return the virtual-key code currently driving active recording, if any."""
        with self._lock:
            return self._held_trigger

    def set_enabled(self, enabled: bool) -> None:
        """Enable or pause trigger detection; cancels active recording if disabled."""
        with self._lock:
            self._enabled = enabled
            if not enabled:
                self._cancel_timers()
                self._pending = None
                if self._held_trigger is not None or self._latched is not None:
                    self._held_trigger = None
                    self._latched = None
                    self.callbacks.on_cancel()

    def reset(self) -> None:
        """Clear physical key tracking and cancel any pending or active state."""
        with self._lock:
            self._cancel_timers()
            self._physically_down.clear()
            self._consumed_escape = False
            self._pending = None
            was_active = self._held_trigger is not None or self._latched is not None
            self._held_trigger = None
            self._latched = None
            if was_active:
                self.callbacks.on_cancel()

    def handle_key(self, vk: int, down: bool) -> bool:
        """Process a key transition and return True if the OS event should be swallowed."""
        with self._lock:
            if down:
                if vk in self._physically_down:
                    # Ignore OS key auto-repeat while held down
                    return vk == VK_ESCAPE and self._consumed_escape
                self._physically_down.add(vk)
            else:
                self._physically_down.discard(vk)

            if not self._enabled:
                return False

            if vk in self.triggers:
                self._handle_trigger(vk, down)
                return False

            if vk == VK_ESCAPE:
                if not down:
                    was_consumed = self._consumed_escape
                    self._consumed_escape = False
                    return was_consumed
                if self._held_trigger is not None or self._latched is not None:
                    self._consumed_escape = True
                    self._cancel_active()
                    return True

            if not down:
                return False

            # Any non-trigger key pressed resets pending tap/double-tap so Shift+key works normally
            self._pending = None
            self._cancel_pending_timer()
            self._tap_at = 0.0
            self._tap_vk = None

            # In hold mode, if another key is pressed right after arming (late shortcut), cancel cleanly
            if self._held_trigger is not None and self._latched is None:
                if self._time() - self._armed_at <= STRAY_WINDOW:
                    self._cancel_active()

            return False

    def _cancel_pending_timer(self) -> None:
        if self._pending_timer is not None:
            self._pending_timer.cancel()
            self._pending_timer = None

    def _cancel_limit_timer(self) -> None:
        if self._limit_timer is not None:
            self._limit_timer.cancel()
            self._limit_timer = None

    def _cancel_timers(self) -> None:
        self._cancel_pending_timer()
        self._cancel_limit_timer()

    def _start_recording(self, vk: int, hands_free: bool) -> None:
        self._pending = None
        self._cancel_pending_timer()
        self._held_trigger = vk
        self._armed_at = self._time()
        self.callbacks.on_start(hands_free)

    def _stop_recording(self) -> None:
        self._cancel_timers()
        self._held_trigger = None
        self._latched = None
        self.callbacks.on_stop()

    def _cancel_active(self) -> None:
        self._cancel_timers()
        self._pending = None
        self._held_trigger = None
        self._latched = None
        self._tap_at = 0.0
        self._tap_vk = None
        self.callbacks.on_cancel()

    def _arm_if_current(self, vk: int, token: int) -> None:
        with self._lock:
            if self._pending == vk and self._seq == token and self._held_trigger is None:
                self._start_recording(vk, hands_free=False)

    def _unlatch_if_current(self, token: int) -> None:
        with self._lock:
            if self._latched is not None and self._seq == token:
                self._stop_recording()

    def _handle_trigger(self, vk: int, down: bool) -> None:
        now = self._time()
        if not down:
            if self._latched == vk:
                return
            tapped = self._pending == vk and (now - self._press_at) < TAP_THRESHOLD
            self._pending = None
            self._cancel_pending_timer()
            if self._held_trigger == vk:
                self._stop_recording()
            elif tapped:
                self._tap_at = now
                self._tap_vk = vk
            return

        # Trigger pressed while hands-free is active -> stop dictation
        if self._latched is not None:
            self._tap_at = 0.0
            self._tap_vk = None
            self._stop_recording()
            return

        if self._held_trigger is not None:
            return

        self._seq += 1
        token = self._seq
        delay = self.triggers[vk]

        # Double-tap enters hands-free mode when delay > 0
        if delay > 0 and self._tap_vk == vk and (now - self._tap_at) < DOUBLE_TAP_WINDOW:
            self._tap_at = 0.0
            self._tap_vk = None
            self._latched = vk
            self._start_recording(vk, hands_free=True)
            self._limit_timer = self._timer(
                self.hands_free_limit, lambda: self._unlatch_if_current(token)
            )
            return

        self._pending = vk
        self._press_at = now
        if delay > 0:
            self._cancel_pending_timer()
            self._pending_timer = self._timer(delay, lambda: self._arm_if_current(vk, token))
        else:
            self._start_recording(vk, hands_free=False)
