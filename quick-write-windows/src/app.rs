//! Main orchestrator tying Win32 hook, audio capture, Gemini/Whisper, pill, tray, and paste.

use crate::audio::AudioRecorder;
use crate::config::{ensure_config_file, load_config, resolve_config_path, vk_name, AppConfig};
use crate::gemini::GeminiTranscriber;
use crate::pill::{create_pill, destroy_pill, PillHandle};
use crate::transcriber::WhisperTranscriber;
use crate::tray::{TrayAction, TrayController};
use crate::win_input::{
    get_clipboard_text, get_foreground_window_info, send_paste_chord, set_clipboard_text,
    HookEvent, KeyboardHookController, WindowInfo,
};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tray_icon::menu::MenuEvent;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwareness, PROCESS_SYSTEM_DPI_AWARE};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, SetProcessDPIAware, TranslateMessage, MSG, SW_SHOWNORMAL,
};

static LOG_FILE: OnceLock<Mutex<Option<fs::File>>> = OnceLock::new();

pub fn default_log_path() -> PathBuf {
    if let Ok(local) = env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join("quick-write").join("qw-win.log");
        }
    }
    PathBuf::from("qw-win.log")
}

pub fn init_logging(log_path: &Path) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .ok();
    let _ = LOG_FILE.set(Mutex::new(file));
}

pub fn log_line(level: &str, msg: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() % 86400;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let ms = now.subsec_millis();
    let line = format!("{h:02}:{m:02}:{s:02}.{ms:03} {level} {msg}\n");
    eprint!("{line}");
    if let Some(mtx) = LOG_FILE.get() {
        if let Ok(mut guard) = mtx.lock() {
            if let Some(f) = guard.as_mut() {
                let _ = f.write_all(line.as_bytes());
                let _ = f.flush();
            }
        }
    }
}

fn short_error(msg: &str) -> String {
    if msg.contains("503") || msg.contains("UNAVAILABLE") {
        return "Gemini saturado (503) · reintentá".to_string();
    }
    if msg.contains("429") || msg.contains("RESOURCE_EXHAUSTED") {
        return "Límite de cuota Gemini (429)".to_string();
    }
    if msg.contains("API_KEY_INVALID") || msg.contains("401") || msg.contains("403") {
        return "API key de Gemini inválida".to_string();
    }
    if msg.contains("504")
        || msg.to_lowercase().contains("timed out")
        || msg.contains("DEADLINE_EXCEEDED")
    {
        return "Tiempo de espera agotado (ver red)".to_string();
    }
    let first = msg.lines().next().unwrap_or(msg);
    first.chars().take(48).collect()
}

fn open_with_shell(path: &Path) {
    let wide_op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide_op.as_ptr(),
            wide_file.as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        );
    }
}

enum WorkerJob {
    InitBackend,
    Start { hands_free: bool, mode: String },
    Stop,
    Cancel,
    ToggleEnabled,
    SetLanguage(String),
    SetProvider(String),
    ReloadConfig,
    PreloadWhisper,
    Quit,
}

enum UiUpdate {
    TrayState {
        state: String,
        tooltip: String,
        status_text: String,
    },
    SyncChecks {
        enabled: bool,
        provider: String,
        language: String,
    },
}

struct AppState {
    config: Mutex<AppConfig>,
    config_path: PathBuf,
    enabled: AtomicBool,
    recording: AtomicBool,
    active_mode: Mutex<String>,
    rewrite_clipboard: Mutex<Option<String>>,
    restore_token: AtomicU64,

    pill: PillHandle,
    recorder: AudioRecorder,
    gemini: Mutex<GeminiTranscriber>,
    transcriber: Mutex<WhisperTranscriber>,
    hook: Mutex<Option<KeyboardHookController>>,
    ui_tx: Sender<UiUpdate>,
    job_tx: Sender<WorkerJob>,
}

