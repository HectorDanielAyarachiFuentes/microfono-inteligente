//! Non-focus-stealing floating pill overlay rendered natively via Win32 UpdateLayeredWindow + tiny-skia.

use crate::win_input::set_clipboard_text;
use fontdue::{Font, FontSettings};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tiny_skia::{
    Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MA_NOACTIVATE, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

pub const WM_APP_PILL: u32 = WM_APP + 10;
pub const WM_APP_UI: u32 = WM_APP + 11;
const TIMER_ANIM_ID: usize = 1;
const TIMER_AUTOHIDE_ID: usize = 2;

#[derive(Debug, Clone)]
pub enum PillCommand {
    ShowListening { hands_free: bool, mode: String },
    ShowTranscribing { message: String, mode: String },
    ShowNotice { message: String, duration_ms: u32 },
    ShowCopyCard { header: String, text: String },
    UpdateLevel(f32),
    Hide,
    Quit,
}

#[derive(Clone)]
pub struct PillHandle {
    tx: Sender<PillCommand>,
    hwnd: Arc<AtomicIsize>,
}

impl PillHandle {
    fn send(&self, cmd: PillCommand) {
        let _ = self.tx.send(cmd);
        let raw = self.hwnd.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_APP_PILL, 0, 0);
            }
        }
    }

    pub fn show_listening(&self, hands_free: bool, mode: &str) {
        self.send(PillCommand::ShowListening {
            hands_free,
            mode: mode.to_string(),
        });
    }

    pub fn show_transcribing(&self, message: &str, mode: &str) {
        self.send(PillCommand::ShowTranscribing {
            message: message.to_string(),
            mode: mode.to_string(),
        });
    }

    pub fn show_notice(&self, message: &str, duration_ms: u32) {
        self.send(PillCommand::ShowNotice {
            message: message.to_string(),
            duration_ms,
        });
    }

    pub fn show_copy_card(&self, text: &str, header: &str) {
        self.send(PillCommand::ShowCopyCard {
            header: header.to_string(),
            text: text.to_string(),
        });
    }

    pub fn update_level(&self, level: f32) {
        self.send(PillCommand::UpdateLevel(level.clamp(0.0, 1.0)));
    }

    pub fn hide(&self) {
        self.send(PillCommand::Hide);
    }

    pub fn shutdown(&self) {
        self.send(PillCommand::Quit);
    }

    pub fn wake_ui(&self) {
        let raw = self.hwnd.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_APP_UI, 0, 0);
            }
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum PillMode {
    Hidden,
    Listening,
    Transcribing,
    Notice,
    Copy,
}

struct PillRenderer {
    regular: Option<Font>,
    bold: Option<Font>,
}

impl PillRenderer {
    fn new() -> Self {
        let regular = load_windows_font(&[
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ]);
        let bold = load_windows_font(&[
            "C:\\Windows\\Fonts\\segoeuib.ttf",
            "C:\\Windows\\Fonts\\arialbd.ttf",
        ])
        .or_else(|| regular.clone());
        Self { regular, bold }
    }

    fn measure_text(&self, text: &str, px: f32, is_bold: bool) -> f32 {
        let font = if is_bold {
            self.bold.as_ref()
        } else {
            self.regular.as_ref()
        };
        let Some(f) = font else {
            return text.chars().count() as f32 * px * 0.55;
        };
        text.chars()
            .map(|c| f.metrics(c, px).advance_width)
            .sum()
    }

    fn draw_text(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        color: Color,
        is_bold: bool,
    ) {
        let font = if is_bold {
            self.bold.as_ref()
        } else {
            self.regular.as_ref()
        };
        let Some(f) = font else {
            return;
        };
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let data = pixmap.data_mut();

        let cr = (color.red() * 255.0).round() as u32;
        let cg = (color.green() * 255.0).round() as u32;
        let cb = (color.blue() * 255.0).round() as u32;

        let mut cursor_x = x;
        for ch in text.chars() {
            let (metrics, bitmap) = f.rasterize(ch, px);
            let gx = cursor_x.round() as i32 + metrics.xmin;
            let gy = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;

            for row in 0..metrics.height {
                let py = gy + row as i32;
                if py < 0 || py >= ph {
                    continue;
                }
                for col in 0..metrics.width {
                    let px_i = gx + col as i32;
                    if px_i < 0 || px_i >= pw {
                        continue;
                    }
                    let cov = bitmap[row * metrics.width + col] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let idx = ((py as usize) * (pw as usize) + (px_i as usize)) * 4;
                    let inv = 255 - cov;
                    // Premultiplied alpha over existing pixel.
                    let sr = (cr * cov) / 255;
                    let sg = (cg * cov) / 255;
                    let sb = (cb * cov) / 255;
                    data[idx] = (sr + (data[idx] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 1] = (sg + (data[idx + 1] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 2] = (sb + (data[idx + 2] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 3] = (cov + (data[idx + 3] as u32 * inv) / 255).min(255) as u8;
                }
            }
            cursor_x += metrics.advance_width;
        }
    }
}

fn load_windows_font(paths: &[&str]) -> Option<Font> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                return Some(font);
            }
        }
    }
    None
}

