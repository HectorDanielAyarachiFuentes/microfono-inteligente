#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod config;
mod gemini;
mod pill;
mod transcriber;
mod tray;
mod win_input;

use std::path::PathBuf;
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--test-keys") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        if let Err(err) = win_input::run_key_test() {
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let explicit_cfg = args.first().map(PathBuf::from);
    if let Err(err) = app::run(explicit_cfg.as_deref()) {
        app::log_line("ERROR", &format!("Fatal error: {err}"));
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