impl AppState {
    fn should_use_gemini(&self, cfg: &AppConfig, gemini: &GeminiTranscriber) -> bool {
        match cfg.backend.provider.as_str() {
            "whisper" => false,
            "gemini" => gemini.is_configured() || !cfg.backend.fallback_to_whisper,
            _ => gemini.is_configured(),
        }
    }

    fn active_backend_label(&self) -> String {
        let cfg = self.config.lock().unwrap().clone();
        let gemini = self.gemini.lock().unwrap();
        if self.should_use_gemini(&cfg, &gemini) && gemini.is_configured() {
            return gemini.backend_summary();
        }
        drop(gemini);
        self.transcriber.lock().unwrap().backend_summary()
    }

    fn send_ui(&self, upd: UiUpdate) {
        let _ = self.ui_tx.send(upd);
        self.pill.wake_ui();
    }

    fn update_status(&self, state: &str, msg: &str) {
        self.send_ui(UiUpdate::TrayState {
            state: state.to_string(),
            tooltip: msg.to_string(),
            status_text: msg.to_string(),
        });
    }

    fn set_idle_status(&self) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let backend = self.active_backend_label();
        self.send_ui(UiUpdate::TrayState {
            state: "ready".to_string(),
            tooltip: format!("Quick Write · {backend}"),
            status_text: format!("Listo · {backend}"),
        });
    }

    fn sync_tray_checks(&self) {
        let cfg = self.config.lock().unwrap();
        self.send_ui(UiUpdate::SyncChecks {
            enabled: self.enabled.load(Ordering::Relaxed),
            provider: cfg.backend.provider.clone(),
            language: cfg.whisper.language.clone(),
        });
    }

    fn init_backend(&self) {
        let cfg = self.config.lock().unwrap().clone();
        let trigger_names = cfg
            .triggers
            .keys()
            .map(|&vk| vk_name(vk))
            .collect::<Vec<_>>()
            .join(", ");

        let (use_gemini, is_configured, gemini_summary) = {
            let gem = self.gemini.lock().unwrap();
            (
                self.should_use_gemini(&cfg, &gem),
                gem.is_configured(),
                gem.backend_summary(),
            )
        };

        if use_gemini && is_configured {
            self.set_idle_status();
            log_line("INFO", &format!("Using {gemini_summary}"));
            self.pill.show_notice(
                &format!("Listo · {gemini_summary} ({trigger_names})"),
                2600,
            );
            return;
        }

        if cfg.backend.provider == "gemini" && !is_configured {
            log_line("WARN", "GEMINI_API_KEY missing; falling back to local Whisper");
            if !cfg.backend.fallback_to_whisper {
                self.update_status("error", "Falta GEMINI_API_KEY");
                self.pill.show_notice("Agregá GEMINI_API_KEY en config.toml", 3600);
                return;
            }
        }

        self.preload_whisper(Some(&trigger_names));
    }

    fn preload_whisper(&self, announce_triggers: Option<&str>) {
        let res = {
            let tr = self.transcriber.lock().unwrap();
            let cb = |msg: &str| self.update_status("loading", msg);
            tr.ensure_loaded(Some(&cb))
        };
        match res {
            Ok(()) => {
                self.set_idle_status();
                if let Some(triggers) = announce_triggers {
                    let provider = self.config.lock().unwrap().backend.provider.clone();
                    let suffix = if provider == "gemini" {
                        " (sin GEMINI_API_KEY)"
                    } else {
                        ""
                    };
                    self.pill.show_notice(
                        &format!("Listo · Mantené {triggers} para dictar{suffix}"),
                        2600,
                    );
                }
            }
            Err(err) => {
                log_line("ERROR", &format!("Failed loading Whisper model: {err}"));
                self.update_status("error", &format!("Error cargando modelo: {err}"));
                self.pill
                    .show_notice("Error al cargar Whisper local (ver log)", 4000);
            }
        }
    }

    fn handle_start(&self, hands_free: bool, mode: String) {
        if !self.recording.load(Ordering::Relaxed) {
            return;
        }
        self.restore_token.fetch_add(1, Ordering::SeqCst);
        *self.active_mode.lock().unwrap() = mode.clone();

        let rewrite_with_clipboard = self.config.lock().unwrap().backend.rewrite_with_clipboard;
        if mode == "rewrite" && rewrite_with_clipboard {
            *self.rewrite_clipboard.lock().unwrap() = get_clipboard_text();
        } else {
            *self.rewrite_clipboard.lock().unwrap() = None;
        }

        if let Err(err) = self.recorder.start() {
            log_line("ERROR", &format!("Could not start audio recording: {err}"));
            self.recording.store(false, Ordering::SeqCst);
            if let Some(hook) = self.hook.lock().unwrap().as_ref() {
                hook.reset();
            }
            self.pill.show_notice(&format!("Error de micrófono: {err}"), 3200);
            self.set_idle_status();
            return;
        }

        let status = if mode == "rewrite" {
            "Modo IA..."
        } else {
            "Escuchando..."
        };
        self.update_status("listening", status);
        self.pill.show_listening(hands_free, &mode);
        log_line(
            "INFO",
            &format!("Recording started (mode={mode}, hands_free={hands_free})"),
        );
    }

    fn handle_cancel(&self) {
        self.recorder.cancel();
        *self.rewrite_clipboard.lock().unwrap() = None;
        self.pill.hide();
        self.set_idle_status();
        log_line("INFO", "Recording cancelled");
    }

    fn handle_stop(self: &Arc<Self>) {
        let audio = self.recorder.stop();
        let mode = self.active_mode.lock().unwrap().clone();
        let clipboard_ctx = self.rewrite_clipboard.lock().unwrap().take();

        let Some(audio) = audio else {
            self.pill.hide();
            self.set_idle_status();
            log_line("INFO", "Recording discarded (too short or silent)");
            return;
        };

        let target_win = get_foreground_window_info();
        let cfg = self.config.lock().unwrap().clone();
        let (use_gemini, gemini_ready) = {
            let gem = self.gemini.lock().unwrap();
            (self.should_use_gemini(&cfg, &gem), gem.is_configured())
        };

        if mode == "rewrite" && !gemini_ready {
            self.pill
                .show_notice("Modo IA requiere GEMINI_API_KEY en config.toml", 3000);
            self.set_idle_status();
            return;
        }

        let whisper_loaded = self.transcriber.lock().unwrap().is_loaded();
        let status_msg = if use_gemini {
            if mode == "rewrite" {
                "Generando con Gemini...".to_string()
            } else {
                "Transcribiendo...".to_string()
            }
        } else if whisper_loaded {
            "Transcribiendo...".to_string()
        } else {
            format!("Cargando {}...", cfg.whisper.model)
        };

        self.update_status("transcribing", &status_msg);
        self.pill.show_transcribing(&status_msg, &mode);

        let text = match self.process_audio(&audio, &cfg, &mode, use_gemini, clipboard_ctx.as_deref())
        {
            Ok(t) => t,
            Err(err) => {
                log_line("ERROR", &format!("Audio processing failed: {err}"));
                self.pill.show_notice(&short_error(&err), 3200);
                self.set_idle_status();
                return;
            }
        };

        if text.is_empty() {
            self.pill.show_notice("No se detectó voz", 1800);
            self.set_idle_status();
            return;
        }

        self.deliver_text(&cfg, &text, target_win.as_ref());
        self.set_idle_status();
    }

    fn process_audio(
        &self,
        audio: &[f32],
        cfg: &AppConfig,
        mode: &str,
        use_gemini: bool,
        clipboard_ctx: Option<&str>,
    ) -> Result<String, String> {
        let gemini_res = {
            let gem = self.gemini.lock().unwrap();
            if use_gemini && gem.is_configured() {
                Some(gem.process_audio(
                    audio,
                    cfg.audio.sample_rate,
                    &cfg.whisper.language,
                    mode,
                    &cfg.whisper.initial_prompt,
                    clipboard_ctx,
                ))
            } else {
                None
            }
        };

        if let Some(res) = gemini_res {
            match res {
                Ok(text) => return Ok(text),
                Err(err) => {
                    if mode == "dictate" && cfg.backend.fallback_to_whisper {
                        log_line(
                            "WARN",
                            &format!("Gemini API failed ({err}); falling back to local Whisper"),
                        );
                        self.pill
                            .show_transcribing("Fallback a Whisper local...", mode);
                        return self.transcriber.lock().unwrap().transcribe(audio);
                    }
                    return Err(err);
                }
            }
        }

        if mode == "rewrite" {
            return Err("El modo IA requiere Gemini API".to_string());
        }
        self.transcriber.lock().unwrap().transcribe(audio)
    }

    fn deliver_text(self: &Arc<Self>, cfg: &AppConfig, text: &str, target_win: Option<&WindowInfo>) {
        match plan_delivery(cfg, text, target_win) {
            DeliveryPlan::CopyCard { header, text } => {
                log_line(
                    "INFO",
                    &format!(
                        "Terminal {} blocked by config; showing copy card",
                        target_win.map(|w| w.exe_name.as_str()).unwrap_or("unknown")
                    ),
                );
                self.pill.show_copy_card(&text, &header);
            }
            DeliveryPlan::Paste { shortcut, text } => {
                let saved_clipboard = if cfg.restore_clipboard {
                    get_clipboard_text()
                } else {
                    None
                };

                if !set_clipboard_text(&text) {
                    log_line("WARN", "Could not write clipboard; showing copy card");
                    self.pill
                        .show_copy_card(&text, "No se pudo usar el portapapeles");
                    return;
                }

                thread::sleep(Duration::from_millis(50));
                if let Err(err) = send_paste_chord(&shortcut) {
                    log_line("ERROR", &format!("SendInput paste failed: {err}"));
                    self.pill
                        .show_copy_card(&text, "Copiado · Pegá con Ctrl+V");
                    return;
                }

                self.pill.hide();
                log_line(
                    "INFO",
                    &format!(
                        "Pasted {} chars into {} via {shortcut}",
                        text.chars().count(),
                        target_win.map(|w| w.exe_name.as_str()).unwrap_or("unknown")
                    ),
                );

                if cfg.restore_clipboard {
                    if let Some(saved) = saved_clipboard {
                        self.schedule_clipboard_restore(saved, cfg.restore_delay);
                    }
                }
            }
        }
    }

    fn schedule_clipboard_restore(self: &Arc<Self>, saved_text: String, delay_secs: f64) {
        let token = self.restore_token.fetch_add(1, Ordering::SeqCst) + 1;
        let state_ref = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs_f64(delay_secs.max(0.05)));
            if state_ref.restore_token.load(Ordering::SeqCst) == token
                && !state_ref.recording.load(Ordering::Relaxed)
            {
                set_clipboard_text(&saved_text);
                log_line("INFO", "Restored previous clipboard text");
            }
        });
    }

    fn toggle_enabled(&self) {
        let prev = self.enabled.load(Ordering::SeqCst);
        let next = !prev;
        self.enabled.store(next, Ordering::SeqCst);
        if let Some(hook) = self.hook.lock().unwrap().as_ref() {
            hook.set_enabled(next);
        }
        if next {
            self.set_idle_status();
        } else {
            self.recording.store(false, Ordering::SeqCst);
            self.update_status("paused", "Pausado");
            self.pill.hide();
        }
        self.sync_tray_checks();
    }

    fn set_language(&self, lang: String) {
        self.config.lock().unwrap().whisper.language = lang.clone();
        self.transcriber.lock().unwrap().set_language(&lang);
        self.pill.show_notice(&format!("Idioma: {lang}"), 1600);
        self.set_idle_status();
        self.sync_tray_checks();
    }

    fn set_provider(&self, provider: String) {
        self.config.lock().unwrap().backend.provider = provider.clone();
        let gemini_ok = self.gemini.lock().unwrap().is_configured();
        let whisper_loaded = self.transcriber.lock().unwrap().is_loaded();

        if provider == "gemini" && !gemini_ok {
            self.pill
                .show_notice("Falta GEMINI_API_KEY en config.toml", 2600);
        } else if provider == "whisper" && !whisper_loaded {
            let _ = self.job_tx.send(WorkerJob::PreloadWhisper);
            self.pill.show_notice("Cargando Whisper local...", 2000);
        } else {
            self.pill
                .show_notice(&format!("Motor: {}", self.active_backend_label()), 1800);
        }
        self.set_idle_status();
        self.sync_tray_checks();
    }

    fn reload_config(&self) {
        let new_cfg = match load_config(Some(&self.config_path)) {
            Ok(c) => c,
            Err(err) => {
                log_line("ERROR", &format!("Failed to reload config: {err}"));
                self.pill
                    .show_notice(&format!("Error en config.toml: {err}"), 3200);
                return;
            }
        };

        if let Some(hook) = self.hook.lock().unwrap().as_ref() {
            hook.update_triggers(
                new_cfg.triggers.clone(),
                new_cfg.trigger_modes.clone(),
                new_cfg.hands_free_limit,
            );
        }
        *self.gemini.lock().unwrap() = GeminiTranscriber::new(new_cfg.gemini.clone());
        *self.transcriber.lock().unwrap() = WhisperTranscriber::new(new_cfg.whisper.clone());
        *self.config.lock().unwrap() = new_cfg.clone();

        let use_gem = {
            let gem = self.gemini.lock().unwrap();
            self.should_use_gemini(&new_cfg, &gem)
        };
        self.set_idle_status();
        self.sync_tray_checks();
        self.pill.show_notice(
            &format!("Config recargada · {}", self.active_backend_label()),
            2200,
        );
        if !use_gem {
            let _ = self.job_tx.send(WorkerJob::PreloadWhisper);
        }
    }
}