pub struct PillWindow {
    hwnd: HWND,
    rx: Receiver<PillCommand>,
    renderer: PillRenderer,
    mode: PillMode,
    action_mode: String,
    label: String,
    copy_text: String,
    level: f32,
    bars: [f32; 7],
    tick: u32,
    copy_btn_bounds: Option<(i32, i32, i32, i32)>,
    close_btn_bounds: Option<(i32, i32, i32, i32)>,
    anim_running: bool,
}

thread_local! {
    static PILL_INSTANCE: RefCell<Option<PillWindow>> = const { RefCell::new(None) };
    static UI_CALLBACK: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
}

pub fn create_pill(on_ui_wake: impl FnMut() + 'static) -> Result<PillHandle, String> {
    let (tx, rx) = mpsc::channel();
    let hwnd_slot = Arc::new(AtomicIsize::new(0));

    let class_name: Vec<u16> = OsStr::new("QuickWriteFloatingPill")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = OsStr::new("Quick Write")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pill_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            300,
            46,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return Err("CreateWindowExW failed for FloatingPill".to_string());
        }

        hwnd_slot.store(hwnd as isize, Ordering::SeqCst);

        UI_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(on_ui_wake));
        });

        PILL_INSTANCE.with(|slot| {
            *slot.borrow_mut() = Some(PillWindow {
                hwnd,
                rx,
                renderer: PillRenderer::new(),
                mode: PillMode::Hidden,
                action_mode: "dictate".to_string(),
                label: String::new(),
                copy_text: String::new(),
                level: 0.0,
                bars: [0.15; 7],
                tick: 0,
                copy_btn_bounds: None,
                close_btn_bounds: None,
                anim_running: false,
            });
        });
    }

    Ok(PillHandle {
        tx,
        hwnd: hwnd_slot,
    })
}

