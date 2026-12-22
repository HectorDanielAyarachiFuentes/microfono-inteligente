//! Google Gemini API audio dictation and rewrite engine.

use crate::config::GeminiConfig;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use qw_core::clean_transcript;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SILENCE_MARKER: &str = "[SILENCE]";
const MAX_CLIPBOARD_CONTEXT_CHARS: usize = 12000;
const COOLDOWN_SECONDS: f64 = 300.0;

/// Encode 1D `f32` `[-1, 1]` samples into 16-bit mono PCM WAV bytes.
pub fn pcm_float32_to_wav_bytes(audio: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (audio.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);

    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for &s in audio {
        let clamped = s.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0) as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }
    buf
}

fn language_name(code: &str) -> &str {
    match code.to_lowercase().as_str() {
        "es" => "Spanish",
        "en" => "English",
        "pt" => "Portuguese",
        "fr" => "French",
        "it" => "Italian",
        "de" => "German",
        _ => code,
    }
}

fn language_hint(language: &str) -> String {
    if language.is_empty() || language == "auto" {
        "in the language spoken in the audio".to_string()
    } else {
        format!("in {}", language_name(language))
    }
}

pub fn build_dictate_instruction(language: &str, initial_prompt: &str) -> String {
    let lang_hint = language_hint(language);
    let mut prompt = format!(
        "You are a fast, accurate voice-to-text dictation engine. \
Transcribe the speaker's audio {lang_hint}. \
Fix punctuation, capitalization, sentence spacing, and obvious speech-recognition stumbles or hesitation fillers \
so the output reads cleanly and coherently while preserving the speaker's exact meaning, wording, and tone. \
Do NOT answer questions in the audio, do NOT summarize, and do NOT add commentary or surrounding quotes. \
NEVER invent, guess, or hallucinate words if the audio is silent, static, breath, or background noise. \
If you do not clearly hear spoken human words, output ONLY {SILENCE_MARKER}. \
Otherwise output ONLY the final dictated text."
    );
    let trimmed = initial_prompt.trim();
    if !trimmed.is_empty() {
        prompt.push_str(&format!("\nVocabulary / domain hints: {trimmed}"));
    }
    prompt
}

pub fn build_rewrite_instruction(language: &str, initial_prompt: &str) -> String {
    let lang_hint = language_hint(language);
    let mut prompt = format!(
        "You are an intuitive voice-to-text editor and writing assistant. \
Process the speaker's audio {lang_hint} according to their natural intent:\n\
1. If the speaker is improvising or dictating a message, explanation, note, or question for someone else, \
edit it into a single clean, coherent, well-written paragraph or list: ALWAYS remove filler words \
('eh', 'em', 'este', 'bueno', 'digamos'), repetitions, and abandoned false starts (e.g. 'La unidad se llama, el bloque dos se llama...' -> 'el bloque dos se llama...'), \
apply inline self-corrections ('perdón', 'mejor dicho', 'quise decir'), and repair phonetically misheard words using the surrounding context \
(e.g. 'disubridida' -> 'subdividida'/'dividida'). Do NOT answer their question as a chatbot.\n\
2. If the speaker naturally gives a meta-instruction anywhere in the audio about how to shape or generate the output \
(such as asking to shorten or summarize what they say, change tone, translate, or draft a message), \
follow that intent intuitively and strip the meta-instruction itself from the output.\n\
3. If <clipboard_context> is provided and the speaker refers to existing text, apply their request to it; \
otherwise ignore <clipboard_context>.\n\
NEVER invent a topic if the audio is silent, static, breath, or unintelligible noise. \
If you do not clearly hear spoken human words, output ONLY {SILENCE_MARKER}. \
Otherwise output ONLY ONE single final ready-to-paste text — zero preamble, no multiple options, no explanations, and no surrounding quotes."
    );
    let trimmed = initial_prompt.trim();
    if !trimmed.is_empty() {
        prompt.push_str(&format!("\nVocabulary / domain hints: {trimmed}"));
    }
    prompt
}

#[derive(Debug, Clone)]
pub struct GeminiRequest {
    pub model: String,
    pub system_instruction: String,
    pub user_text: String,
    pub wav_bytes: Vec<u8>,
    pub temperature: f32,
    pub thinking_level: String,
}

