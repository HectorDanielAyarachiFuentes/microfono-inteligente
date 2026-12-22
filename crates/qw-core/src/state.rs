//! Deterministic trigger state machine for hold-to-dictate, double-tap hands-free, and cancel UX.

use std::collections::{HashMap, HashSet};

pub const TAP_THRESHOLD: f64 = 0.25;
pub const DOUBLE_TAP_WINDOW: f64 = 0.40;
pub const STRAY_WINDOW: f64 = 0.80;

/// Events emitted by [`DictationStateMachine`] on state transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateEvent {
    Start { trigger: u32, hands_free: bool },
    Stop { trigger: u32 },
    Cancel { trigger: u32 },
}

/// Outcome of processing a single key transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyOutcome {
    /// True if the OS keyboard hook should swallow this key event.
    pub swallow: bool,
    /// State transitions triggered immediately by this key event.
    pub events: Vec<StateEvent>,
}

/// Configuration parameters for [`DictationStateMachine`].
#[derive(Debug, Clone)]
pub struct DictationConfig {
    /// Map from key code to hold delay in seconds (`0.0` disables double-tap).
    pub triggers: HashMap<u32, f64>,
    /// Key code used to cancel recording (e.g., `0x1B` on Windows, `1` on Linux evdev).
    pub escape_key: u32,
    /// Maximum duration in seconds for hands-free mode before auto-stopping.
    pub hands_free_limit: f64,
    /// Window in seconds after arming where another key cancels hold mode.
    pub stray_window: f64,
    /// Whether non-trigger keys during [`Self::stray_window`] cancel hold mode directly.
    pub cancel_on_stray_key: bool,
}

impl DictationConfig {
    pub fn new(triggers: HashMap<u32, f64>, escape_key: u32) -> Self {
        Self {
            triggers,
            escape_key,
            hands_free_limit: 115.0,
            stray_window: STRAY_WINDOW,
            cancel_on_stray_key: true,
        }
    }
}

/// Pure, clock-injected trigger state machine (thread-safe when wrapped in a Mutex).
#[derive(Debug)]
pub struct DictationStateMachine {
    cfg: DictationConfig,
    physically_down: HashSet<u32>,
    consumed_escape: bool,
    enabled: bool,

    pending: Option<u32>,
    held_trigger: Option<u32>,
    latched: Option<u32>,
    seq: u64,
    tap_at: f64,
    tap_vk: Option<u32>,
    press_at: f64,
    armed_at: f64,

    pending_deadline: Option<(u32, u64, f64)>,
    limit_deadline: Option<(u64, f64)>,
}

impl DictationStateMachine {
    pub fn new(cfg: DictationConfig) -> Self {
        Self {
            cfg,
            physically_down: HashSet::new(),
            consumed_escape: false,
            enabled: true,
            pending: None,
            held_trigger: None,
            latched: None,
            seq: 0,
            tap_at: 0.0,
            tap_vk: None,
            press_at: 0.0,
            armed_at: 0.0,
            pending_deadline: None,
            limit_deadline: None,
        }
    }

    pub fn is_recording(&self) -> bool {
        self.held_trigger.is_some() || self.latched.is_some()
    }

    pub fn is_hands_free(&self) -> bool {
        self.latched.is_some()
    }