pub fn destroy_pill() {
    PILL_INSTANCE.with(|slot| {
        if let Some(pill) = slot.borrow_mut().take() {
            unsafe {
                DestroyWindow(pill.hwnd);
            }
        }
    });
    UI_CALLBACK.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_APP_PILL => {
            PILL_INSTANCE.with(|slot| {
                if let Some(pill) = slot.borrow_mut().as_mut() {
                    pill.drain_commands();
                }
            });
            return 0;
        }
        WM_APP_UI => {
            UI_CALLBACK.with(|slot| {
                if let Some(cb) = slot.borrow_mut().as_mut() {
                    cb();
                }
            });
            return 0;
        }
        WM_TIMER => {
            let timer_id = wparam;
            PILL_INSTANCE.with(|slot| {
                if let Some(pill) = slot.borrow_mut().as_mut() {
                    pill.on_timer(timer_id);
                }
            });
            return 0;
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            PILL_INSTANCE.with(|slot| {
                if let Some(pill) = slot.borrow_mut().as_mut() {
                    pill.on_click(x, y);
                }
            });
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

impl PillWindow {
    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                PillCommand::Quit => {
                    self.stop_anim();
                    self.cancel_autohide();
                    self.hide_window();
                    unsafe {
                        PostQuitMessage(0);
                    }
                    return;
                }
                PillCommand::Hide => {
                    self.cancel_autohide();
                    self.stop_anim();
                    self.mode = PillMode::Hidden;
                    self.hide_window();
                }
                PillCommand::UpdateLevel(lvl) => {
                    self.level = lvl;
                }
                PillCommand::ShowListening { hands_free, mode } => {
                    self.cancel_autohide();
                    self.action_mode = mode;
                    self.label = if self.action_mode == "rewrite" {
                        if hands_free {
                            "Modo IA (manos libres · Esc cancela)"
                        } else {
                            "Modo IA (hablá tu orden)..."
                        }
                    } else if hands_free {
                        "Escuchando (manos libres · Esc cancela)"
                    } else {
                        "Escuchando..."
                    }
                    .to_string();
                    self.copy_text.clear();
                    self.mode = PillMode::Listening;
                    self.start_anim();
                    self.render_and_show();
                }
                PillCommand::ShowTranscribing { message, mode } => {
                    self.cancel_autohide();
                    self.action_mode = mode;
                    self.label = message;
                    self.copy_text.clear();
                    self.mode = PillMode::Transcribing;
                    self.start_anim();
                    self.render_and_show();
                }
                PillCommand::ShowNotice {
                    message,
                    duration_ms,
                } => {
                    self.cancel_autohide();
                    self.stop_anim();
                    self.mode = PillMode::Notice;
                    self.label = message;
                    self.copy_text.clear();
                    self.render_and_show();
                    self.set_autohide(duration_ms);
                }
                PillCommand::ShowCopyCard { header, text } => {
                    self.cancel_autohide();
                    self.stop_anim();
                    self.mode = PillMode::Copy;
                    self.label = header;
                    self.copy_text = text;
                    self.render_and_show();
                    self.set_autohide(15000);
                }
            }
        }
    }

    fn start_anim(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            unsafe {
                SetTimer(self.hwnd, TIMER_ANIM_ID, 45, None);
            }
        }
    }

    fn stop_anim(&mut self) {
        if self.anim_running {
            self.anim_running = false;
            unsafe {
                KillTimer(self.hwnd, TIMER_ANIM_ID);
            }
        }
    }

    fn set_autohide(&self, ms: u32) {
        unsafe {
            SetTimer(self.hwnd, TIMER_AUTOHIDE_ID, ms.max(100), None);
        }
    }

    fn cancel_autohide(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_AUTOHIDE_ID);
        }
    }

    fn on_timer(&mut self, id: usize) {
        if id == TIMER_AUTOHIDE_ID {
            self.cancel_autohide();
            self.stop_anim();
            self.mode = PillMode::Hidden;
            self.hide_window();
        } else if id == TIMER_ANIM_ID && (self.mode == PillMode::Listening || self.mode == PillMode::Transcribing) {
            self.tick = (self.tick + 1) % 1000;
            if self.mode == PillMode::Listening {
                for i in 0..6 {
                    self.bars[i] = self.bars[i + 1];
                }
                self.bars[6] = self.level.max(0.15);
            }
            self.render_and_show();
        }
    }

    fn on_click(&mut self, x: i32, y: i32) {
        if self.mode != PillMode::Copy {
            return;
        }
        if let Some(b) = self.copy_btn_bounds {
            if x >= b.0 && x <= b.2 && y >= b.1 && y <= b.3 {
                if !self.copy_text.is_empty() {
                    set_clipboard_text(&self.copy_text);
                }
                self.cancel_autohide();
                self.mode = PillMode::Notice;
                self.label = "Texto copiado al portapapeles".to_string();
                self.render_and_show();
                self.set_autohide(1500);
                return;
            }
        }
        if let Some(b) = self.close_btn_bounds {
            if x >= b.0 && x <= b.2 && y >= b.1 && y <= b.3 {
                self.cancel_autohide();
                self.mode = PillMode::Hidden;
                self.hide_window();
            }
        }
    }

    fn hide_window(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn render_and_show(&mut self) {
        self.copy_btn_bounds = None;
        self.close_btn_bounds = None;

        let (w, h, pixmap) = if self.mode == PillMode::Copy {
            let w = 420u32;
            let h = 88u32;
            let mut pm = Pixmap::new(w, h).unwrap();
            draw_rounded_box(&mut pm, 1.5, 1.5, w as f32 - 3.0, h as f32 - 3.0, 16.0, rgb(0x18, 0x18, 0x1B, 0xF2), rgb(0x3F, 0x3F, 0x46, 0xFF));

            self.renderer.draw_text(&mut pm, &self.label, 18.0, 26.0, 13.0, rgb(0xF5, 0x9E, 0x0B, 0xFF), true);

            let flat = self.copy_text.replace('\n', " ");
            let trimmed = flat.trim();
            let preview = if trimmed.is_empty() {
                "(vacío)".to_string()
            } else if trimmed.chars().count() > 42 {
                let s: String = trimmed.chars().take(39).collect();
                format!("{s}...")
            } else {
                trimmed.to_string()
            };
            self.renderer.draw_text(&mut pm, &preview, 18.0, 58.0, 14.0, rgb(0xE4, 0xE4, 0xE7, 0xFF), false);

            let (bx1, by1, bx2, by2) = (w as i32 - 116, 26, w as i32 - 42, 62);
            draw_rounded_box(
                &mut pm,
                bx1 as f32,
                by1 as f32,
                (bx2 - bx1) as f32,
                (by2 - by1) as f32,
                10.0,
                rgb(0x25, 0x63, 0xEB, 0xFF),
                rgb(0x3B, 0x82, 0xF6, 0xFF),
            );
            let tw = self.renderer.measure_text("Copiar", 13.0, true);
            let tx = bx1 as f32 + ((bx2 - bx1) as f32 - tw) * 0.5;
            self.renderer.draw_text(&mut pm, "Copiar", tx, 49.0, 13.0, rgb(0xFF, 0xFF, 0xFF, 0xFF), true);
            self.copy_btn_bounds = Some((bx1, by1, bx2, by2));

            let (cx1, cy1, cx2, cy2) = (w as i32 - 34, 26, w as i32 - 12, 62);
            let mx = (cx1 + cx2) as f32 * 0.5;
            let my = (cy1 + cy2) as f32 * 0.5;
            draw_line(&mut pm, mx - 5.0, my - 5.0, mx + 5.0, my + 5.0, 2.0, rgb(0xA1, 0xA1, 0xAA, 0xFF));
            draw_line(&mut pm, mx + 5.0, my - 5.0, mx - 5.0, my + 5.0, 2.0, rgb(0xA1, 0xA1, 0xAA, 0xFF));
            self.close_btn_bounds = Some((cx1, cy1, cx2, cy2));

            (w, h, pm)
        } else {
            let text_w = self.renderer.measure_text(&self.label, 14.0, true).ceil() as u32;
            let prefix_w = match self.mode {
                PillMode::Listening => 82,
                PillMode::Transcribing => 60,
                _ => 42,
            };
            let w = (prefix_w + text_w + 20).clamp(230, 460);
            let h = 44u32;
            let mut pm = Pixmap::new(w, h).unwrap();
            draw_rounded_box(&mut pm, 1.5, 1.5, w as f32 - 3.0, h as f32 - 3.0, 20.0, rgb(0x18, 0x18, 0x1B, 0xF2), rgb(0x3F, 0x3F, 0x46, 0xFF));

            match self.mode {
                PillMode::Listening => {
                    let dot = if self.action_mode == "rewrite" {
                        if (self.tick / 8) % 2 == 0 {
                            rgb(0xA8, 0x55, 0xF7, 0xFF)
                        } else {
                            rgb(0xC0, 0x84, 0xFC, 0xFF)
                        }
                    } else if (self.tick / 8) % 2 == 0 {
                        rgb(0xEF, 0x44, 0x44, 0xFF)
                    } else {
                        rgb(0xF8, 0x71, 0x71, 0xFF)
                    };
                    draw_circle(&mut pm, 21.0, 22.0, 5.0, dot);

                    for (idx, &lvl) in self.bars.iter().enumerate() {
                        let bx = 34.0 + idx as f32 * 5.0;
                        let bh = (lvl * 18.0).max(4.0);
                        let by1 = 22.0 - bh * 0.5;
                        let by2 = 22.0 + bh * 0.5;
                        draw_line(&mut pm, bx, by1, bx, by2, 2.5, rgb(0xF4, 0xF4, 0xF5, 0xFF));
                    }
                    self.renderer.draw_text(&mut pm, &self.label, 76.0, 27.0, 14.0, rgb(0xF4, 0xF4, 0xF5, 0xFF), true);
                }
                PillMode::Transcribing => {
                    let active_dot = if self.action_mode == "rewrite" {
                        rgb(0xA8, 0x55, 0xF7, 0xFF)
                    } else {
                        rgb(0x60, 0xA5, 0xFA, 0xFF)
                    };
                    let phase = (self.tick % 12) / 4;
                    for idx in 0..3 {
                        let r = if phase == idx { 4.0 } else { 2.5 };
                        let col = if phase == idx { active_dot } else { rgb(0x52, 0x52, 0x5B, 0xFF) };
                        draw_circle(&mut pm, 20.0 + idx as f32 * 10.0, 22.0, r, col);
                    }
                    self.renderer.draw_text(&mut pm, &self.label, 54.0, 27.0, 14.0, rgb(0xE4, 0xE4, 0xE7, 0xFF), true);
                }
                _ => {
                    draw_circle(&mut pm, 21.0, 22.0, 5.0, rgb(0x10, 0xB9, 0x81, 0xFF));
                    self.renderer.draw_text(&mut pm, &self.label, 36.0, 27.0, 14.0, rgb(0xE4, 0xE4, 0xE7, 0xFF), false);
                }
            }
            (w, h, pm)
        };

        let (left, top, right, bottom) = active_work_area();
        let x = left + ((right - left - w as i32) / 2).max(0);
        let y = (bottom - h as i32 - 24).max(top + 16);

        unsafe {
            present_layered_pixmap(self.hwnd, x, y, w as i32, h as i32, &pixmap);
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                w as i32,
                h as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

fn active_work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_null() {
            let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            if !mon.is_null() {
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    rcMonitor: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                    rcWork: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                    dwFlags: 0,
                };
                if GetMonitorInfoW(mon, &mut mi) != 0 {
                    return (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom);
                }
            }
        }
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rc as *mut _ as *mut _, 0) != 0 {
            return (rc.left, rc.top, rc.right, rc.bottom);
        }
    }
    (0, 0, 1920, 1080)
}

