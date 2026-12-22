//! Win32 low-level keyboard hook, foreground window inspection, clipboard, and paste input.

use crate::config::vk_name;
use qw_core::{DictationConfig, DictationStateMachine, StateEvent};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, VK_CONTROL, VK_INSERT, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowTextW, GetWindowThreadProcessId, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const CF_UNICODETEXT_FMT: u32 = 13;
const VK_V_KEY: u16 = 0x56;
pub const VK_ESCAPE: u32 = 0x1B;
pub const QW_EXTRA_INFO: usize = 0x5157_494E; // "QWIN"

const TERMINAL_EXES: &[&str] = &[
    "windowsterminal.exe",
    "wt.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "conhost.exe",
    "mintty.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "kitty.exe",
    "hyper.exe",
    "tabby.exe",
    "rio.exe",
    "ghostty.exe",
];

const TERMINAL_CLASSES: &[&str] = &[
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "ConsoleWindowClass",
    "mintty",
];

#[derive(Debug, Clone)]
pub struct WindowInfo {
    #[allow(dead_code)]
    pub hwnd: isize,
    #[allow(dead_code)]
    pub pid: u32,
    pub exe_name: String,
    #[allow(dead_code)]
    pub class_name: String,
    #[allow(dead_code)]
    pub title: String,
    pub is_terminal: bool,
}

pub fn is_terminal_window(exe_name: &str, class_name: &str) -> bool {
    let exe_lower = exe_name.to_lowercase();
    TERMINAL_EXES.contains(&exe_lower.as_str()) || TERMINAL_CLASSES.contains(&class_name)
}

pub fn get_foreground_window_info() -> Option<WindowInfo> {
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);

        let mut class_buf = [0u16; 256];
        let clen = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
        let class_name = if clen > 0 {
            String::from_utf16_lossy(&class_buf[..clen as usize])
        } else {
            String::new()
        };

        let mut title_buf = [0u16; 512];
        let tlen = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if tlen > 0 {
            String::from_utf16_lossy(&title_buf[..tlen as usize])
        } else {
            String::new()
        };

        let mut exe_name = String::new();
        if pid != 0 {
            let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !proc.is_null() {
                let mut path_buf = [0u16; 1024];
                let mut size = path_buf.len() as u32;
                if QueryFullProcessImageNameW(proc, 0, path_buf.as_mut_ptr(), &mut size) != 0 {
                    let full = OsString::from_wide(&path_buf[..size as usize]);
                    if let Some(name) = Path::new(&full).file_name() {
                        exe_name = name.to_string_lossy().to_lowercase();
                    }
                }
                CloseHandle(proc);
            }
        }

        let is_terminal = is_terminal_window(&exe_name, &class_name);
        Some(WindowInfo {
            hwnd: hwnd as isize,
            pid,
            exe_name,
            class_name,
            title,
            is_terminal,
        })
    }
}

fn open_clipboard_with_retry() -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    false
}

pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT_FMT) == 0 {
            return None;
        }
        if !open_clipboard_with_retry() {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT_FMT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle as HGLOBAL) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            GlobalUnlock(handle as HGLOBAL);
            Some(s)
        })();
        CloseClipboard();
        result
    }
}

pub fn set_clipboard_text(text: &str) -> bool {
    unsafe {
        if !open_clipboard_with_retry() {
            return false;
        }
        let utf16: Vec<u16> = std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let byte_len = utf16.len() * std::mem::size_of::<u16>();

        let mut ok = false;
        if EmptyClipboard() != 0 {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if !hmem.is_null() {
                let dst = GlobalLock(hmem) as *mut u16;
                if !dst.is_null() {
                    copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
                    GlobalUnlock(hmem);
                    if !SetClipboardData(CF_UNICODETEXT_FMT, hmem as _).is_null() {
                        ok = true; // Ownership transferred to clipboard.
                    } else {
                        GlobalFree(hmem);
                    }
                } else {
                    GlobalFree(hmem);
                }
            }
        }
        CloseClipboard();
        ok
    }
}

pub fn paste_chord_vks(shortcut: &str) -> &'static [u16] {
    match shortcut {
        "ctrl+shift+v" => &[VK_CONTROL, VK_SHIFT, VK_V_KEY],
        "shift+insert" => &[VK_SHIFT, VK_INSERT],
        _ => &[VK_CONTROL, VK_V_KEY],
    }
}