fn enable_dpi_awareness() {
    unsafe {
        if SetProcessDpiAwareness(PROCESS_SYSTEM_DPI_AWARE) != 0 {
            let _ = SetProcessDPIAware();
        }
    }
}

pub fn run(explicit_cfg: Option<&Path>) -> Result<(), String> {
    enable_dpi_awareness();
    let cfg_path = resolve_config_path(explicit_cfg);
    let log_path = default_log_path();
    init_logging(&log_path);

    let cfg = load_config(Some(&cfg_path))?;
    log_line(
        "INFO",
        &format!("Starting quick-write-windows (config={})", cfg_path.display()),
    );

    let (ui_tx, ui_rx): (Sender<UiUpdate>, Receiver<UiUpdate>) = mpsc::channel();
    let (menu_tx, menu_rx): (Sender<MenuEvent>, Receiver<MenuEvent>) = mpsc::channel();
    let (job_tx, job_rx): (Sender<WorkerJob>, Receiver<WorkerJob>) = mpsc::channel();

    let tray = TrayController::new(&cfg.backend.provider, &cfg.whisper.language)?;
    let job_tx_for_ui = job_tx.clone();
    let cfg_path_for_ui = cfg_path.clone();
    let log_path_for_ui = log_path.clone();
    let pill_slot: Arc<Mutex<Option<PillHandle>>> = Arc::new(Mutex::new(None));
    let pill_slot_for_ui = Arc::clone(&pill_slot);

    let pill = create_pill(move || {
        while let Ok(upd) = ui_rx.try_recv() {
            match upd {
                UiUpdate::TrayState {
                    state,
                    tooltip,
                    status_text,
                } => tray.set_state(&state, Some(&tooltip), Some(&status_text)),
                UiUpdate::SyncChecks {
                    enabled,
                    provider,
                    language,
                } => tray.sync_checks(enabled, &provider, &language),
            }
        }
        while let Ok(ev) = menu_rx.try_recv() {
            if let Some(action) = tray.lookup_action(ev.id()) {
                match action {
                    TrayAction::ToggleEnabled => {
                        let _ = job_tx_for_ui.send(WorkerJob::ToggleEnabled);
                    }
                    TrayAction::SetProvider(p) => {
                        let _ = job_tx_for_ui.send(WorkerJob::SetProvider(p));
                    }
                    TrayAction::SetLanguage(l) => {
                        let _ = job_tx_for_ui.send(WorkerJob::SetLanguage(l));
                    }
                    TrayAction::OpenConfig => {
                        if let Ok(p) = ensure_config_file(Some(&cfg_path_for_ui)) {
                            open_with_shell(&p);
                        }
                    }
                    TrayAction::ReloadConfig => {
                        let _ = job_tx_for_ui.send(WorkerJob::ReloadConfig);
                    }
                    TrayAction::OpenLog => {
                        if log_path_for_ui.exists() {
                            open_with_shell(&log_path_for_ui);
                        }
                    }
                    TrayAction::Quit => {
                        let _ = job_tx_for_ui.send(WorkerJob::Quit);
                        if let Some(p) = pill_slot_for_ui.lock().unwrap().as_ref() {
                            p.shutdown();
                        }
                    }
                }
            }
        }
    })?;
    *pill_slot.lock().unwrap() = Some(pill.clone());

    let pill_for_level = pill.clone();
    let recorder = AudioRecorder::new(
        cfg.audio.sample_rate,
        cfg.audio.min_duration,
        cfg.audio.device.clone(),
        Some(Arc::new(move |lvl| pill_for_level.update_level(lvl))),
    );

    let state = Arc::new(AppState {
        config: Mutex::new(cfg.clone()),
        config_path: cfg_path.clone(),
        enabled: AtomicBool::new(true),
        recording: AtomicBool::new(false),
        active_mode: Mutex::new("dictate".to_string()),
        rewrite_clipboard: Mutex::new(None),
        restore_token: AtomicU64::new(0),
        pill: pill.clone(),
        recorder,
        gemini: Mutex::new(GeminiTranscriber::new(cfg.gemini.clone())),
        transcriber: Mutex::new(WhisperTranscriber::new(cfg.whisper.clone())),
        hook: Mutex::new(None),
        ui_tx,
        job_tx: job_tx.clone(),
    });

    // Install keyboard hook.
    let state_for_hook = Arc::clone(&state);
    let hook = KeyboardHookController::start(
        cfg.triggers.clone(),
        cfg.trigger_modes.clone(),
        cfg.hands_free_limit,
        move |ev| match ev {
            HookEvent::TriggerPressed { name, .. } => {
                log_line("INFO", &format!("Trigger pressed: {name}"));
            }
            HookEvent::Start { hands_free, mode } => {
                state_for_hook.recording.store(true, Ordering::SeqCst);
                let _ = state_for_hook
                    .job_tx
                    .send(WorkerJob::Start { hands_free, mode });
            }
            HookEvent::Stop => {
                state_for_hook.recording.store(false, Ordering::SeqCst);
                let _ = state_for_hook.job_tx.send(WorkerJob::Stop);
            }
            HookEvent::Cancel => {
                state_for_hook.recording.store(false, Ordering::SeqCst);
                let _ = state_for_hook.job_tx.send(WorkerJob::Cancel);
            }
        },
    )?;
    *state.hook.lock().unwrap() = Some(hook);
    let trigger_names = cfg
        .triggers
        .keys()
        .map(|&vk| vk_name(vk))
        .collect::<Vec<_>>()
        .join(", ");
    log_line("INFO", &format!("Hook active on triggers: {trigger_names}"));

    // Wake the main thread immediately whenever a tray menu item is clicked.
    let pill_for_menu = pill.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
        let _ = menu_tx.send(ev);
        pill_for_menu.wake_ui();
    })));

    // Spawn worker loop.
    let state_for_worker = Arc::clone(&state);
    let worker_handle = thread::Builder::new()
        .name("QuickWriteWorker".to_string())
        .spawn(move || {
            for job in job_rx {
                match job {
                    WorkerJob::InitBackend => state_for_worker.init_backend(),
                    WorkerJob::Start { hands_free, mode } => {
                        state_for_worker.handle_start(hands_free, mode)
                    }
                    WorkerJob::Stop => state_for_worker.handle_stop(),
                    WorkerJob::Cancel => state_for_worker.handle_cancel(),
                    WorkerJob::ToggleEnabled => state_for_worker.toggle_enabled(),
                    WorkerJob::SetLanguage(l) => state_for_worker.set_language(l),
                    WorkerJob::SetProvider(p) => state_for_worker.set_provider(p),
                    WorkerJob::ReloadConfig => state_for_worker.reload_config(),
                    WorkerJob::PreloadWhisper => state_for_worker.preload_whisper(None),
                    WorkerJob::Quit => break,
                }
            }
        })
        .map_err(|e| format!("Failed spawning worker thread: {e}"))?;

    let _ = job_tx.send(WorkerJob::InitBackend);

    // Run native Win32 message loop on main thread for tray + floating pill.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    MenuEvent::set_event_handler(None);
    let _ = job_tx.send(WorkerJob::Quit);
    if let Some(mut h) = state.hook.lock().unwrap().take() {
        h.stop();
    }
    state.recorder.cancel();
    let _ = worker_handle.join();
    destroy_pill();
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryPlan {
    CopyCard { header: String, text: String },
    Paste { shortcut: String, text: String },
}