unsafe fn present_layered_pixmap(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, pixmap: &Pixmap) {
    let screen_dc: HDC = GetDC(null_mut());
    let mem_dc: HDC = CreateCompatibleDC(screen_dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [Default::default()],
    };

    let mut bits_ptr: *mut core::ffi::c_void = null_mut();
    let hbm: HBITMAP = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
    if !hbm.is_null() && !bits_ptr.is_null() {
        let src = pixmap.data();
        let pixel_count = (w as usize) * (h as usize);
        let mut bgra = vec![0u8; pixel_count * 4];
        for i in 0..pixel_count {
            let s = i * 4;
            // tiny-skia stores premultiplied RGBA; Win32 UpdateLayeredWindow expects premultiplied BGRA.
            bgra[s] = src[s + 2];
            bgra[s + 1] = src[s + 1];
            bgra[s + 2] = src[s];
            bgra[s + 3] = src[s + 3];
        }
        copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());

        let old_obj = SelectObject(mem_dc, hbm as _);
        let dst_pt = POINT { x, y };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            screen_dc,
            &dst_pt,
            &size,
            mem_dc,
            &src_pt,
            0 as COLORREF,
            &blend,
            ULW_ALPHA,
        );
        SelectObject(mem_dc, old_obj);
        DeleteObject(hbm as _);
    }

    DeleteDC(mem_dc);
    ReleaseDC(null_mut(), screen_dc);
}

#[inline]
fn rgb(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(r, g, b, a)
}

fn draw_rounded_box(
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    fill: Color,
    stroke_col: Color,
) {
    let r = r.min(w * 0.5).min(h * 0.5);
    let k = 0.552_284_8 * r;
    let x2 = x + w;
    let y2 = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x2 - r, y);
    pb.cubic_to(x2 - r + k, y, x2, y + r - k, x2, y + r);
    pb.line_to(x2, y2 - r);
    pb.cubic_to(x2, y2 - r + k, x2 - r + k, y2, x2 - r, y2);
    pb.line_to(x + r, y2);
    pb.cubic_to(x + r - k, y2, x, y2 - r + k, x, y2 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();

    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(fill);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);

        let mut spaint = Paint::default();
        spaint.set_color(stroke_col);
        spaint.anti_alias = true;
        let stroke = Stroke {
            width: 1.5,
            ..Stroke::default()
        };
        pm.stroke_path(&path, &spaint, &stroke, Transform::identity(), None);
    }
}

fn draw_circle(pm: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_line(pm: &mut Pixmap, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}