pub fn send_paste_chord(shortcut: &str) -> Result<(), String> {
    let vks = paste_chord_vks(shortcut);
    let mut events = Vec::with_capacity(vks.len() * 2);

    for &vk in vks {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        events.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: QW_EXTRA_INFO,
                },
            },
        });
    }
    for &vk in vks.iter().rev() {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        events.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: QW_EXTRA_INFO,
                },
            },
        });
    }

    let sent = unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != events.len() {
        let err = unsafe { GetLastError() };
        return Err(format!(
            "SendInput only sent {sent}/{} events (err={err})",
            events.len()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub enum HookEvent {
    TriggerPressed {
        #[allow(dead_code)]
        vk: u32,
        name: String,
    },
    Start { hands_free: bool, mode: String },
    Stop,
    Cancel,
}

struct SharedHookInner {
    sm: DictationStateMachine,
    modes: HashMap<u32, String>,
    trigger_down: HashSet<u32>,
    stopping: bool,
}

struct SharedHookState {
    epoch: Instant,
    inner: Mutex<SharedHookInner>,
    cv: Condvar,
    event_cb: Box<dyn Fn(HookEvent) + Send + Sync>,
}

impl SharedHookState {
    fn now_secs(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    fn emit_state_events(&self, events: Vec<StateEvent>, modes: &HashMap<u32, String>) {
        for ev in events {
            match ev {
                StateEvent::Start {
                    trigger,
                    hands_free,
                } => {
                    let mode = modes
                        .get(&trigger)
                        .cloned()
                        .unwrap_or_else(|| "dictate".to_string());
                    (self.event_cb)(HookEvent::Start { hands_free, mode });
                }
                StateEvent::Stop { .. } => (self.event_cb)(HookEvent::Stop),
                StateEvent::Cancel { .. } => (self.event_cb)(HookEvent::Cancel),
            }
        }
    }
}

static ACTIVE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_HOOK_CB: OnceLock<Mutex<Option<Arc<dyn Fn(u32, bool) -> bool + Send + Sync>>>> =
    OnceLock::new();

fn hook_cb_slot() -> &'static Mutex<Option<Arc<dyn Fn(u32, bool) -> bool + Send + Sync>>> {
    ACTIVE_HOOK_CB.get_or_init(|| Mutex::new(None))
}

unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 && !l_param_is_null(l_param) {
        let info = &*(l_param as *const KBDLLHOOKSTRUCT);
        if info.dwExtraInfo != QW_EXTRA_INFO {
            let wp = w_param as u32;
            let transition = match wp {
                WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
                WM_KEYUP | WM_SYSKEYUP => Some(false),
                _ => None,
            };
            if let Some(down) = transition {
                if let Ok(guard) = hook_cb_slot().lock() {
                    if let Some(cb) = guard.as_ref() {
                        if cb(info.vkCode, down) {
                            return 1;
                        }
                    }
                }
            }
        }
    }
    let hhook = ACTIVE_HOOK_HANDLE.load(Ordering::Relaxed) as HHOOK;
    CallNextHookEx(hhook, n_code, w_param, l_param)
}

#[inline]
fn l_param_is_null(l_param: LPARAM) -> bool {
    l_param == 0
}

/// Runs a native Win32 `WH_KEYBOARD_LL` hook plus a Condvar timer thread for hold/double-tap.
pub struct KeyboardHookController {
    shared: Arc<SharedHookState>,
    hook_tid: Arc<AtomicU32>,
    hook_thread: Option<JoinHandle<()>>,
    timer_thread: Option<JoinHandle<()>>,
}

impl KeyboardHookController {
    pub fn start(
        triggers: HashMap<u32, f64>,
        modes: HashMap<u32, String>,
        hands_free_limit: f64,
        on_event: impl Fn(HookEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let mut dcfg = DictationConfig::new(triggers.clone(), VK_ESCAPE);
        dcfg.hands_free_limit = hands_free_limit;

        let shared = Arc::new(SharedHookState {
            epoch: Instant::now(),
            inner: Mutex::new(SharedHookInner {
                sm: DictationStateMachine::new(dcfg),
                modes,
                trigger_down: HashSet::new(),
                stopping: false,
            }),
            cv: Condvar::new(),
            event_cb: Box::new(on_event),
        });

        // Install callback used by Win32 hook proc.
        let shared_for_key = Arc::clone(&shared);
        let key_cb: Arc<dyn Fn(u32, bool) -> bool + Send + Sync> =
            Arc::new(move |vk: u32, down: bool| {
                let now = shared_for_key.now_secs();
                let (swallow, events, modes_copy, trigger_pressed) = {
                    let mut guard = match shared_for_key.inner.lock() {
                        Ok(g) => g,
                        Err(_) => return false,
                    };
                    let mut trig_ev = None;
                    if guard.modes.contains_key(&vk) {
                        if down && !guard.trigger_down.contains(&vk) {
                            guard.trigger_down.insert(vk);
                            trig_ev = Some(HookEvent::TriggerPressed {
                                vk,
                                name: vk_name(vk),
                            });
                        } else if !down {
                            guard.trigger_down.remove(&vk);
                        }
                    }
                    let outcome = guard.sm.handle_key(now, vk, down);
                    let modes_copy = if outcome.events.is_empty() {
                        HashMap::new()
                    } else {
                        guard.modes.clone()
                    };
                    (outcome.swallow, outcome.events, modes_copy, trig_ev)
                };
                shared_for_key.cv.notify_one();
                if let Some(ev) = trigger_pressed {
                    (shared_for_key.event_cb)(ev);
                }
                if !events.is_empty() {
                    shared_for_key.emit_state_events(events, &modes_copy);
                }
                swallow
            });

        *hook_cb_slot().lock().unwrap() = Some(key_cb);

        // Timer thread for pending hold delays and hands-free timeouts.
        let shared_for_timer = Arc::clone(&shared);
        let timer_thread = thread::Builder::new()
            .name("HookTimers".to_string())
            .spawn(move || loop {
                let mut guard = shared_for_timer.inner.lock().unwrap();
                if guard.stopping {
                    break;
                }
                let now = shared_for_timer.now_secs();
                let events = guard.sm.tick(now);
                let modes_copy = if events.is_empty() {
                    HashMap::new()
                } else {
                    guard.modes.clone()
                };
                let next = guard.sm.next_deadline();
                if !events.is_empty() {
                    drop(guard);
                    shared_for_timer.emit_state_events(events, &modes_copy);
                    continue;
                }
                match next {
                    Some(deadline) => {
                        let wait_secs = (deadline - now).max(0.001);
                        let (new_guard, _) = shared_for_timer
                            .cv
                            .wait_timeout(guard, Duration::from_secs_f64(wait_secs))
                            .unwrap();
                        drop(new_guard);
                    }
                    None => {
                        let _g = shared_for_timer.cv.wait(guard).unwrap();
                    }
                }
            })
            .map_err(|e| format!("failed to spawn HookTimers thread: {e}"))?;

        let hook_tid = Arc::new(AtomicU32::new(0));
        let hook_tid_clone = Arc::clone(&hook_tid);
        let ready = Arc::new((Mutex::new(Option::<Result<(), String>>::None), Condvar::new()));
        let ready_clone = Arc::clone(&ready);

        let hook_thread = thread::Builder::new()
            .name("KeyboardHook".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                hook_tid_clone.store(tid, Ordering::SeqCst);

                let hmod = GetModuleHandleW(null_mut());
                let hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0);
                if hhook.is_null() {
                    let err = GetLastError();
                    let (lk, cv) = &*ready_clone;
                    *lk.lock().unwrap() = Some(Err(format!(
                        "SetWindowsHookExW failed with Win32 error {err}"
                    )));
                    cv.notify_all();
                    return;
                }
                ACTIVE_HOOK_HANDLE.store(hhook as isize, Ordering::SeqCst);

                {
                    let (lk, cv) = &*ready_clone;
                    *lk.lock().unwrap() = Some(Ok(()));
                    cv.notify_all();
                }

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                UnhookWindowsHookEx(hhook);
                ACTIVE_HOOK_HANDLE.store(0, Ordering::SeqCst);
            })
            .map_err(|e| format!("failed to spawn KeyboardHook thread: {e}"))?;

        // Wait for hook installation.
        let (lk, cv) = &*ready;
        let mut res_guard = lk.lock().unwrap();
        while res_guard.is_none() {
            let (g, timeout) = cv.wait_timeout(res_guard, Duration::from_secs(5)).unwrap();
            res_guard = g;
            if timeout.timed_out() && res_guard.is_none() {
                return Err("Timed out waiting for keyboard hook thread".to_string());
            }
        }
        if let Some(Err(err)) = res_guard.take() {
            return Err(err);
        }

        Ok(Self {
            shared,
            hook_tid,
            hook_thread: Some(hook_thread),
            timer_thread: Some(timer_thread),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        let (events, modes_copy) = {
            let mut guard = self.shared.inner.lock().unwrap();
            let evs = guard.sm.set_enabled(enabled);
            let modes = guard.modes.clone();
            (evs, modes)
        };
        self.shared.cv.notify_one();
        if !events.is_empty() {
            self.shared.emit_state_events(events, &modes_copy);
        }
    }

    pub fn reset(&self) {
        let (events, modes_copy) = {
            let mut guard = self.shared.inner.lock().unwrap();
            guard.trigger_down.clear();
            let evs = guard.sm.reset();
            let modes = guard.modes.clone();
            (evs, modes)
        };
        self.shared.cv.notify_one();
        if !events.is_empty() {
            self.shared.emit_state_events(events, &modes_copy);
        }
    }

    pub fn update_triggers(
        &self,
        triggers: HashMap<u32, f64>,
        modes: HashMap<u32, String>,
        hands_free_limit: f64,
    ) {
        let (events, modes_copy) = {
            let mut guard = self.shared.inner.lock().unwrap();
            guard.trigger_down.clear();
            let evs = guard.sm.update_triggers(triggers, hands_free_limit);
            let prev_modes = guard.modes.clone();
            guard.modes = modes;
            (evs, prev_modes)
        };
        self.shared.cv.notify_one();
        if !events.is_empty() {
            self.shared.emit_state_events(events, &modes_copy);
        }
    }

    pub fn stop(&mut self) {
        {
            let mut guard = self.shared.inner.lock().unwrap();
            guard.stopping = true;
            guard.sm.reset();
        }
        self.shared.cv.notify_all();
        *hook_cb_slot().lock().unwrap() = None;

        let tid = self.hook_tid.swap(0, Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
        if let Some(h) = self.hook_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.timer_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for KeyboardHookController {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Interactive CLI helper (`--test-keys`) printing key transitions until Ctrl+C.
pub fn run_key_test() -> Result<(), String> {
    println!("Presiona teclas para ver su vkCode (Ctrl+C para salir)...");
    let running = Arc::new(AtomicBool::new(true));
    let running_cb = Arc::clone(&running);

    *hook_cb_slot().lock().unwrap() = Some(Arc::new(move |vk, down| {
        let state = if down { "DOWN" } else { "UP" };
        println!("{state:4} {} (0x{vk:02X} / {vk})", vk_name(vk));
        let _ = running_cb.load(Ordering::Relaxed);
        false
    }));

    unsafe {
        let hmod = GetModuleHandleW(null_mut());
        let hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0);
        if hhook.is_null() {
            return Err(format!("SetWindowsHookExW failed: {}", GetLastError()));
        }
        ACTIVE_HOOK_HANDLE.store(hhook as isize, Ordering::SeqCst);

        let mut msg: MSG = std::mem::zeroed();
        while running.load(Ordering::Relaxed) && GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        UnhookWindowsHookEx(hhook);
        ACTIVE_HOOK_HANDLE.store(0, Ordering::SeqCst);
    }
    *hook_cb_slot().lock().unwrap() = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_detection_matches_known_exes_and_classes() {
        assert!(is_terminal_window(
            "WindowsTerminal.exe",
            "CASCADIA_HOSTING_WINDOW_CLASS"
        ));
        assert!(is_terminal_window("powershell.exe", "ConsoleWindowClass"));
        assert!(is_terminal_window("pwsh.exe", "ConsoleWindowClass"));
        assert!(is_terminal_window("alacritty.exe", "Window Class"));
        assert!(!is_terminal_window("antigravity.exe", "Chrome_WidgetWin_1"));
        assert!(!is_terminal_window("notepad.exe", "Notepad"));
    }

    #[test]
    fn paste_chords_defined() {
        assert_eq!(paste_chord_vks("ctrl+v"), &[VK_CONTROL, VK_V_KEY]);
        assert_eq!(
            paste_chord_vks("ctrl+shift+v"),
            &[VK_CONTROL, VK_SHIFT, VK_V_KEY]
        );
        assert_eq!(paste_chord_vks("shift+insert"), &[VK_SHIFT, VK_INSERT]);
    }
}
