"""Deterministic tests for DictationStateMachine."""

from dataclasses import dataclass

from qw_win.state import DOUBLE_TAP_WINDOW, DictationStateMachine, VK_ESCAPE

RIGHT_SHIFT = 0xA1
KEY_A = 0x41


@dataclass
class FakeTimer:
    fire_at: float
    fn: object
    cancelled: bool = False

    def cancel(self) -> None:
        self.cancelled = True


class Clock:
    def __init__(self) -> None:
        self.now = 100.0
        self.timers: list[FakeTimer] = []

    def time(self) -> float:
        return self.now

    def schedule(self, delay: float, fn) -> FakeTimer:
        t = FakeTimer(self.now + delay, fn)
        self.timers.append(t)
        return t

    def advance(self, dt: float) -> None:
        target = self.now + dt
        while True:
            due = [t for t in self.timers if not t.cancelled and t.fire_at <= target]
            if not due:
                break
            due.sort(key=lambda t: t.fire_at)
            nxt = due[0]
            self.now = nxt.fire_at
            nxt.cancelled = True
            nxt.fn()
        self.now = target


class RecorderStub:
    def __init__(self) -> None:
        self.events: list[tuple[str, bool | None]] = []

    def on_start(self, hands_free: bool) -> None:
        self.events.append(("start", hands_free))

    def on_stop(self) -> None:
        self.events.append(("stop", None))

    def on_cancel(self) -> None:
        self.events.append(("cancel", None))


def make_sm(delay: float = 0.25, limit: float = 115.0):
    clock = Clock()
    cb = RecorderStub()
    sm = DictationStateMachine(
        triggers={RIGHT_SHIFT: delay},
        callbacks=cb,
        hands_free_limit=limit,
        time_fn=clock.time,
        timer_fn=clock.schedule,
    )
    return sm, clock, cb


def test_hold_and_release_starts_and_stops() -> None:
    sm, clock, cb = make_sm()
    assert sm.handle_key(RIGHT_SHIFT, True) is False
    assert cb.events == []

    clock.advance(0.24)
    assert cb.events == []
    clock.advance(0.02)
    assert cb.events == [("start", False)]
    assert sm.is_recording is True

    # OS key auto-repeat must be ignored
    assert sm.handle_key(RIGHT_SHIFT, True) is False
    assert cb.events == [("start", False)]

    assert sm.handle_key(RIGHT_SHIFT, False) is False
    assert cb.events == [("start", False), ("stop", None)]
    assert sm.is_recording is False


def test_short_tap_does_not_record() -> None:
    sm, clock, cb = make_sm()
    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.10)
    sm.handle_key(RIGHT_SHIFT, False)
    clock.advance(0.50)
    assert cb.events == []


def test_shift_plus_letter_does_not_trigger_dictation() -> None:
    sm, clock, cb = make_sm()
    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.05)
    assert sm.handle_key(KEY_A, True) is False
    sm.handle_key(KEY_A, False)
    clock.advance(0.40)
    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == []


def test_double_tap_hands_free_and_tap_to_stop() -> None:
    sm, clock, cb = make_sm()
    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.08)
    sm.handle_key(RIGHT_SHIFT, False)

    clock.advance(DOUBLE_TAP_WINDOW / 2)
    sm.handle_key(RIGHT_SHIFT, True)
    assert cb.events == [("start", True)]
    assert sm.is_hands_free is True

    # Releasing the second tap keeps recording active
    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == [("start", True)]
    assert sm.is_recording is True

    # Tapping again stops hands-free
    clock.advance(2.0)
    sm.handle_key(RIGHT_SHIFT, True)
    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == [("start", True), ("stop", None)]
    assert sm.is_recording is False


def test_hands_free_hits_time_limit() -> None:
    sm, clock, cb = make_sm(limit=10.0)
    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.05)
    sm.handle_key(RIGHT_SHIFT, False)
    clock.advance(0.10)
    sm.handle_key(RIGHT_SHIFT, True)
    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == [("start", True)]

    clock.advance(10.1)
    assert cb.events == [("start", True), ("stop", None)]
    assert sm.is_recording is False


def test_escape_cancels_recording_and_is_swallowed() -> None:
    sm, clock, cb = make_sm()
    assert sm.handle_key(VK_ESCAPE, True) is False
    sm.handle_key(VK_ESCAPE, False)

    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.30)
    assert sm.is_recording is True

    assert sm.handle_key(VK_ESCAPE, True) is True
    assert sm.handle_key(VK_ESCAPE, False) is True
    assert cb.events == [("start", False), ("cancel", None)]
    assert sm.is_recording is False

    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == [("start", False), ("cancel", None)]


def test_zero_delay_starts_immediately_without_double_tap() -> None:
    sm, clock, cb = make_sm(delay=0.0)
    sm.handle_key(RIGHT_SHIFT, True)
    assert cb.events == [("start", False)]
    sm.handle_key(RIGHT_SHIFT, False)
    assert cb.events == [("start", False), ("stop", None)]


def test_disable_cancels_active_recording() -> None:
    sm, clock, cb = make_sm()
    sm.handle_key(RIGHT_SHIFT, True)
    clock.advance(0.30)
    sm.set_enabled(False)
    assert cb.events == [("start", False), ("cancel", None)]
    assert sm.is_recording is False
