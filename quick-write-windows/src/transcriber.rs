//! Local speech-to-text transcriber powered by `whisper-rs` (`whisper.cpp` + GGML Silero VAD).

use crate::config::WhisperConfig;
use qw_core::clean_transcript;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperVadParams,
};

const VAD_MODEL_FILE: &str = "ggml-silero-v5.1.2.bin";
const VAD_MODEL_URL: &str =
    "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin";

pub fn default_prompt_for(lang: &str) -> Option<&'static str> {
    match lang {
        "es" => Some("Transcripción en español natural, bien puntuada y con ortografía correcta."),
        _ => None,
    }
}

pub fn models_dir() -> PathBuf {
    if let Ok(local) = env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join("quick-write").join("models");
        }
    }
    if let Ok(home) = env::var("USERPROFILE") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".quick-write").join("models");
        }
    }
    PathBuf::from("models")
}

pub fn map_whisper_model_filename(model: &str) -> String {
    let trimmed = model.trim();
    let canonical = match trimmed {
        "turbo" => "large-v3-turbo",
        "" => "small",
        other => other,
    };
    if canonical.ends_with(".bin") {
        canonical.to_string()
    } else {
        format!("ggml-{canonical}.bin")
    }
}

fn download_file(url: &str, dest: &Path, label: &str, on_status: Option<&dyn Fn(&str)>) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create models dir failed: {e}"))?;
    }
    if let Some(cb) = on_status {
        cb(&format!("Descargando {label}..."));
    }
    eprintln!("Downloading {label} from {url}");

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;

    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| format!("Failed downloading {label}: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Failed downloading {label}: HTTP {}",
            resp.status().as_u16()
        ));
    }

    let part_path = dest.with_extension("bin.part");
    let mut file = File::create(&part_path)
        .map_err(|e| format!("Failed creating {}: {e}", part_path.display()))?;

    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("Error reading {label} download stream: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Error writing {}: {e}", part_path.display()))?;
    }
    file.flush()
        .map_err(|e| format!("Error flushing {}: {e}", part_path.display()))?;
    drop(file);

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part_path, dest)
        .map_err(|e| format!("Failed renaming {} to {}: {e}", part_path.display(), dest.display()))?;
    Ok(())
}

struct LoadedModel {
    ctx: WhisperContext,
    vad_path: Option<String>,
    model_name: String,
}

pub struct WhisperTranscriber {
    pub config: Mutex<WhisperConfig>,
    loaded: Mutex<Option<LoadedModel>>,
    load_error: Mutex<Option<String>>,
}

