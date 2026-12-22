//! Core shared logic for `quick-write-windows` and `qw-bridge`.

pub mod state;
pub mod text;

pub use state::{
    DictationConfig, DictationStateMachine, StateEvent, DOUBLE_TAP_WINDOW, STRAY_WINDOW,
    TAP_THRESHOLD,
};
pub use text::clean_transcript;
