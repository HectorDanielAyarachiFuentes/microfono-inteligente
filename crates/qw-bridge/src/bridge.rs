//! Linux Hyprland / XWayland bridge implementation.

use crate::config::BridgeConfig;
use evdev::{Device, EventSummary, EventType};
use qw_core::{DictationConfig, DictationStateMachine, StateEvent};
use rustix::event::{poll, PollFd, PollFlags};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use x11rb::connection::Connection;
use x11rb::protocol::res::{self, ClientIdMask, ClientIdSpec};
use x11rb::protocol::xfixes::{self, SelectionEventMask};
use x11rb::protocol::xinput::{self, XIEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as XprotoExt, CreateWindowAux,
    EventMask, InputFocus, PropMode, Window, WindowClass,
};
use x11rb::protocol::xtest;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const CLAUDE_CLASS: &str = "com.anthropic.Claude";
const SPECIAL_WS: &str = "special:qw";
const ESC: u32 = 1;
const LEFT_CTRL: u16 = 29;
const LEFT_SHIFT: u16 = 42;
const KEY_V: u16 = 47;
const STRAY_WINDOW: f64 = 1.0;
const HANDS_FREE_LIMIT: f64 = 115.0;
const PASTE_WINDOW: f64 = 10.0;

const TERMINALS: &[&str] = &[
    "kitty",
    "foot",
    "footclient",
    "alacritty",
    "org.wezfurlong.wezterm",
    "com.mitchellh.ghostty",
    "org.kde.konsole",
    "org.gnome.console",
    "org.gnome.ptyxis",
    "gnome-terminal-server",
    "xterm",
];

#[repr(C)]
struct RawInputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    typ: u16,
    code: u16,
    value: i32,
}

impl RawInputEvent {
    fn as_bytes(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                (self as *const Self) as *const u8,
                std::mem::size_of::<Self>(),
            )
        }
    }
}

pub fn log_msg(msg: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() % 86400;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let ms = now.subsec_millis();
    eprintln!("{h:02}:{m:02}:{s:02}.{ms:03} {msg}");
}

#[derive(Debug, Clone)]
struct FocusedWindow {
    address: String,
    class: String,
    title: String,
    pid: u32,
}

struct BridgeState {
    epoch: Instant,
    triggers: HashMap<u32, (u32, f64)>,
    dictate_in_terminals: bool,
    hypr_dir: PathBuf,
    ydotool_sock: UnixDatagram,

    sm: DictationStateMachine,
    fwd: HashSet<u32>,
    wayland: bool,
    focused: Option<FocusedWindow>,
    frozen_until: f64,
    paste_until: f64,
    saved_clipboard: Option<(String, Vec<u8>)>,
    rule_seq: u64,
    paste_timeout_seq: u64,

    // X11 stand-in window owned by main control connection.
    conn: RustConnection,
    root: Window,
    proxy: Window,
    addr: String,
    net_active: Atom,
    net_name: Atom,
    net_pid: Atom,
    utf8: Atom,
    wm_class: Atom,
    string_atom: Atom,
    cardinal_atom: Atom,
    window_atom: Atom,
}

struct SharedBridge {
    inner: Mutex<BridgeState>,
    timer_cv: Condvar,
    waiting_for: AtomicU16,
    real_press_pair: (Mutex<bool>, Condvar),
    stopping: AtomicBool,
    rule_off_seq: AtomicU64,
}

impl SharedBridge {
    fn now_secs(&self, st: &BridgeState) -> f64 {
        st.epoch.elapsed().as_secs_f64()
    }
}

fn hypr_send(hypr_dir: &PathBuf, cmd: &str) -> Result<UnixStream, String> {
    let sock_path = hypr_dir.join(".socket.sock");
    let mut stream =
        UnixStream::connect(&sock_path).map_err(|e| format!("hypr connect: {e}"))?;
    stream
        .write_all(cmd.as_bytes())
        .map_err(|e| format!("hypr write: {e}"))?;
    Ok(stream)
}