pub fn plan_delivery(
    cfg: &AppConfig,
    text: &str,
    target_win: Option<&WindowInfo>,
) -> DeliveryPlan {
    if let Some(win) = target_win {
        if win.is_terminal && !cfg.dictate_in_terminals {
            return DeliveryPlan::CopyCard {
                header: format!("Terminal ({}) bloqueada", win.exe_name),
                text: text.to_string(),
            };
        }
    }
    let shortcut = if target_win.is_some_and(|w| w.is_terminal) {
        cfg.terminal_paste.clone()
    } else {
        "ctrl+v".to_string()
    };
    DeliveryPlan::Paste {
        shortcut,
        text: text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_delivery_blocks_terminal_when_disabled() {
        let cfg = AppConfig {
            dictate_in_terminals: false,
            ..Default::default()
        };
        let term = WindowInfo {
            hwnd: 1,
            pid: 100,
            exe_name: "windowsterminal.exe".to_string(),
            class_name: "CASCADIA_HOSTING_WINDOW_CLASS".to_string(),
            title: "PowerShell".to_string(),
            is_terminal: true,
        };
        assert_eq!(
            plan_delivery(&cfg, "hola mundo", Some(&term)),
            DeliveryPlan::CopyCard {
                header: "Terminal (windowsterminal.exe) bloqueada".to_string(),
                text: "hola mundo".to_string(),
            }
        );
    }

    #[test]
    fn plan_delivery_uses_terminal_paste_when_enabled() {
        let cfg = AppConfig {
            dictate_in_terminals: true,
            terminal_paste: "ctrl+shift+v".to_string(),
            ..Default::default()
        };
        let term = WindowInfo {
            hwnd: 1,
            pid: 100,
            exe_name: "windowsterminal.exe".to_string(),
            class_name: "CASCADIA_HOSTING_WINDOW_CLASS".to_string(),
            title: "PowerShell".to_string(),
            is_terminal: true,
        };
        assert_eq!(
            plan_delivery(&cfg, "git status", Some(&term)),
            DeliveryPlan::Paste {
                shortcut: "ctrl+shift+v".to_string(),
                text: "git status".to_string(),
            }
        );
    }

    #[test]
    fn plan_delivery_uses_ctrl_v_in_normal_apps() {
        let cfg = AppConfig::default();
        let win = WindowInfo {
            hwnd: 2,
            pid: 200,
            exe_name: "antigravity.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            title: "Antigravity".to_string(),
            is_terminal: false,
        };
        assert_eq!(
            plan_delivery(&cfg, "implementar tests", Some(&win)),
            DeliveryPlan::Paste {
                shortcut: "ctrl+v".to_string(),
                text: "implementar tests".to_string(),
            }
        );
    }
}