    pub fn active_trigger(&self) -> Option<u32> {
        self.held_trigger.or(self.latched)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn armed_at(&self) -> f64 {
        self.armed_at
    }

    /// Return the next monotonic timestamp (seconds) when [`Self::tick`] should be called.
    pub fn next_deadline(&self) -> Option<f64> {
        match (self.pending_deadline, self.limit_deadline) {
            (Some((_, _, a)), Some((_, b))) => Some(a.min(b)),
            (Some((_, _, a)), None) => Some(a),
            (None, Some((_, b))) => Some(b),
            (None, None) => None,
        }
    }

    /// Enable or pause trigger detection; cancels active recording if disabled.
    pub fn set_enabled(&mut self, enabled: bool) -> Vec<StateEvent> {
        self.enabled = enabled;
        if !enabled {
            self.pending_deadline = None;
            self.limit_deadline = None;
            self.pending = None;
            if let Some(trig) = self.held_trigger.take().or_else(|| self.latched.take()) {
                self.latched = None;
                return vec![StateEvent::Cancel { trigger: trig }];
            }
        }
        Vec::new()
    }

    /// Clear physical key tracking and cancel any pending or active state.
    pub fn reset(&mut self) -> Vec<StateEvent> {
        self.pending_deadline = None;
        self.limit_deadline = None;
        self.physically_down.clear();
        self.consumed_escape = false;
        self.pending = None;
        let active = self.held_trigger.take().or_else(|| self.latched.take());
        self.latched = None;
        match active {
            Some(trig) => vec![StateEvent::Cancel { trigger: trig }],
            None => Vec::new(),
        }
    }

    /// Replace configured triggers (cancels any active state first).
    pub fn update_triggers(
        &mut self,
        triggers: HashMap<u32, f64>,
        hands_free_limit: f64,
    ) -> Vec<StateEvent> {
        let evs = self.reset();
        self.cfg.triggers = triggers;
        self.cfg.hands_free_limit = hands_free_limit;
        evs
    }

    /// Advance timers up to `now` (monotonic seconds) and emit due events.
    pub fn tick(&mut self, now: f64) -> Vec<StateEvent> {
        let mut out = Vec::new();
        if let Some((vk, token, deadline)) = self.pending_deadline {
            if now >= deadline {
                self.pending_deadline = None;
                if self.pending == Some(vk) && self.seq == token && self.held_trigger.is_none() {
                    self.start_recording(deadline, vk, false, &mut out);
                }
            }
        }
        if let Some((token, deadline)) = self.limit_deadline {
            if now >= deadline {
                self.limit_deadline = None;
                if self.latched.is_some() && self.seq == token {
                    self.stop_recording(&mut out);
                }
            }
        }
        out
    }

    /// Process a key transition at monotonic timestamp `now` (seconds).
    pub fn handle_key(&mut self, now: f64, vk: u32, down: bool) -> KeyOutcome {
        let mut events = self.tick(now);

        if down {
            if self.physically_down.contains(&vk) {
                return KeyOutcome {
                    swallow: vk == self.cfg.escape_key && self.consumed_escape,
                    events,
                };
            }
            self.physically_down.insert(vk);
        } else {
            self.physically_down.remove(&vk);
        }

        if !self.enabled {
            return KeyOutcome {
                swallow: false,
                events,
            };
        }

        if self.cfg.triggers.contains_key(&vk) {
            self.handle_trigger(now, vk, down, &mut events);
            return KeyOutcome {
                swallow: false,
                events,
            };
        }

        if vk == self.cfg.escape_key {
            if !down {
                let was_consumed = self.consumed_escape;
                self.consumed_escape = false;
                return KeyOutcome {
                    swallow: was_consumed,
                    events,
                };
            }
            if self.held_trigger.is_some() || self.latched.is_some() {
                self.consumed_escape = true;
                self.cancel_active(&mut events);
                return KeyOutcome {
                    swallow: true,
                    events,
                };
            }
        }

        if !down {
            return KeyOutcome {
                swallow: false,
                events,
            };
        }

        // Any non-trigger key pressed resets pending tap/double-tap so Shift+key works normally.
        self.pending = None;
        self.pending_deadline = None;
        self.tap_at = 0.0;
        self.tap_vk = None;

        // In hold mode, if another key is pressed right after arming (late shortcut), cancel cleanly.
        if self.cfg.cancel_on_stray_key
            && self.held_trigger.is_some()
            && self.latched.is_none()
            && (now - self.armed_at) <= self.cfg.stray_window
        {
            self.cancel_active(&mut events);
        }

        KeyOutcome {
            swallow: false,
            events,
        }
    }

    fn start_recording(&mut self, now: f64, vk: u32, hands_free: bool, out: &mut Vec<StateEvent>) {
        self.pending = None;
        self.pending_deadline = None;
        self.held_trigger = Some(vk);
        self.armed_at = now;
        out.push(StateEvent::Start {
            trigger: vk,
            hands_free,
        });
    }

    fn stop_recording(&mut self, out: &mut Vec<StateEvent>) {
        self.pending_deadline = None;
        self.limit_deadline = None;
        let trig = self.held_trigger.take().or_else(|| self.latched.take());
        self.latched = None;
        if let Some(trigger) = trig {
            out.push(StateEvent::Stop { trigger });
        }
    }

    fn cancel_active(&mut self, out: &mut Vec<StateEvent>) {
        self.pending_deadline = None;
        self.limit_deadline = None;
        self.pending = None;
        let trig = self.held_trigger.take().or_else(|| self.latched.take());
        self.latched = None;
        self.tap_at = 0.0;
        self.tap_vk = None;
        if let Some(trigger) = trig {
            out.push(StateEvent::Cancel { trigger });
        }
    }

    fn handle_trigger(&mut self, now: f64, vk: u32, down: bool, out: &mut Vec<StateEvent>) {
        if !down {
            if self.latched == Some(vk) {
                return;
            }
            let tapped = self.pending == Some(vk) && (now - self.press_at) < TAP_THRESHOLD;
            self.pending = None;
            self.pending_deadline = None;
            if self.held_trigger == Some(vk) {
                self.stop_recording(out);
            } else if tapped {
                self.tap_at = now;
                self.tap_vk = Some(vk);
            }
            return;
        }

        // Trigger pressed while hands-free is active -> stop dictation.
        if self.latched.is_some() {
            self.tap_at = 0.0;
            self.tap_vk = None;
            self.stop_recording(out);
            return;
        }

        if self.held_trigger.is_some() {
            return;
        }

        self.seq += 1;
        let token = self.seq;
        let delay = self.cfg.triggers[&vk];

        // Double-tap enters hands-free mode when delay > 0.
        if delay > 0.0
            && self.tap_vk == Some(vk)
            && self.tap_at > 0.0
            && (now - self.tap_at) < DOUBLE_TAP_WINDOW
        {
            self.tap_at = 0.0;
            self.tap_vk = None;
            self.latched = Some(vk);
            self.start_recording(now, vk, true, out);
            self.limit_deadline = Some((token, now + self.cfg.hands_free_limit));
            return;
        }

        self.pending = Some(vk);
        self.press_at = now;
        if delay > 0.0 {
            self.pending_deadline = Some((vk, token, now + delay));
        } else {
            self.start_recording(now, vk, false, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHT_SHIFT: u32 = 0xA1;
    const KEY_A: u32 = 0x41;
    const VK_ESCAPE: u32 = 0x1B;

    struct Harness {
        now: f64,
        sm: DictationStateMachine,
        events: Vec<StateEvent>,
    }

    impl Harness {
        fn new(delay: f64, limit: f64) -> Self {
            let mut triggers = HashMap::new();
            triggers.insert(RIGHT_SHIFT, delay);
            let mut cfg = DictationConfig::new(triggers, VK_ESCAPE);
            cfg.hands_free_limit = limit;
            Self {
                now: 100.0,
                sm: DictationStateMachine::new(cfg),
                events: Vec::new(),
            }
        }

        fn key(&mut self, vk: u32, down: bool) -> bool {
            let out = self.sm.handle_key(self.now, vk, down);
            self.events.extend(out.events);
            out.swallow
        }

        fn advance(&mut self, dt: f64) {
            let target = self.now + dt;
            while let Some(d) = self.sm.next_deadline() {
                if d > target {
                    break;
                }
                self.now = d;
                let evs = self.sm.tick(self.now);
                self.events.extend(evs);
            }
            self.now = target;
            let evs = self.sm.tick(self.now);
            self.events.extend(evs);
        }
    }

    #[test]
    fn hold_and_release_starts_and_stops() {
        let mut h = Harness::new(0.25, 115.0);
        assert!(!h.key(RIGHT_SHIFT, true));
        assert!(h.events.is_empty());

        h.advance(0.24);
        assert!(h.events.is_empty());
        h.advance(0.02);
        assert_eq!(
            h.events,
            vec![StateEvent::Start {
                trigger: RIGHT_SHIFT,
                hands_free: false
            }]
        );
        assert!(h.sm.is_recording());

        // Auto-repeat must be ignored.
        assert!(!h.key(RIGHT_SHIFT, true));
        assert_eq!(h.events.len(), 1);

        assert!(!h.key(RIGHT_SHIFT, false));
        assert_eq!(
            h.events,
            vec![
                StateEvent::Start {
                    trigger: RIGHT_SHIFT,
                    hands_free: false
                },
                StateEvent::Stop {
                    trigger: RIGHT_SHIFT
                }
            ]
        );
        assert!(!h.sm.is_recording());
    }

    #[test]
    fn short_tap_does_not_record() {
        let mut h = Harness::new(0.25, 115.0);
        h.key(RIGHT_SHIFT, true);
        h.advance(0.10);
        h.key(RIGHT_SHIFT, false);
        h.advance(0.50);
        assert!(h.events.is_empty());
    }

    #[test]
    fn shift_plus_letter_does_not_trigger_dictation() {
        let mut h = Harness::new(0.25, 115.0);
        h.key(RIGHT_SHIFT, true);
        h.advance(0.05);
        assert!(!h.key(KEY_A, true));
        h.key(KEY_A, false);
        h.advance(0.40);
        h.key(RIGHT_SHIFT, false);
        assert!(h.events.is_empty());
    }

    #[test]
    fn double_tap_hands_free_and_tap_to_stop() {
        let mut h = Harness::new(0.25, 115.0);
        h.key(RIGHT_SHIFT, true);
        h.advance(0.08);
        h.key(RIGHT_SHIFT, false);

        h.advance(DOUBLE_TAP_WINDOW / 2.0);
        h.key(RIGHT_SHIFT, true);
        assert_eq!(
            h.events,
            vec![StateEvent::Start {
                trigger: RIGHT_SHIFT,
                hands_free: true
            }]
        );
        assert!(h.sm.is_hands_free());

        h.key(RIGHT_SHIFT, false);
        assert!(h.sm.is_recording());

        h.advance(2.0);
        h.key(RIGHT_SHIFT, true);
        h.key(RIGHT_SHIFT, false);
        assert_eq!(
            h.events,
            vec![
                StateEvent::Start {
                    trigger: RIGHT_SHIFT,
                    hands_free: true
                },
                StateEvent::Stop {
                    trigger: RIGHT_SHIFT
                }
            ]
        );
        assert!(!h.sm.is_recording());
    }

    #[test]
    fn hands_free_hits_time_limit() {
        let mut h = Harness::new(0.25, 10.0);
        h.key(RIGHT_SHIFT, true);
        h.advance(0.05);
        h.key(RIGHT_SHIFT, false);
        h.advance(0.10);
        h.key(RIGHT_SHIFT, true);
        h.key(RIGHT_SHIFT, false);
        assert_eq!(
            h.events,
            vec![StateEvent::Start {
                trigger: RIGHT_SHIFT,
                hands_free: true
            }]
        );

        h.advance(10.1);
        assert_eq!(
            h.events,
            vec![
                StateEvent::Start {
                    trigger: RIGHT_SHIFT,
                    hands_free: true
                },
                StateEvent::Stop {
                    trigger: RIGHT_SHIFT
                }
            ]
        );
        assert!(!h.sm.is_recording());
    }

    #[test]
    fn escape_cancels_recording_and_is_swallowed() {
        let mut h = Harness::new(0.25, 115.0);
        assert!(!h.key(VK_ESCAPE, true));
        h.key(VK_ESCAPE, false);

        h.key(RIGHT_SHIFT, true);
        h.advance(0.30);
        assert!(h.sm.is_recording());

        assert!(h.key(VK_ESCAPE, true));
        assert!(h.key(VK_ESCAPE, false));
        assert_eq!(
            h.events,
            vec![
                StateEvent::Start {
                    trigger: RIGHT_SHIFT,
                    hands_free: false
                },
                StateEvent::Cancel {
                    trigger: RIGHT_SHIFT
                }
            ]
        );
        assert!(!h.sm.is_recording());

        h.key(RIGHT_SHIFT, false);
        assert_eq!(h.events.len(), 2);
    }

    #[test]
    fn zero_delay_starts_immediately_without_double_tap() {
        let mut h = Harness::new(0.0, 115.0);
        h.key(RIGHT_SHIFT, true);
        assert_eq!(
            h.events,
            vec![StateEvent::Start {
                trigger: RIGHT_SHIFT,
                hands_free: false
            }]
        );
        h.key(RIGHT_SHIFT, false);
        assert_eq!(h.events.len(), 2);
    }

    #[test]
    fn disable_cancels_active_recording() {
        let mut h = Harness::new(0.25, 115.0);
        h.key(RIGHT_SHIFT, true);
        h.advance(0.30);
        let evs = h.sm.set_enabled(false);
        h.events.extend(evs);
        assert_eq!(
            h.events,
            vec![
                StateEvent::Start {
                    trigger: RIGHT_SHIFT,
                    hands_free: false
                },
                StateEvent::Cancel {
                    trigger: RIGHT_SHIFT
                }
            ]
        );
        assert!(!h.sm.is_recording());
    }
}