fn hypr_read(mut stream: UnixStream) -> Result<String, String> {
    let mut out = Vec::new();
    stream
        .read_to_end(&mut out)
        .map_err(|e| format!("hypr read: {e}"))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn hypr(hypr_dir: &PathBuf, cmd: &str) -> Result<String, String> {
    hypr_read(hypr_send(hypr_dir, cmd)?)
}

fn popup_rule_lua(on: bool) -> String {
    let en = if on { "true" } else { "false" };
    format!(
        "local popup = {{ class = '{CLAUDE_CLASS}', float = true }} \
if not qw_popup_look then qw_popup_look = hl.window_rule({{ name = 'qw-popup-look', \
match = popup, pin = true, no_blur = true, no_shadow = true }}) end \
if not qw_popup_rule then qw_popup_rule = hl.window_rule({{ name = 'qw-popup', \
match = popup, no_initial_focus = true, no_focus = true }}) end \
qw_popup_rule:set_enabled({en})"
    )
}

fn is_terminal_class(cls: &str) -> bool {
    let lower = cls.to_lowercase();
    TERMINALS.contains(&lower.as_str())
}

fn send_state_stream(hypr_dir: &PathBuf, addr: &str, keycode: u32, state: &str) -> Result<UnixStream, String> {
    let cmd = format!(
        "dispatch hl.dsp.send_key_state({{mods='', key='code:{keycode}', state='{state}', window='{addr}'}})"
    );
    hypr_send(hypr_dir, &cmd)
}

fn popup_rule(hypr_dir: &PathBuf, on: bool) {
    let cmd = format!("eval {}", popup_rule_lua(on));
    match hypr(hypr_dir, &cmd) {
        Ok(out) if out.trim() == "ok" => {}
        Ok(out) => log_msg(&format!("popup rule: {}", out.trim())),
        Err(e) => log_msg(&format!("popup rule error: {e}")),
    }
}

fn save_clipboard() -> Option<(String, Vec<u8>)> {
    let out = Command::new("wl-paste")
        .arg("--list-types")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let types_str = String::from_utf8_lossy(&out.stdout);
    let types: Vec<&str> = types_str.split_whitespace().collect();
    if types.is_empty() {
        return None;
    }
    let kind = types
        .iter()
        .copied()
        .find(|t| t.starts_with("text/plain"))
        .unwrap_or(types[0])
        .to_string();
    let data = Command::new("wl-paste")
        .args(["-n", "-t", &kind])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?
        .stdout;
    Some((kind, data))
}

impl BridgeState {
    fn claim(&self) {
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.net_active,
            self.window_atom,
            &[self.proxy],
        );
        let _ = self
            .conn
            .set_input_focus(InputFocus::POINTER_ROOT, self.proxy, x11rb::CURRENT_TIME);
        let _ = self.conn.sync();
    }

    fn present(&self, w: &FocusedWindow) {
        let cls = if self.dictate_in_terminals && is_terminal_class(&w.class) {
            "qw-terminal"
        } else {
            w.class.as_str()
        };
        let mut wm_cls = Vec::with_capacity(cls.len() * 2 + 2);
        wm_cls.extend_from_slice(cls.as_bytes());
        wm_cls.push(0);
        wm_cls.extend_from_slice(cls.as_bytes());
        wm_cls.push(0);

        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.proxy,
            self.wm_class,
            self.string_atom,
            &wm_cls,
        );
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.proxy,
            self.net_name,
            self.utf8,
            w.title.as_bytes(),
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.proxy,
            self.net_pid,
            self.cardinal_atom,
            &[w.pid],
        );
    }

    fn tap(&self, keycode: u32, down: bool) {
        let st = if down { "down" } else { "up" };
        if let Ok(s) = send_state_stream(&self.hypr_dir, &self.addr, keycode, st) {
            let _ = hypr_read(s);
        }
    }

    fn chord(&self, codes: &[u16]) {
        let send_ev = |typ: u16, code: u16, value: i32| {
            let ev = RawInputEvent {
                tv_sec: 0,
                tv_usec: 0,
                typ,
                code,
                value,
            };
            let _ = self.ydotool_sock.send(ev.as_bytes());
        };
        for &c in codes {
            send_ev(1, c, 1);
            send_ev(0, 0, 0);
        }
        for &c in codes.iter().rev() {
            send_ev(1, c, 0);
            send_ev(0, 0, 0);
        }
    }

    fn release_all(&mut self) {
        let _ = self.sm.reset();
        let fwd: Vec<u32> = self.fwd.drain().collect();
        for code in fwd {
            if let Some(&(sends, _)) = self.triggers.get(&code) {
                let xk = sends + 8;
                if let Ok(s) = send_state_stream(&self.hypr_dir, &self.addr, xk, "up") {
                    let _ = hypr_read(s);
                }
                let _ = xtest::fake_input(&self.conn, 3, xk as u8, 0, x11rb::NONE, 0, 0, 0);
                let _ = self.conn.sync();
            } else {
                self.tap(code + 8, false);
            }
        }
    }
}