impl WhisperTranscriber {
    pub fn new(config: WhisperConfig) -> Self {
        Self {
            config: Mutex::new(config),
            loaded: Mutex::new(None),
            load_error: Mutex::new(None),
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded.lock().unwrap().is_some()
    }

    pub fn backend_summary(&self) -> String {
        let cfg = self.config.lock().unwrap();
        format!("{} (cpu)", cfg.model)
    }

    pub fn set_language(&self, language: &str) {
        self.config.lock().unwrap().language = language.to_string();
    }

    fn resolve_and_download_model(
        model_spec: &str,
        on_status: Option<&dyn Fn(&str)>,
    ) -> Result<PathBuf, String> {
        let direct = PathBuf::from(model_spec);
        if direct.is_file() {
            return Ok(direct);
        }

        let filename = map_whisper_model_filename(model_spec);
        let target = models_dir().join(&filename);
        if target.is_file() {
            return Ok(target);
        }

        let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{filename}");
        download_file(&url, &target, &filename, on_status)?;
        Ok(target)
    }

    fn resolve_vad_model(on_status: Option<&dyn Fn(&str)>) -> Option<String> {
        let target = models_dir().join(VAD_MODEL_FILE);
        if !target.is_file() {
            if let Err(err) = download_file(VAD_MODEL_URL, &target, "Silero VAD", on_status) {
                eprintln!("Warning: could not download Silero VAD model ({err}); continuing without VAD");
                return None;
            }
        }
        Some(target.to_string_lossy().into_owned())
    }

    pub fn ensure_loaded(&self, on_status: Option<&dyn Fn(&str)>) -> Result<(), String> {
        let mut guard = self.loaded.lock().unwrap();
        let cfg = self.config.lock().unwrap().clone();
        if let Some(existing) = guard.as_ref() {
            if existing.model_name == cfg.model {
                return Ok(());
            }
        }

        if let Some(cb) = on_status {
            cb(&format!("Cargando modelo {}...", cfg.model));
        }

        let model_path = match Self::resolve_and_download_model(&cfg.model, on_status) {
            Ok(p) => p,
            Err(err) => {
                *self.load_error.lock().unwrap() = Some(err.clone());
                return Err(err);
            }
        };

        let vad_path = Self::resolve_vad_model(on_status);

        if let Some(cb) = on_status {
            cb(&format!("Inicializando {}...", cfg.model));
        }

        let mut ctx_params = WhisperContextParameters::default();
        ctx_params.use_gpu(cfg.device == "cuda" || cfg.device == "vulkan");
        let path_str = model_path.to_string_lossy().into_owned();
        let ctx = match WhisperContext::new_with_params(&path_str, ctx_params) {
            Ok(c) => c,
            Err(err) => {
                let msg = format!("Failed loading Whisper model {}: {err:?}", model_path.display());
                *self.load_error.lock().unwrap() = Some(msg.clone());
                return Err(msg);
            }
        };

        *self.load_error.lock().unwrap() = None;
        *guard = Some(LoadedModel {
            ctx,
            vad_path,
            model_name: cfg.model,
        });
        Ok(())
    }

    pub fn transcribe(&self, audio: &[f32]) -> Result<String, String> {
        self.ensure_loaded(None)?;
        let cfg = self.config.lock().unwrap().clone();
        let guard = self.loaded.lock().unwrap();
        let loaded = guard.as_ref().ok_or_else(|| "Whisper model not loaded".to_string())?;

        let strategy = if cfg.beam_size > 1 {
            SamplingStrategy::BeamSearch {
                beam_size: cfg.beam_size as i32,
                patience: -1.0,
            }
        } else {
            SamplingStrategy::Greedy { best_of: 1 }
        };

        let mut params = FullParams::new(strategy);
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(4) as i32)
            .unwrap_or(4);
        params.set_n_threads(threads);
        params.set_translate(false);
        params.set_no_context(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        let lang_opt = if cfg.language.is_empty() || cfg.language == "auto" {
            None
        } else {
            Some(cfg.language.as_str())
        };
        params.set_language(lang_opt);
        if lang_opt.is_none() {
            params.set_detect_language(true);
        }

        let prompt = if !cfg.initial_prompt.trim().is_empty() {
            Some(cfg.initial_prompt.as_str())
        } else {
            lang_opt.and_then(default_prompt_for)
        };
        if let Some(p) = prompt {
            params.set_initial_prompt(p);
        }

        if let Some(vad_path) = loaded.vad_path.as_deref() {
            let mut vad = WhisperVadParams::new();
            vad.set_threshold(0.35);
            vad.set_min_silence_duration(650);
            vad.set_speech_pad(350);
            params.set_vad_model_path(Some(vad_path));
            params.set_vad_params(vad);
            params.enable_vad(true);
        }

        let mut state = loaded
            .ctx
            .create_state()
            .map_err(|e| format!("Failed creating Whisper state: {e:?}"))?;

        state
            .full(params, audio)
            .map_err(|e| format!("Whisper inference failed: {e:?}"))?;

        let mut parts = Vec::new();
        for seg in state.as_iter() {
            if let Ok(text) = seg.to_str_lossy() {
                let t = text.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }

        Ok(clean_transcript(&parts.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_model_names_to_ggml_files() {
        assert_eq!(map_whisper_model_filename("small"), "ggml-small.bin");
        assert_eq!(map_whisper_model_filename("turbo"), "ggml-large-v3-turbo.bin");
        assert_eq!(
            map_whisper_model_filename("large-v3-turbo"),
            "ggml-large-v3-turbo.bin"
        );
        assert_eq!(
            map_whisper_model_filename("custom.bin"),
            "custom.bin"
        );
    }
}
