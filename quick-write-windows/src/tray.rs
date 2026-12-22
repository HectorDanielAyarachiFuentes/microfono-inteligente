//! System tray icon and interactive context menu using `tray-icon`.

use std::collections::HashMap;
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};
use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Debug, Clone)]
pub enum TrayAction {
    ToggleEnabled,
    SetProvider(String),
    SetLanguage(String),
    OpenConfig,
    ReloadConfig,
    OpenLog,
    Quit,
}

pub struct TrayController {
    tray: TrayIcon,
    icons: HashMap<&'static str, Icon>,
    status_item: MenuItem,
    toggle_item: MenuItem,
    provider_items: Vec<(&'static str, CheckMenuItem)>,
    lang_items: Vec<(&'static str, CheckMenuItem)>,
    actions: HashMap<MenuId, TrayAction>,
}

impl TrayController {
    pub fn new(initial_provider: &str, initial_language: &str) -> Result<Self, String> {
        let icons = build_state_icons()?;

        let status_item = MenuItem::new("Iniciando...", false, None);
        let toggle_item = MenuItem::new("Pausar dictado", true, None);

        let prov_auto = CheckMenuItem::new(
            "Automático (Gemini si hay key)",
            true,
            initial_provider == "auto",
            None,
        );
        let prov_gemini = CheckMenuItem::new("Gemini API", true, initial_provider == "gemini", None);
        let prov_whisper =
            CheckMenuItem::new("Whisper local", true, initial_provider == "whisper", None);
        let motor_menu = Submenu::with_items(
            "Motor",
            true,
            &[&prov_auto, &prov_gemini, &prov_whisper],
        )
        .map_err(|e| format!("Failed creating Motor submenu: {e}"))?;

        let lang_es = CheckMenuItem::new("Español", true, initial_language == "es", None);
        let lang_en = CheckMenuItem::new("English", true, initial_language == "en", None);
        let lang_pt = CheckMenuItem::new("Português", true, initial_language == "pt", None);
        let lang_auto = CheckMenuItem::new("Automático", true, initial_language == "auto", None);
        let lang_menu = Submenu::with_items(
            "Idioma",
            true,
            &[&lang_es, &lang_en, &lang_pt, &lang_auto],
        )
        .map_err(|e| format!("Failed creating Idioma submenu: {e}"))?;

        let open_cfg_item = MenuItem::new("Abrir config.toml", true, None);
        let reload_cfg_item = MenuItem::new("Recargar config.toml", true, None);
        let open_log_item = MenuItem::new("Abrir log", true, None);
        let quit_item = MenuItem::new("Salir", true, None);

        let menu = Menu::new();
        menu.append_items(&[
            &status_item,
            &PredefinedMenuItem::separator(),
            &toggle_item,
            &motor_menu,
            &lang_menu,
            &open_cfg_item,
            &reload_cfg_item,
            &open_log_item,
            &PredefinedMenuItem::separator(),
            &quit_item,
        ])
        .map_err(|e| format!("Failed building tray menu: {e}"))?;

        let mut actions = HashMap::new();
        actions.insert(toggle_item.id().clone(), TrayAction::ToggleEnabled);
        actions.insert(
            prov_auto.id().clone(),
            TrayAction::SetProvider("auto".to_string()),
        );
        actions.insert(
            prov_gemini.id().clone(),
            TrayAction::SetProvider("gemini".to_string()),
        );
        actions.insert(
            prov_whisper.id().clone(),
            TrayAction::SetProvider("whisper".to_string()),
        );
        actions.insert(lang_es.id().clone(), TrayAction::SetLanguage("es".to_string()));
        actions.insert(lang_en.id().clone(), TrayAction::SetLanguage("en".to_string()));
        actions.insert(lang_pt.id().clone(), TrayAction::SetLanguage("pt".to_string()));
        actions.insert(
            lang_auto.id().clone(),
            TrayAction::SetLanguage("auto".to_string()),
        );
        actions.insert(open_cfg_item.id().clone(), TrayAction::OpenConfig);
        actions.insert(reload_cfg_item.id().clone(), TrayAction::ReloadConfig);
        actions.insert(open_log_item.id().clone(), TrayAction::OpenLog);
        actions.insert(quit_item.id().clone(), TrayAction::Quit);

        let loading_icon = icons["loading"].clone();
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Quick Write Windows")
            .with_icon(loading_icon)
            .build()
            .map_err(|e| format!("Failed creating tray icon: {e}"))?;

        Ok(Self {
            tray,
            icons,
            status_item,
            toggle_item,
            provider_items: vec![
                ("auto", prov_auto),
                ("gemini", prov_gemini),
                ("whisper", prov_whisper),
            ],
            lang_items: vec![
                ("es", lang_es),
                ("en", lang_en),
                ("pt", lang_pt),
                ("auto", lang_auto),
            ],
            actions,
        })
    }

    pub fn lookup_action(&self, id: &MenuId) -> Option<TrayAction> {
        self.actions.get(id).cloned()
    }

    pub fn set_state(&self, state: &str, tooltip: Option<&str>, status_text: Option<&str>) {
        if let Some(icon) = self.icons.get(state).or_else(|| self.icons.get("ready")) {
            let _ = self.tray.set_icon(Some(icon.clone()));
        }
        if let Some(tip) = tooltip {
            let clipped: String = tip.chars().take(120).collect();
            let _ = self.tray.set_tooltip(Some(clipped));
        }
        if let Some(st) = status_text {
            self.status_item.set_text(st);
        }
    }

    pub fn sync_checks(&self, enabled: bool, provider: &str, language: &str) {
        self.toggle_item.set_text(if enabled {
            "Pausar dictado"
        } else {
            "Reanudar dictado"
        });
        for (code, item) in &self.provider_items {
            item.set_checked(*code == provider);
        }
        for (code, item) in &self.lang_items {
            item.set_checked(*code == language);
        }
    }
}

fn build_state_icons() -> Result<HashMap<&'static str, Icon>, String> {
    let palette: [(&'static str, (u8, u8, u8)); 6] = [
        ("loading", (0xF5, 0x9E, 0x0B)),
        ("ready", (0x10, 0xB9, 0x81)),
        ("listening", (0xEF, 0x44, 0x44)),
        ("transcribing", (0x3B, 0x82, 0xF6)),
        ("paused", (0x71, 0x71, 0x7A)),
        ("error", (0xDC, 0x26, 0x26)),
    ];
    let mut map = HashMap::new();
    for (name, (r, g, b)) in palette {
        let rgba = render_mic_icon_rgba(r, g, b);
        let icon = Icon::from_rgba(rgba, 64, 64)
            .map_err(|e| format!("Failed creating tray icon {name}: {e}"))?;
        map.insert(name, icon);
    }
    Ok(map)
}

fn render_mic_icon_rgba(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut pm = Pixmap::new(64, 64).unwrap();
    let accent = Color::from_rgba8(r, g, b, 255);
    let bg = Color::from_rgba8(0x18, 0x18, 0x1B, 255);

    // Outer circle + ring.
    if let Some(circle) = PathBuilder::from_circle(32.0, 32.0, 27.0) {
        let mut p = Paint::default();
        p.set_color(bg);
        p.anti_alias = true;
        pm.fill_path(&circle, &p, FillRule::Winding, Transform::identity(), None);

        let mut sp = Paint::default();
        sp.set_color(accent);
        sp.anti_alias = true;
        let stroke = Stroke {
            width: 5.0,
            ..Stroke::default()
        };
        pm.stroke_path(&circle, &sp, &stroke, Transform::identity(), None);
    }

    // Microphone capsule (x: 25..39, y: 16..36, r=7).
    let mut cap = PathBuilder::new();
    cap.push_rect(tiny_skia::Rect::from_xywh(25.0, 23.0, 14.0, 6.0).unwrap());
    if let Some(top) = PathBuilder::from_circle(32.0, 23.0, 7.0) {
        let mut p = Paint::default();
        p.set_color(accent);
        p.anti_alias = true;
        pm.fill_path(&top, &p, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(bot) = PathBuilder::from_circle(32.0, 29.0, 7.0) {
        let mut p = Paint::default();
        p.set_color(accent);
        p.anti_alias = true;
        pm.fill_path(&bot, &p, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(rect) = cap.finish() {
        let mut p = Paint::default();
        p.set_color(accent);
        p.anti_alias = true;
        pm.fill_path(&rect, &p, FillRule::Winding, Transform::identity(), None);
    }

    // U-shaped cradle + stand.
    let mut arc = PathBuilder::new();
    arc.move_to(20.0, 28.0);
    arc.line_to(20.0, 32.0);
    arc.cubic_to(20.0, 40.0, 44.0, 40.0, 44.0, 32.0);
    arc.line_to(44.0, 28.0);
    if let Some(path) = arc.finish() {
        let mut p = Paint::default();
        p.set_color(accent);
        p.anti_alias = true;
        let stroke = Stroke {
            width: 3.0,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pm.stroke_path(&path, &p, &stroke, Transform::identity(), None);
    }

    let mut stand = PathBuilder::new();
    stand.move_to(32.0, 39.0);
    stand.line_to(32.0, 49.0);
    stand.move_to(25.0, 49.0);
    stand.line_to(39.0, 49.0);
    if let Some(path) = stand.finish() {
        let mut p = Paint::default();
        p.set_color(accent);
        p.anti_alias = true;
        let stroke = Stroke {
            width: 3.0,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pm.stroke_path(&path, &p, &stroke, Transform::identity(), None);
    }

    pm.take()
}