fn hold_down(shared: &Arc<SharedBridge>, keycode: u32) {
    let hypr_dir = {
        let mut st = shared.inner.lock().unwrap();
        st.rule_seq += 1;
        shared.rule_off_seq.store(st.rule_seq, Ordering::SeqCst);
        st.paste_until = 0.0;
        st.hypr_dir.clone()
    };

    popup_rule(&hypr_dir, true);

    let shared_clip = Arc::clone(shared);
    thread::spawn(move || {
        let saved = save_clipboard();
        let mut st = shared_clip.inner.lock().unwrap();
        st.saved_clipboard = saved;
    });

    shared.waiting_for.store(keycode as u16, Ordering::SeqCst);
    {
        let (mtx, _) = &shared.real_press_pair;
        *mtx.lock().unwrap() = false;
    }

    let (addr, res_stream) = {
        let st = shared.inner.lock().unwrap();
        st.claim();
        let _ = st.conn.grab_server();
        let _ = st.conn.sync();
        let s = send_state_stream(&st.hypr_dir, &st.addr, keycode, "down");
        (st.addr.clone(), s)
    };

    // Wait outside lock so `run_x` can signal real_press_pair.
    let seen = {
        let (mtx, cv) = &shared.real_press_pair;
        let guard = mtx.lock().unwrap();
        if *guard {
            true
        } else {
            let (g, _) = cv.wait_timeout(guard, Duration::from_millis(50)).unwrap();
            *g
        }
    };

    {
        let st = shared.inner.lock().unwrap();
        let _ = xtest::fake_input(&st.conn, 2, keycode as u8, 0, x11rb::NONE, 0, 0, 0);
        let _ = st.conn.sync();
        let _ = st.conn.ungrab_server();
        let _ = st.conn.sync();
    }
    shared.waiting_for.store(0, Ordering::SeqCst);

    let out = res_stream.and_then(hypr_read).unwrap_or_default();
    let _ = addr;
    log_msg(&format!(
        "hold down {keycode} {} {}",
        if seen { "ok" } else { "X never saw the press" },
        out.trim()
    ));
}

fn hold_up(shared: &Arc<SharedBridge>, keycode: u32) {
    let (hypr_dir, rule_seq, paste_until, out) = {
        let mut st = shared.inner.lock().unwrap();
        let now = shared.now_secs(&st);
        st.paste_until = now + PASTE_WINDOW;
        st.frozen_until = now + PASTE_WINDOW;
        st.rule_seq += 1;
        let rseq = st.rule_seq;
        shared.rule_off_seq.store(rseq, Ordering::SeqCst);
        st.paste_timeout_seq += 1;
        let pseq = st.paste_timeout_seq;
        let s = send_state_stream(&st.hypr_dir, &st.addr, keycode, "up");
        let _ = xtest::fake_input(&st.conn, 3, keycode as u8, 0, x11rb::NONE, 0, 0, 0);
        let _ = st.conn.sync();
        let out = s.and_then(hypr_read).unwrap_or_default();
        (st.hypr_dir.clone(), rseq, (pseq, st.paste_until), out)
    };
    log_msg(&format!("hold up {keycode} {}", out.trim()));

    let shared_rule = Arc::clone(shared);
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(15));
        if shared_rule.rule_off_seq.load(Ordering::SeqCst) == rule_seq {
            popup_rule(&hypr_dir, false);
        }
    });

    let shared_to = Arc::clone(shared);
    thread::spawn(move || {
        thread::sleep(Duration::from_secs_f64(PASTE_WINDOW + 0.1));
        let mut do_off = None;
        {
            let mut st = shared_to.inner.lock().unwrap();
            if st.paste_timeout_seq == paste_until.0
                && (st.paste_until - paste_until.1).abs() < 1e-6
                && !st.sm.is_recording()
            {
                st.rule_seq += 1;
                shared_to.rule_off_seq.store(st.rule_seq, Ordering::SeqCst);
                do_off = Some(st.hypr_dir.clone());
            }
        }
        if let Some(dir) = do_off {
            popup_rule(&dir, false);
        }
        refocus(&shared_to);
    });
}