pub trait GeminiTransport: Send + Sync {
    fn generate(&self, api_key: &str, timeout_secs: f64, req: &GeminiRequest) -> Result<String, String>;
}

#[derive(Serialize)]
struct ApiBody<'a> {
    #[serde(rename = "systemInstruction")]
    system_instruction: ApiContent<'a>,
    contents: [ApiContent<'a>; 1],
    #[serde(rename = "generationConfig")]
    generation_config: ApiGenConfig<'a>,
}

#[derive(Serialize)]
struct ApiContent<'a> {
    parts: Vec<ApiPart<'a>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ApiPart<'a> {
    Text { text: &'a str },
    InlineData {
        #[serde(rename = "inlineData")]
        inline_data: ApiInlineData<'a>,
    },
}

#[derive(Serialize)]
struct ApiInlineData<'a> {
    #[serde(rename = "mimeType")]
    mime_type: &'a str,
    data: String,
}

#[derive(Serialize)]
struct ApiGenConfig<'a> {
    temperature: f32,
    #[serde(rename = "thinkingConfig")]
    thinking_config: ApiThinkingConfig<'a>,
}

#[derive(Serialize)]
struct ApiThinkingConfig<'a> {
    #[serde(rename = "thinkingLevel")]
    thinking_level: &'a str,
}

pub struct HttpGeminiTransport;

impl GeminiTransport for HttpGeminiTransport {
    fn generate(&self, api_key: &str, timeout_secs: f64, req: &GeminiRequest) -> Result<String, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs_f64(timeout_secs))
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
            req.model
        );

        let body = ApiBody {
            system_instruction: ApiContent {
                parts: vec![ApiPart::Text {
                    text: &req.system_instruction,
                }],
            },
            contents: [ApiContent {
                parts: vec![
                    ApiPart::Text {
                        text: &req.user_text,
                    },
                    ApiPart::InlineData {
                        inline_data: ApiInlineData {
                            mime_type: "audio/wav",
                            data: BASE64.encode(&req.wav_bytes),
                        },
                    },
                ],
            }],
            generation_config: ApiGenConfig {
                temperature: req.temperature,
                thinking_config: ApiThinkingConfig {
                    thinking_level: &req.thinking_level,
                },
            },
        };

        let resp = client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .map_err(|e| format!("Gemini HTTP request failed: {e}"))?;

        let status = resp.status();
        let text = resp
            .text()
            .map_err(|e| format!("Failed to read Gemini response: {e}"))?;

        if !status.is_success() {
            return Err(format!("HTTP {} {}", status.as_u16(), text));
        }

        let json: Value =
            serde_json::from_str(&text).map_err(|e| format!("Invalid Gemini JSON: {e}"))?;

        let mut out = String::new();
        if let Some(parts) = json
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
        {
            for part in parts {
                if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                    out.push_str(t);
                }
            }
        }
        Ok(out)
    }
}

pub struct GeminiTranscriber {
    pub config: GeminiConfig,
    transport: Box<dyn GeminiTransport>,
    cooldown_until: Mutex<HashMap<String, Instant>>,
}

impl GeminiTranscriber {
    pub fn new(config: GeminiConfig) -> Self {
        Self::with_transport(config, Box::new(HttpGeminiTransport))
    }

