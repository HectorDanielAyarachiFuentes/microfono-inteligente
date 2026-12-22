//! Configuration parsing and Linux evdev key mappings for `qw-bridge`.

use serde::Deserialize;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const QUICK_WRITE_KEYS: &[&str] = &["right-ctrl", "right-shift", "right-alt"];

pub fn linux_keycode(name: &str) -> Option<u32> {
    match name {
        "left-ctrl" => Some(29),
        "left-shift" => Some(42),
        "left-alt" => Some(56),
        "left-super" => Some(125),
        "right-ctrl" => Some(97),
        "right-shift" => Some(54),
        "right-alt" => Some(100),
        "right-super" => Some(126),
        "caps-lock" => Some(58),
        "menu" => Some(127),
        "insert" => Some(110),
        "pause" => Some(119),
        "scroll-lock" => Some(70),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    /// Map from trigger evdev keycode -> (sends_evdev_keycode, delay_secs).
    pub triggers: HashMap<u32, (u32, f64)>,
    pub dictate_in_terminals: bool,
}

#[derive(Debug, Deserialize, Default)]
struct RawBridgeConfig {
    #[serde(default)]
    trigger: Option<Vec<RawBridgeTrigger>>,
    dictate_in_terminals: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawBridgeTrigger {
    hold: Option<String>,
    sends: Option<String>,
    delay: Option<f64>,
}

pub fn default_bridge_config_path() -> PathBuf {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".config")
        });
    base.join("qw-bridge").join("config.toml")
}

pub fn load_bridge_config(path: &Path) -> Result<BridgeConfig, String> {
    let text = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse_bridge_config_str(&text, &path.display().to_string())
}

pub fn parse_bridge_config_str(text: &str, label: &str) -> Result<BridgeConfig, String> {
    let raw: RawBridgeConfig =
        toml::from_str(text).map_err(|e| format!("{label}: invalid TOML: {e}"))?;

    let entries = match raw.trigger {
        Some(list) if !list.is_empty() => list,
        _ => vec![RawBridgeTrigger {
            hold: Some("right-shift".to_string()),
            sends: Some("right-ctrl".to_string()),
            delay: Some(0.25),
        }],
    };

    let mut triggers = HashMap::new();
    for t in entries {
        let hold = t.hold.unwrap_or_default().trim().to_lowercase();
        let sends = t.sends.unwrap_or_default().trim().to_lowercase();
        let hold_code = linux_keycode(&hold)
            .ok_or_else(|| format!("{label}: unknown key {hold:?}"))?;
        if !QUICK_WRITE_KEYS.contains(&sends.as_str()) {
            return Err(format!(
                "{label}: 'sends' must be the key quick write is set to: {}",
                QUICK_WRITE_KEYS.join(", ")
            ));
        }
        if hold == sends {
            return Err(format!(
                "{label}: 'hold' and 'sends' can't both be {hold}, see the README"
            ));
        }
        let sends_code = linux_keycode(&sends).unwrap();
        let delay = t.delay.unwrap_or(0.25);
        triggers.insert(hold_code, (sends_code, delay));
    }

    Ok(BridgeConfig {
        triggers,
        dictate_in_terminals: raw.dictate_in_terminals.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bridge_config_matches_right_shift_to_ctrl() {
        let cfg = parse_bridge_config_str("", "test").unwrap();
        assert_eq!(cfg.triggers.get(&54), Some(&(97, 0.25)));
        assert!(!cfg.dictate_in_terminals);
    }

    #[test]
    fn rejects_same_hold_and_sends() {
        let err = parse_bridge_config_str(
            "[[trigger]]\nhold = \"right-ctrl\"\nsends = \"right-ctrl\"\n",
            "test",
        )
        .unwrap_err();
        assert!(err.contains("can't both be right-ctrl"));
    }

    #[test]
    fn rejects_invalid_sends_key() {
        let err = parse_bridge_config_str(
            "[[trigger]]\nhold = \"f9\"\nsends = \"f10\"\n",
            "test",
        )
        .unwrap_err();
        assert!(err.contains("'sends' must be"));
    }
}