fn handle_state_events(shared: &Arc<SharedBridge>, events: Vec<StateEvent>) {
    for ev in events {
        match ev {
            StateEvent::Start { trigger, hands_free } => {
                if hands_free {
                    log_msg("hands-free dictation started");
                }
                let xk = {
                    let mut st = shared.inner.lock().unwrap();
                    if let Some(ref w) = st.focused.clone() {
                        st.present(w);
                    }
                    st.fwd.insert(trigger);
                    st.triggers[&trigger].0 + 8
                };
                hold_down(shared, xk);
            }
            StateEvent::Stop { trigger } | StateEvent::Cancel { trigger } => {
                let is_cancel = matches!(ev, StateEvent::Cancel { .. });
                if is_cancel {
                    log_msg("hands-free dictation cancelled");
                } else {
                    log_msg("hands-free dictation finished");
                }
                let xk = {
                    let mut st = shared.inner.lock().unwrap();
                    st.fwd.remove(&trigger);
                    st.triggers[&trigger].0 + 8
                };
                hold_up(shared, xk);
            }
        }
    }
}

fn handle_key_event(shared: &Arc<SharedBridge>, code: u32, down: bool) {
    let (events, forward_tap) = {
        let mut st = shared.inner.lock().unwrap();
        let now = st.epoch.elapsed().as_secs_f64();

        if st.triggers.contains_key(&code) {
            if down && (!st.wayland || st.sm.is_recording()) && !st.sm.is_hands_free() {
                return;
            }
            let out = st.sm.handle_key(now, code, down);
            (out.events, None)
        } else if !down {
            let tap = if st.fwd.remove(&code) {
                Some((code + 8, false))
            } else {
                None
            };
            let out = st.sm.handle_key(now, code, false);
            (out.events, tap)
        } else {
            let was_hands_free = st.sm.is_hands_free();
            let was_recording = st.sm.is_recording();
            let armed_at = st.sm.armed_at();
            let out = st.sm.handle_key(now, code, true);

            let tap = if !st.wayland || !was_recording {
                None
            } else if code != ESC && (was_hands_free || now - armed_at > STRAY_WINDOW) {
                None
            } else {
                st.fwd.insert(code);
                Some((code + 8, true))
            };
            (out.events, tap)
        }
    };
    shared.timer_cv.notify_one();

    if let Some((xk, is_down)) = forward_tap {
        let st = shared.inner.lock().unwrap();
        st.tap(xk, is_down);
    }
    if !events.is_empty() {
        handle_state_events(shared, events);
    }
}

