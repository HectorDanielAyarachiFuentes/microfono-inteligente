//! Configuration loading, validation, and key mappings for `quick-write-windows`.

use serde::Deserialize;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const VALID_TERMINAL_PASTES: &[&str] = &["ctrl+shift+v", "ctrl+v", "shift+insert"];
pub const VALID_MODES: &[&str] = &["dictate", "rewrite"];
pub const VALID_PROVIDERS: &[&str] = &["auto", "gemini", "whisper"];
pub const VALID_THINKING_LEVELS: &[&str] = &["minimal", "low", "medium", "high"];

/// Look up Win32 virtual-key code by config key name.
pub fn key_vk(name: &str) -> Option<u32> {
    match name {
        "left-ctrl" => Some(0xA2),
        "right-ctrl" => Some(0xA3),
        "left-shift" => Some(0xA0),
        "right-shift" => Some(0xA1),
        "left-alt" => Some(0xA4),
        "right-alt" => Some(0xA5),
        "left-super" | "left-win" => Some(0x5B),
        "right-super" | "right-win" => Some(0x5C),
        "caps-lock" => Some(0x14),
        "menu" => Some(0x5D),
        "insert" => Some(0x2D),
        "pause" => Some(0x13),
        "scroll-lock" => Some(0x91),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        _ => None,
    }
}

/// Human-readable name for a Win32 virtual-key code.
pub fn vk_name(vk: u32) -> String {
    let s = match vk {
        0xA2 => "left-ctrl",
        0xA3 => "right-ctrl",
        0xA0 => "left-shift",
        0xA1 => "right-shift",
        0xA4 => "left-alt",
        0xA5 => "right-alt",
        0x5B => "left-super",
        0x5C => "right-super",
        0x14 => "caps-lock",
        0x5D => "menu",
        0x2D => "insert",
        0x13 => "pause",
        0x91 => "scroll-lock",
        0x70 => "f1",
        0x71 => "f2",
        0x72 => "f3",
        0x73 => "f4",
        0x74 => "f5",
        0x75 => "f6",
        0x76 => "f7",
        0x77 => "f8",
        0x78 => "f9",
        0x79 => "f10",
        0x7A => "f11",
        0x7B => "f12",
        _ => return format!("0x{vk:02x}"),
    };
    s.to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackendConfig {
    pub provider: String,
    pub fallback_to_whisper: bool,
    pub rewrite_with_clipboard: bool,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            fallback_to_whisper: true,
            rewrite_with_clipboard: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeminiConfig {
    pub api_key: String,
    pub model: String,
    pub fallback_models: Vec<String>,
    pub thinking_level: String,
    pub timeout_secs: f64,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            model: "gemini-helium".to_string(),
            fallback_models: vec![
                "gemini-3.5-flash-lite".to_string(),
                "gemini-3.1-flash-lite".to_string(),
            ],
            thinking_level: "minimal".to_string(),
            timeout_secs: 15.0,
        }
    }
}