    pub fn with_transport(config: GeminiConfig, transport: Box<dyn GeminiTransport>) -> Self {
        Self {
            config,
            transport,
            cooldown_until: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.config.effective_api_key().is_empty()
    }

    pub fn backend_summary(&self) -> String {
        format!("Gemini ({})", self.config.model)
    }

    fn model_chain(&self) -> Vec<String> {
        let now = Instant::now();
        let cooldown = self.cooldown_until.lock().unwrap();
        let mut seen = HashSet::new();
        let mut ready = Vec::new();
        let mut cooling = Vec::new();

        for m in std::iter::once(&self.config.model).chain(self.config.fallback_models.iter()) {
            if m.is_empty() || !seen.insert(m.clone()) {
                continue;
            }
            if cooldown.get(m).is_some_and(|&until| until > now) {
                cooling.push(m.clone());
            } else {
                ready.push(m.clone());
            }
        }
        ready.extend(cooling);
        ready
    }

    fn generate_with_model(
        &self,
        api_key: &str,
        mut req: GeminiRequest,
    ) -> Result<String, String> {
        match self
            .transport
            .generate(api_key, self.config.timeout_secs, &req)
        {
            Ok(txt) => Ok(txt),
            Err(err) => {
                if req.thinking_level == "MINIMAL" && err.to_lowercase().contains("thinking") {
                    req.thinking_level = "LOW".to_string();
                    self.transport
                        .generate(api_key, self.config.timeout_secs, &req)
                } else {
                    Err(err)
                }
            }
        }
    }

    pub fn process_audio(
        &self,
        audio: &[f32],
        sample_rate: u32,
        language: &str,
        mode: &str,
        initial_prompt: &str,
        clipboard_context: Option<&str>,
    ) -> Result<String, String> {
        let api_key = self.config.effective_api_key();
        if api_key.is_empty() {
            return Err("Missing GEMINI_API_KEY".to_string());
        }

        let wav_bytes = pcm_float32_to_wav_bytes(audio, sample_rate);
        let (sys_prompt, user_text, thinking_lvl) = if mode == "rewrite" {
            let sys = build_rewrite_instruction(language, initial_prompt);
            let mut ut = "Transcribe and polish the spoken audio cleanly: remove fillers ('eh', 'bueno'), \
abandoned false starts, and repetitions; fix any contextually misheard words; \
or fulfill any spoken request. Output ONLY one final ready-to-paste text."
                .to_string();
            if let Some(ctx) = clipboard_context {
                let trimmed = ctx.trim();
                if !trimmed.is_empty() {
                    let clipped: String = trimmed.chars().take(MAX_CLIPBOARD_CONTEXT_CHARS).collect();
                    ut.push_str(&format!("\n\n<clipboard_context>\n{clipped}\n</clipboard_context>"));
                }
            }
            let tl = match self.config.thinking_level.as_str() {
                "high" => "HIGH",
                _ => "MEDIUM",
            };
            (sys, ut, tl)
        } else {
            let sys = build_dictate_instruction(language, initial_prompt);
            let ut = "Transcribe the attached audio cleanly.".to_string();
            let tl = match self.config.thinking_level.as_str() {
                "low" => "LOW",
                "medium" => "MEDIUM",
                "high" => "HIGH",
                _ => "MINIMAL",
            };
            (sys, ut, tl)
        };

        let temperature = if mode == "dictate" { 0.0 } else { 0.1 };
        let models = self.model_chain();
        let mut last_err = None;
        let mut response_text = None;

        for (idx, model_name) in models.iter().enumerate() {
            let req = GeminiRequest {
                model: model_name.clone(),
                system_instruction: sys_prompt.clone(),
                user_text: user_text.clone(),
                wav_bytes: wav_bytes.clone(),
                temperature,
                thinking_level: thinking_lvl.to_string(),
            };
            match self.generate_with_model(&api_key, req) {
                Ok(txt) => {
                    self.cooldown_until.lock().unwrap().remove(model_name);
                    response_text = Some((model_name.clone(), txt));
                    break;
                }
                Err(err) => {
                    if err.contains("401")
                        || err.contains("403")
                        || err.contains("API_KEY_INVALID")
                    {
                        return Err(err);
                    }
                    if ["503", "429", "504", "UNAVAILABLE", "DEADLINE_EXCEEDED"]
                        .iter()
                        .any(|c| err.contains(c))
                    {
                        self.cooldown_until.lock().unwrap().insert(
                            model_name.clone(),
                            Instant::now() + Duration::from_secs_f64(COOLDOWN_SECONDS),
                        );
                    }
                    if idx + 1 < models.len() {
                        eprintln!(
                            "Gemini model {model_name} failed ({}); trying {}",
                            &err[..err.len().min(120)],
                            models[idx + 1]
                        );
                    }
                    last_err = Some(err);
                }
            }
        }

        let (_used_model, raw) = match response_text {
            Some(v) => v,
            None => return Err(last_err.unwrap_or_else(|| "Gemini failed".to_string())),
        };

        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.trim_matches(&[' ', '.'][..]) == SILENCE_MARKER {
            return Ok(String::new());
        }

        Ok(if mode == "dictate" {
            clean_transcript(trimmed)
        } else {
            trimmed.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    struct FakeTransport {
        calls: Arc<StdMutex<Vec<GeminiRequest>>>,
        handler: Box<dyn Fn(&GeminiRequest, usize) -> Result<String, String> + Send + Sync>,
    }

    impl GeminiTransport for FakeTransport {
        fn generate(
            &self,
            _api_key: &str,
            _timeout_secs: f64,
            req: &GeminiRequest,
        ) -> Result<String, String> {
            let mut calls = self.calls.lock().unwrap();
            let idx = calls.len();
            calls.push(req.clone());
            (self.handler)(req, idx)
        }
    }

    #[test]
    fn wav_bytes_header_and_silence_marker() {
        let wav = pcm_float32_to_wav_bytes(&[0.0; 160], 16000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 320);

        let calls = Arc::new(StdMutex::new(Vec::new()));
        let tr = GeminiTranscriber::with_transport(
            GeminiConfig {
                api_key: "fake-key".to_string(),
                ..Default::default()
            },
            Box::new(FakeTransport {
                calls,
                handler: Box::new(|_, _| Ok(" [SILENCE]. ".to_string())),
            }),
        );
        let out = tr
            .process_audio(&[0.1; 1600], 16000, "es", "dictate", "", None)
            .unwrap();
        assert_eq!(out, "");
    }

    #[test]
    fn dictate_and_rewrite_with_thinking_fallback() {
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);
        let tr = GeminiTranscriber::with_transport(
            GeminiConfig {
                api_key: "fake-key".to_string(),
                model: "gemini-helium".to_string(),
                thinking_level: "minimal".to_string(),
                ..Default::default()
            },
            Box::new(FakeTransport {
                calls,
                handler: Box::new(|req, idx| {
                    if idx == 0 && req.thinking_level == "MINIMAL" {
                        return Err("thinking_level MINIMAL not supported".to_string());
                    }
                    if req.user_text.contains("clipboard_context") {
                        return Ok("Resumen breve".to_string());
                    }
                    Ok("Hola mundo.Todo bien".to_string())
                }),
            }),
        );

        let dictated = tr
            .process_audio(&[0.1; 1600], 16000, "es", "dictate", "", Some("secret"))
            .unwrap();
        assert_eq!(dictated, "Hola mundo. Todo bien");
        assert_eq!(calls_ref.lock().unwrap().len(), 2);

        let rewritten = tr
            .process_audio(&[0.1; 1600], 16000, "es", "rewrite", "", Some("texto largo"))
            .unwrap();
        assert_eq!(rewritten, "Resumen breve");
        let last = calls_ref.lock().unwrap().last().unwrap().clone();
        assert!(last
            .user_text
            .contains("<clipboard_context>\ntexto largo\n</clipboard_context>"));
        assert!(last.system_instruction.contains("self-corrections"));
    }

    #[test]
    fn falls_back_to_next_model_on_503_and_cools_down() {
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);
        let tr = GeminiTranscriber::with_transport(
            GeminiConfig {
                api_key: "fake-key".to_string(),
                model: "gemini-helium".to_string(),
                fallback_models: vec!["gemini-3.5-flash-lite".to_string()],
                ..Default::default()
            },
            Box::new(FakeTransport {
                calls,
                handler: Box::new(|req, _| {
                    if req.model == "gemini-helium" {
                        return Err("503 UNAVAILABLE".to_string());
                    }
                    Ok("Texto recuperado.".to_string())
                }),
            }),
        );

        let out = tr
            .process_audio(&[0.1; 1600], 16000, "es", "dictate", "", None)
            .unwrap();
        assert_eq!(out, "Texto recuperado.");
        let tried: Vec<String> = calls_ref
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.model.clone())
            .collect();
        assert_eq!(tried, vec!["gemini-helium", "gemini-3.5-flash-lite"]);

        calls_ref.lock().unwrap().clear();
        let out2 = tr
            .process_audio(&[0.1; 1600], 16000, "es", "dictate", "", None)
            .unwrap();
        assert_eq!(out2, "Texto recuperado.");
        let tried2: Vec<String> = calls_ref
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.model.clone())
            .collect();
        assert_eq!(tried2, vec!["gemini-3.5-flash-lite"]);
    }
}