fn refocus(shared: &Arc<SharedBridge>) {
    let hypr_dir = shared.inner.lock().unwrap().hypr_dir.clone();
    let raw = match hypr(&hypr_dir, "j/activewindow") {
        Ok(s) => s,
        Err(e) => {
            log_msg(&format!("activewindow failed: {e}"));
            return;
        }
    };
    let w: Value = match serde_json::from_str(if raw.trim().is_empty() { "{}" } else { &raw }) {
        Ok(v) => v,
        Err(e) => {
            log_msg(&format!("activewindow json failed: {e}"));
            return;
        }
    };
    if w.get("initialClass").and_then(|v| v.as_str()) == Some("qw-proxy") {
        return;
    }

    let cls = w.get("class").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let xwayland = w.get("xwayland").and_then(|v| v.as_bool()).unwrap_or(false);
    let floating = w.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
    let pid = w.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let addr = w.get("address").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let title = w.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();

    let popup = cls == CLAUDE_CLASS && xwayland && floating;
    let mut focus_back_addr = None;
    {
        let mut st = shared.inner.lock().unwrap();
        let now = st.epoch.elapsed().as_secs_f64();
        if popup && (st.sm.is_recording() || now < st.paste_until) {
            if let Some(ref foc) = st.focused {
                focus_back_addr = Some(foc.address.clone());
            }
        } else {
            if xwayland {
                st.release_all();
            }
            let wl = pid != 0 && !xwayland;
            st.wayland = wl;
            if wl {
                let fw = FocusedWindow {
                    address: addr,
                    class: cls.clone(),
                    title,
                    pid,
                };
                if !st.sm.is_recording() && now >= st.frozen_until {
                    st.present(&fw);
                }
                st.focused = Some(fw);
                st.claim();
            }
        }
    }
    if let Some(back_addr) = focus_back_addr {
        let res = hypr(
            &hypr_dir,
            &format!("dispatch hl.dsp.focus({{window='address:{back_addr}'}})"),
        )
        .unwrap_or_default();
        log_msg(&format!("popup took focus, handed it back: {}", res.trim()));
        return;
    }

    log_msg(&format!(
        "focus: {cls} {}",
        if xwayland { "xwayland" } else { "wayland" }
    ));
}

fn reclaim(shared: &Arc<SharedBridge>) {
    let st = shared.inner.lock().unwrap();
    if !st.wayland {
        return;
    }
    let reply = match st
        .conn
        .get_property(false, st.root, st.net_active, AtomEnum::WINDOW, 0, 1)
        .and_then(|c| Ok(c.reply()))
    {
        Ok(Ok(r)) => r,
        _ => return,
    };
    let cur = reply.value32().and_then(|mut it| it.next()).unwrap_or(0);
    if cur != st.proxy {
        st.claim();
    }
}

fn paste_text(shared: &Arc<SharedBridge>, text: Option<Vec<u8>>) {
    let (w, saved) = {
        let st = shared.inner.lock().unwrap();
        if !st.wayland {
            return;
        }
        (st.focused.clone(), st.saved_clipboard.clone())
    };
    let Some(w) = w else {
        return;
    };

    let len = text.as_ref().map(|t| t.len()).unwrap_or(0);
    if let Some(bytes) = text {
        if !bytes.is_empty() {
            if let Ok(mut child) = Command::new("wl-copy")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&bytes);
                }
                let _ = child.wait();
            }
        }
    }

    thread::sleep(Duration::from_millis(60));
    {
        let mut st = shared.inner.lock().unwrap();
        if is_terminal_class(&w.class) {
            st.chord(&[LEFT_CTRL, LEFT_SHIFT, KEY_V]);
        } else {
            st.chord(&[LEFT_CTRL, KEY_V]);
        }
        st.frozen_until = 0.0;
    }
    log_msg(&format!("pasted {len} bytes into {}", w.class));

    if let Some((kind, data)) = saved {
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(1500));
            if let Ok(mut child) = Command::new("wl-copy")
                .args(["-t", &kind])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&data);
                }
                let _ = child.wait();
            }
        });
    }
    refocus(shared);
}