impl GeminiConfig {
    /// Return explicit config `api_key` or `GEMINI_API_KEY` from the environment.
    pub fn effective_api_key(&self) -> String {
        let explicit = self.api_key.trim();
        if !explicit.is_empty() {
            return explicit.to_string();
        }
        env::var("GEMINI_API_KEY")
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhisperConfig {
    pub model: String,
    pub language: String,
    pub device: String,
    pub compute_type: String,
    pub beam_size: usize,
    pub initial_prompt: String,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self {
            model: "small".to_string(),
            language: "es".to_string(),
            device: "auto".to_string(),
            compute_type: "auto".to_string(),
            beam_size: 5,
            initial_prompt: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioConfig {
    pub device: String,
    pub sample_rate: u32,
    pub min_duration: f64,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            device: String::new(),
            sample_rate: 16000,
            min_duration: 0.25,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub triggers: HashMap<u32, f64>,
    pub trigger_modes: HashMap<u32, String>,
    pub dictate_in_terminals: bool,
    pub terminal_paste: String,
    pub restore_clipboard: bool,
    pub restore_delay: f64,
    pub hands_free_limit: f64,
    pub backend: BackendConfig,
    pub gemini: GeminiConfig,
    pub whisper: WhisperConfig,
    pub audio: AudioConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut triggers = HashMap::new();
        triggers.insert(0xA1, 0.25);
        let mut trigger_modes = HashMap::new();
        trigger_modes.insert(0xA1, "dictate".to_string());
        Self {
            triggers,
            trigger_modes,
            dictate_in_terminals: false,
            terminal_paste: "ctrl+shift+v".to_string(),
            restore_clipboard: true,
            restore_delay: 1.5,
            hands_free_limit: 115.0,
            backend: BackendConfig::default(),
            gemini: GeminiConfig::default(),
            whisper: WhisperConfig::default(),
            audio: AudioConfig::default(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    trigger: Option<Vec<RawTrigger>>,
    dictate_in_terminals: Option<bool>,
    terminal_paste: Option<String>,
    restore_clipboard: Option<bool>,
    restore_delay: Option<f64>,
    hands_free_limit: Option<f64>,
    backend: Option<RawBackend>,
    gemini: Option<RawGemini>,
    whisper: Option<RawWhisper>,
    audio: Option<RawAudio>,
}

#[derive(Debug, Deserialize)]
struct RawTrigger {
    hold: Option<String>,
    delay: Option<f64>,
    mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawBackend {
    provider: Option<String>,
    fallback_to_whisper: Option<bool>,
    rewrite_with_clipboard: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct RawGemini {
    api_key: Option<String>,
    model: Option<String>,
    fallback_models: Option<Vec<String>>,
    thinking_level: Option<String>,
    timeout: Option<f64>,
}

#[derive(Debug, Deserialize, Default)]
struct RawWhisper {
    model: Option<String>,
    language: Option<String>,
    device: Option<String>,
    compute_type: Option<String>,
    beam_size: Option<i64>,
    initial_prompt: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawAudio {
    device: Option<String>,
    sample_rate: Option<u32>,
    min_duration: Option<f64>,
}

pub fn project_root() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("config.toml").is_file() || dir.join("config.example.toml").is_file() {
                return dir.to_path_buf();
            }
            // Also support running from target/debug or target/release inside workspace.
            if let Some(up2) = dir.parent().and_then(|p| p.parent()) {
                let qww = up2.join("quick-write-windows");
                if qww.join("config.toml").is_file() || qww.join("config.example.toml").is_file() {
                    return qww;
                }
                if up2.join("config.toml").is_file() || up2.join("config.example.toml").is_file() {
                    return up2.to_path_buf();
                }
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn default_config_paths() -> Vec<PathBuf> {
    let mut candidates = vec![project_root().join("config.toml")];
    if let Ok(appdata) = env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            candidates.push(PathBuf::from(appdata).join("quick-write").join("config.toml"));
        }
    }
    candidates
}

pub fn resolve_config_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    let candidates = default_config_paths();
    for c in &candidates {
        if c.is_file() {
            return c.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_else(|| PathBuf::from("config.toml"))
}

pub fn ensure_config_file(path: Option<&Path>) -> Result<PathBuf, String> {
    let target = resolve_config_path(path);
    if !target.exists() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
        }
        let example = project_root().join("config.example.toml");
        if example.is_file() {
            fs::copy(&example, &target).map_err(|e| format!("copy config.example.toml failed: {e}"))?;
        } else {
            fs::write(&target, "").map_err(|e| format!("create empty config.toml failed: {e}"))?;
        }
    }
    Ok(target)
}

pub fn load_config(path: Option<&Path>) -> Result<AppConfig, String> {
    let resolved = resolve_config_path(path);
    if !resolved.is_file() {
        return Ok(AppConfig::default());
    }
    let text = fs::read_to_string(&resolved)
        .map_err(|e| format!("{}: failed to read config: {e}", resolved.display()))?;
    parse_config_str(&text, &resolved.display().to_string())
}

pub fn parse_config_str(text: &str, source_label: &str) -> Result<AppConfig, String> {
    let raw: RawConfig =
        toml::from_str(text).map_err(|e| format!("{source_label}: invalid TOML: {e}"))?;

    let mut triggers = HashMap::new();
    let mut trigger_modes = HashMap::new();
    let raw_triggers = match raw.trigger {
        Some(list) if !list.is_empty() => list,
        _ => vec![RawTrigger {
            hold: Some("right-shift".to_string()),
            delay: Some(0.25),
            mode: Some("dictate".to_string()),
        }],
    };

    for entry in raw_triggers {
        let hold = entry.hold.unwrap_or_default().trim().to_lowercase();
        let vk = key_vk(&hold)
            .ok_or_else(|| format!("{source_label}: unknown trigger key {hold:?}"))?;
        let delay = entry.delay.unwrap_or(0.25);
        if delay < 0.0 {
            return Err(format!(
                "{source_label}: trigger delay must be >= 0 (got {delay})"
            ));
        }
        let mode = entry
            .mode
            .unwrap_or_else(|| "dictate".to_string())
            .trim()
            .to_lowercase();
        if !VALID_MODES.contains(&mode.as_str()) {
            return Err(format!(
                "{source_label}: trigger mode must be one of {VALID_MODES:?}, got {mode:?}"
            ));
        }
        triggers.insert(vk, delay);
        trigger_modes.insert(vk, mode);
    }

    let terminal_paste = raw
        .terminal_paste
        .unwrap_or_else(|| "ctrl+shift+v".to_string())
        .trim()
        .to_lowercase();
    if !VALID_TERMINAL_PASTES.contains(&terminal_paste.as_str()) {
        return Err(format!(
            "{source_label}: terminal_paste must be one of {VALID_TERMINAL_PASTES:?}, got {terminal_paste:?}"
        ));
    }

    let restore_delay = raw.restore_delay.unwrap_or(1.5);
    if restore_delay < 0.0 {
        return Err(format!("{source_label}: restore_delay must be >= 0"));
    }

    let hands_free_limit = raw.hands_free_limit.unwrap_or(115.0);
    if hands_free_limit <= 0.0 {
        return Err(format!("{source_label}: hands_free_limit must be > 0"));
    }

    let b_raw = raw.backend.unwrap_or_default();
    let provider = {
        let p = b_raw
            .provider
            .unwrap_or_else(|| "auto".to_string())
            .trim()
            .to_lowercase();
        if p.is_empty() {
            "auto".to_string()
        } else {
            p
        }
    };
    if !VALID_PROVIDERS.contains(&provider.as_str()) {
        return Err(format!(
            "{source_label}: backend.provider must be one of {VALID_PROVIDERS:?}, got {provider:?}"
        ));
    }
    let backend = BackendConfig {
        provider,
        fallback_to_whisper: b_raw.fallback_to_whisper.unwrap_or(true),
        rewrite_with_clipboard: b_raw.rewrite_with_clipboard.unwrap_or(false),
    };

    let g_raw = raw.gemini.unwrap_or_default();
    let thinking = {
        let t = g_raw
            .thinking_level
            .unwrap_or_else(|| "minimal".to_string())
            .trim()
            .to_lowercase();
        if t.is_empty() {
            "minimal".to_string()
        } else {
            t
        }
    };
    if !VALID_THINKING_LEVELS.contains(&thinking.as_str()) {
        return Err(format!(
            "{source_label}: gemini.thinking_level must be one of {VALID_THINKING_LEVELS:?}, got {thinking:?}"
        ));
    }
    let fallback_models = match g_raw.fallback_models {
        Some(list) => list
            .into_iter()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect(),
        None => vec![
            "gemini-3.5-flash-lite".to_string(),
            "gemini-3.1-flash-lite".to_string(),
        ],
    };
    let model = {
        let m = g_raw
            .model
            .unwrap_or_else(|| "gemini-helium".to_string())
            .trim()
            .to_string();
        if m.is_empty() {
            "gemini-helium".to_string()
        } else {
            m
        }
    };
    let gemini = GeminiConfig {
        api_key: g_raw.api_key.unwrap_or_default().trim().to_string(),
        model,
        fallback_models,
        thinking_level: thinking,
        timeout_secs: g_raw.timeout.unwrap_or(15.0).max(2.0),
    };

    let w_raw = raw.whisper.unwrap_or_default();
    let whisper = WhisperConfig {
        model: w_raw
            .model
            .unwrap_or_else(|| "small".to_string())
            .trim()
            .to_string(),
        language: {
            let l = w_raw
                .language
                .unwrap_or_else(|| "es".to_string())
                .trim()
                .to_lowercase();
            if l.is_empty() {
                "es".to_string()
            } else {
                l
            }
        },
        device: {
            let d = w_raw
                .device
                .unwrap_or_else(|| "auto".to_string())
                .trim()
                .to_lowercase();
            if d.is_empty() {
                "auto".to_string()
            } else {
                d
            }
        },
        compute_type: {
            let c = w_raw
                .compute_type
                .unwrap_or_else(|| "auto".to_string())
                .trim()
                .to_lowercase();
            if c.is_empty() {
                "auto".to_string()
            } else {
                c
            }
        },
        beam_size: w_raw.beam_size.unwrap_or(5).max(1) as usize,
        initial_prompt: w_raw.initial_prompt.unwrap_or_default(),
    };

    let a_raw = raw.audio.unwrap_or_default();
    let audio = AudioConfig {
        device: a_raw.device.unwrap_or_default().trim().to_string(),
        sample_rate: a_raw.sample_rate.unwrap_or(16000).max(8000),
        min_duration: a_raw.min_duration.unwrap_or(0.25).max(0.05),
    };

    Ok(AppConfig {
        triggers,
        trigger_modes,
        dictate_in_terminals: raw.dictate_in_terminals.unwrap_or(false),
        terminal_paste,
        restore_clipboard: raw.restore_clipboard.unwrap_or(true),
        restore_delay,
        hands_free_limit,
        backend,
        gemini,
        whisper,
        audio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_when_missing() {
        let missing = PathBuf::from("__nonexistent_config_qw__.toml");
        let cfg = load_config(Some(&missing)).unwrap();
        assert_eq!(cfg.triggers.get(&0xA1), Some(&0.25));
        assert_eq!(cfg.trigger_modes.get(&0xA1).map(String::as_str), Some("dictate"));
        assert!(!cfg.dictate_in_terminals);
        assert_eq!(cfg.terminal_paste, "ctrl+shift+v");
        assert!(cfg.restore_clipboard);
        assert_eq!(cfg.backend.provider, "auto");
        assert_eq!(cfg.gemini.model, "gemini-helium");
        assert_eq!(cfg.whisper.model, "small");
    }

    #[test]
    fn parses_multiple_triggers_and_sections() {
        let toml = r#"
dictate_in_terminals = true
terminal_paste = "ctrl+v"
restore_clipboard = false
restore_delay = 2.0
hands_free_limit = 60

[[trigger]]
hold = "f9"
delay = 0.0

[[trigger]]
hold = "right-ctrl"
delay = 0.2
mode = "rewrite"

[backend]
provider = "gemini"
fallback_to_whisper = false
rewrite_with_clipboard = false

[gemini]
api_key = "test-key"
model = "gemini-3.8-flash"
thinking_level = "low"
timeout = 15.0
"#;
        let cfg = parse_config_str(toml, "test").unwrap();
        assert!(cfg.dictate_in_terminals);
        assert_eq!(cfg.terminal_paste, "ctrl+v");
        assert!(!cfg.restore_clipboard);
        assert_eq!(cfg.restore_delay, 2.0);
        assert_eq!(cfg.hands_free_limit, 60.0);
        assert_eq!(cfg.triggers.get(&key_vk("f9").unwrap()), Some(&0.0));
        assert_eq!(cfg.triggers.get(&key_vk("right-ctrl").unwrap()), Some(&0.2));
        assert_eq!(
            cfg.trigger_modes.get(&key_vk("right-ctrl").unwrap()).map(String::as_str),
            Some("rewrite")
        );
        assert_eq!(cfg.backend.provider, "gemini");
        assert!(!cfg.backend.fallback_to_whisper);
        assert!(!cfg.backend.rewrite_with_clipboard);
        assert_eq!(cfg.gemini.effective_api_key(), "test-key");
        assert_eq!(cfg.gemini.model, "gemini-3.8-flash");
        assert_eq!(cfg.gemini.thinking_level, "low");
    }

    #[test]
    fn invalid_trigger_mode_fails() {
        let err = parse_config_str("[[trigger]]\nhold = \"right-shift\"\nmode = \"magic\"\n", "t")
            .unwrap_err();
        assert!(err.contains("trigger mode"));
    }

    #[test]
    fn invalid_trigger_key_fails() {
        let err = parse_config_str("[[trigger]]\nhold = \"no-existe\"\n", "t").unwrap_err();
        assert!(err.contains("unknown trigger key"));
    }
}