fn owned_by_claude(conn: &RustConnection, owner: Window) -> bool {
    let spec = ClientIdSpec {
        client: owner,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let reply = match res::query_client_ids(conn, &[spec]).and_then(|c| Ok(c.reply())) {
        Ok(Ok(r)) => r,
        _ => return false,
    };
    for id in reply.ids {
        for pid in id.value {
            let comm = format!("/proc/{pid}/comm");
            if let Ok(name) = fs::read_to_string(comm) {
                if name.trim() == "claude-desktop" {
                    return true;
                }
            }
        }
    }
    false
}

fn x_clipboard(
    conn: &RustConnection,
    win: Window,
    utf8: Atom,
    stash: &mut VecDeque<Event>,
) -> Option<Vec<u8>> {
    let clip = conn.intern_atom(false, b"CLIPBOARD").ok()?.reply().ok()?.atom;
    let prop = conn.intern_atom(false, b"QW_BRIDGE").ok()?.reply().ok()?.atom;
    let _ = conn.convert_selection(win, clip, utf8, prop, x11rb::CURRENT_TIME);
    let _ = conn.flush();

    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if let Ok(Some(ev)) = conn.poll_for_event() {
            match ev {
                Event::SelectionNotify(sn) => {
                    if sn.property == x11rb::NONE {
                        return None;
                    }
                    let got = conn
                        .get_property(true, win, prop, AtomEnum::ANY, 0, u32::MAX / 4)
                        .ok()?
                        .reply()
                        .ok()?;
                    return Some(got.value);
                }
                other => stash.push_back(other),
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    None
}

fn run_x(shared: Arc<SharedBridge>) {
    let (conn, screen_num) = match RustConnection::connect(None) {
        Ok(c) => c,
        Err(e) => {
            log_msg(&format!("X11 event connection failed: {e}"));
            return;
        }
    };
    let root = conn.setup().roots[screen_num].root;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING").unwrap().reply().unwrap().atom;
    let net_active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let clip = conn.intern_atom(false, b"CLIPBOARD").unwrap().reply().unwrap().atom;

    let devs = xinput::xi_query_device(&conn, 0u16)
        .unwrap()
        .reply()
        .unwrap();
    let xtest_kbd = devs
        .infos
        .iter()
        .find(|d| String::from_utf8_lossy(&d.name) == "Virtual core XTEST keyboard")
        .map(|d| d.deviceid)
        .unwrap_or(0);

    let mask = vec![xinput::EventMask {
        deviceid: 1u16, // XIAllMasterDevices
        mask: vec![XIEventMask::RAW_KEY_PRESS],
    }];
    let _ = xinput::xi_select_events(&conn, root, &mask);
    let _ = conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    );
    let _ = xfixes::query_version(&conn, 4, 0).unwrap().reply();
    let _ = xfixes::select_selection_input(
        &conn,
        root,
        clip,
        SelectionEventMask::SET_SELECTION_OWNER,
    );

    let win = conn.generate_id().unwrap();
    let _ = conn.create_window(
        x11rb::COPY_FROM_PARENT as u8,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::COPY_FROM_PARENT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::default(),
    );
    let _ = conn.sync();

    let mut stash: VecDeque<Event> = VecDeque::new();
    while !shared.stopping.load(Ordering::Relaxed) {
        let ev = if let Some(e) = stash.pop_front() {
            e
        } else {
            match conn.wait_for_event() {
                Ok(e) => e,
                Err(_) => break,
            }
        };

        match ev {
            Event::PropertyNotify(pn) => {
                if pn.atom == net_active {
                    let s = Arc::clone(&shared);
                    thread::spawn(move || reclaim(&s));
                }
            }
            Event::XfixesSelectionNotify(sn) => {
                let is_paste_window = {
                    let mut st = shared.inner.lock().unwrap();
                    let now = st.epoch.elapsed().as_secs_f64();
                    if now < st.paste_until && sn.owner != x11rb::NONE && owned_by_claude(&conn, sn.owner) {
                        st.paste_until = 0.0;
                        true
                    } else {
                        false
                    }
                };
                if is_paste_window {
                    let text = x_clipboard(&conn, win, utf8, &mut stash);
                    let s = Arc::clone(&shared);
                    thread::spawn(move || paste_text(&s, text));
                }
            }
            Event::XinputRawKeyPress(rk) => {
                let waiting = shared.waiting_for.load(Ordering::Relaxed);
                if rk.sourceid != xtest_kbd && rk.detail as u16 == waiting && waiting != 0 {
                    let (mtx, cv) = &shared.real_press_pair;
                    *mtx.lock().unwrap() = true;
                    cv.notify_all();
                }
            }
            _ => {}
        }
    }
}

fn run_focus(shared: Arc<SharedBridge>) {
    let sock_path = shared.inner.lock().unwrap().hypr_dir.join(".socket2.sock");
    let mut stream = match UnixStream::connect(&sock_path) {
        Ok(s) => s,
        Err(e) => {
            log_msg(&format!("Hyprland event socket failed: {e}"));
            return;
        }
    };
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while !shared.stopping.load(Ordering::Relaxed) {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => std::process::exit(0),
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    if line.starts_with(b"activewindowv2>>") {
                        refocus(&shared);
                    }
                }
            }
        }
    }
}

fn discover_keyboards() -> Vec<(PathBuf, Device)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.starts_with("event") {
            continue;
        }
        let Ok(dev) = Device::open(&path) else {
            continue;
        };
        let name = dev.name().unwrap_or("");
        if name.to_lowercase().contains("ydotool") {
            continue;
        }
        let has_rep = dev.supported_events().contains(EventType::REPEAT);
        let has_keys = dev.supported_keys().is_some();
        if has_rep && has_keys {
            let _ = dev.set_nonblocking(true);
            out.push((path, dev));
        }
    }
    out
}

fn run_keys(shared: Arc<SharedBridge>) {
    let mut devices: HashMap<PathBuf, Device> = HashMap::new();
    let mut last_scan = Instant::now() - Duration::from_secs(10);

    while !shared.stopping.load(Ordering::Relaxed) {
        if last_scan.elapsed() >= Duration::from_secs(3) {
            for (path, dev) in discover_keyboards() {
                if !devices.contains_key(&path) {
                    log_msg(&format!("watching {}", path.display()));
                    devices.insert(path, dev);
                }
            }
            last_scan = Instant::now();
        }

        let mut poll_fds: Vec<PollFd<'_>> = devices
            .values()
            .map(|d| PollFd::new(d, PollFlags::IN))
            .collect();
        let timeout = rustix::event::Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        let _ = poll(&mut poll_fds, Some(&timeout));

        let mut dead = Vec::new();
        let mut key_events = Vec::new();
        for (path, dev) in &mut devices {
            match dev.fetch_events() {
                Ok(iter) => {
                    for ev in iter {
                        if let EventSummary::Key(_, kc, val) = ev.destructure() {
                            if val == 0 || val == 1 {
                                key_events.push((kc.code() as u32, val == 1));
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => dead.push(path.clone()),
            }
        }
        for p in dead {
            devices.remove(&p);
        }
        for (code, down) in key_events {
            handle_key_event(&shared, code, down);
        }
    }
}

pub fn run_bridge(cfg: BridgeConfig) -> Result<(), String> {
    let runtime_dir = env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR not set")?;
    let hypr_sig =
        env::var("HYPRLAND_INSTANCE_SIGNATURE").map_err(|_| "HYPRLAND_INSTANCE_SIGNATURE not set")?;
    let hypr_dir = PathBuf::from(&runtime_dir).join("hypr").join(hypr_sig);

    let (conn, screen_num) =
        RustConnection::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
    let root = conn.setup().roots[screen_num].root;

    let net_active = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").unwrap().reply().unwrap().atom;
    let net_name = conn.intern_atom(false, b"_NET_WM_NAME").unwrap().reply().unwrap().atom;
    let net_pid = conn.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING").unwrap().reply().unwrap().atom;
    let wm_class = AtomEnum::WM_CLASS.into();
    let wm_name: Atom = AtomEnum::WM_NAME.into();
    let string_atom = AtomEnum::STRING.into();
    let cardinal_atom = AtomEnum::CARDINAL.into();
    let window_atom = AtomEnum::WINDOW.into();

    let proxy = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
    conn.create_window(
        x11rb::COPY_FROM_PARENT as u8,
        proxy,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::COPY_FROM_PARENT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().background_pixel(0),
    )
    .map_err(|e| format!("create_window: {e}"))?;
    let _ = conn.change_property8(PropMode::REPLACE, proxy, wm_class, string_atom, b"qw-proxy\0qw-proxy\0");
    let _ = conn.change_property8(PropMode::REPLACE, proxy, wm_name, string_atom, b"qw-proxy");
    let _ = conn.map_window(proxy);
    let _ = conn.sync();

    let mut addr = None;
    for _ in 0..60 {
        if let Ok(clients_json) = hypr(&hypr_dir, "j/clients") {
            if let Ok(Value::Array(clients)) = serde_json::from_str::<Value>(&clients_json) {
                if let Some(c) = clients
                    .iter()
                    .find(|c| c.get("initialClass").and_then(|v| v.as_str()) == Some("qw-proxy"))
                {
                    if let Some(a) = c.get("address").and_then(|v| v.as_str()) {
                        addr = Some(format!("address:{a}"));
                        break;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    let addr = addr.ok_or_else(|| "Hyprland never mapped the stand-in window".to_string())?;
    let moved = hypr(
        &hypr_dir,
        &format!("dispatch hl.dsp.window.move({{workspace='{SPECIAL_WS}', window='{addr}', follow=false}})"),
    )?;
    log_msg(&format!("stand-in 0x{proxy:x} {addr} {}", moved.trim()));

    let ydotool_sock = UnixDatagram::unbound().map_err(|e| format!("ydotool sock: {e}"))?;
    ydotool_sock
        .connect(PathBuf::from(&runtime_dir).join(".ydotool_socket"))
        .map_err(|e| format!("connect .ydotool_socket: {e}"))?;

    let mut sm_triggers = HashMap::new();
    for (&hold, &(_sends, delay)) in &cfg.triggers {
        sm_triggers.insert(hold, delay);
    }
    let mut dcfg = DictationConfig::new(sm_triggers, ESC);
    dcfg.hands_free_limit = HANDS_FREE_LIMIT;
    dcfg.stray_window = STRAY_WINDOW;
    dcfg.cancel_on_stray_key = false;

    let shared = Arc::new(SharedBridge {
        inner: Mutex::new(BridgeState {
            epoch: Instant::now(),
            triggers: cfg.triggers,
            dictate_in_terminals: cfg.dictate_in_terminals,
            hypr_dir,
            ydotool_sock,
            sm: DictationStateMachine::new(dcfg),
            fwd: HashSet::new(),
            wayland: false,
            focused: None,
            frozen_until: 0.0,
            paste_until: 0.0,
            saved_clipboard: None,
            rule_seq: 0,
            paste_timeout_seq: 0,
            conn,
            root,
            proxy,
            addr,
            net_active,
            net_name,
            net_pid,
            utf8,
            wm_class,
            string_atom,
            cardinal_atom,
            window_atom,
        }),
        timer_cv: Condvar::new(),
        waiting_for: AtomicU16::new(0),
        real_press_pair: (Mutex::new(false), Condvar::new()),
        stopping: AtomicBool::new(false),
        rule_off_seq: AtomicU64::new(0),
    });

    // Block SIGINT/SIGTERM before spawning worker threads so only the cleanup thread catches them.
    install_signal_cleanup(&shared);

    // Timer thread driving hold delays and hands-free timeouts.
    let shared_timer = Arc::clone(&shared);
    thread::spawn(move || loop {
        let mut st = shared_timer.inner.lock().unwrap();
        if shared_timer.stopping.load(Ordering::Relaxed) {
            break;
        }
        let now = st.epoch.elapsed().as_secs_f64();
        let evs = st.sm.tick(now);
        if !evs.is_empty() {
            drop(st);
            handle_state_events(&shared_timer, evs);
            continue;
        }
        match st.sm.next_deadline() {
            Some(deadline) => {
                let wait = (deadline - now).max(0.001);
                let _ = shared_timer
                    .timer_cv
                    .wait_timeout(st, Duration::from_secs_f64(wait));
            }
            None => {
                drop(shared_timer.timer_cv.wait(st));
            }
        }
    });

    refocus(&shared);

    let shared_x = Arc::clone(&shared);
    thread::spawn(move || run_x(shared_x));
    let shared_focus = Arc::clone(&shared);
    thread::spawn(move || run_focus(shared_focus));

    run_keys(shared);
    Ok(())
}

fn install_signal_cleanup(shared: &Arc<SharedBridge>) {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());

        let s = Arc::clone(shared);
        thread::spawn(move || {
            let mut sig: libc::c_int = 0;
            if libc::sigwait(&set, &mut sig) == 0 {
                s.stopping.store(true, Ordering::SeqCst);
                let mut st = s.inner.lock().unwrap();
                st.release_all();
                let hypr_dir = st.hypr_dir.clone();
                let _ = st.conn.destroy_window(st.proxy);
                let _ = st.conn.sync();
                drop(st);
                popup_rule(&hypr_dir, false);
                std::process::exit(0);
            }
        });
    }
}
