"""Google Gemini API audio dictation and rewrite engine."""

from __future__ import annotations

import io
import logging
import time
import wave

import numpy as np
from google import genai
from google.genai import types

from .config import GeminiConfig
from .transcriber import clean_transcript

log = logging.getLogger("qw-win")

LANGUAGE_NAMES: dict[str, str] = {
    "es": "Spanish",
    "en": "English",
    "pt": "Portuguese",
    "fr": "French",
    "it": "Italian",
    "de": "German",
}

_SILENCE_MARKER = "[SILENCE]"
_MAX_CLIPBOARD_CONTEXT_CHARS = 12000

_THINKING_MAP: dict[str, types.ThinkingLevel] = {
    "minimal": types.ThinkingLevel.MINIMAL,
    "low": types.ThinkingLevel.LOW,
    "medium": types.ThinkingLevel.MEDIUM,
    "high": types.ThinkingLevel.HIGH,
}


def pcm_float32_to_wav_bytes(audio: np.ndarray, sample_rate: int = 16000) -> bytes:
    """Encode a 1D float32 [-1, 1] numpy array into 16-bit mono PCM WAV bytes."""
    clipped = np.clip(audio, -1.0, 1.0)
    pcm16 = (clipped * 32767.0).astype("<i2")
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(pcm16.tobytes())
    return buf.getvalue()


def _language_hint(language: str) -> str:
    if not language or language == "auto":
        return "in the language spoken in the audio"
    name = LANGUAGE_NAMES.get(language.lower(), language)
    return f"in {name}"


def _build_dictate_instruction(language: str, initial_prompt: str) -> str:
    lang_hint = _language_hint(language)
    prompt = (
        "You are a fast, accurate voice-to-text dictation engine. "
        f"Transcribe the speaker's audio {lang_hint}. "
        "Fix punctuation, capitalization, sentence spacing, and obvious speech-recognition stumbles or hesitation fillers "
        "so the output reads cleanly and coherently while preserving the speaker's exact meaning, wording, and tone. "
        "Do NOT answer questions in the audio, do NOT summarize, and do NOT add commentary or surrounding quotes. "
        "NEVER invent, guess, or hallucinate words if the audio is silent, static, breath, or background noise. "
        f"If you do not clearly hear spoken human words, output ONLY {_SILENCE_MARKER}. "
        "Otherwise output ONLY the final dictated text."
    )
    if initial_prompt.strip():
        prompt += f"\nVocabulary / domain hints: {initial_prompt.strip()}"
    return prompt


def _build_rewrite_instruction(language: str, initial_prompt: str) -> str:
    lang_hint = _language_hint(language)
    prompt = (
        "You are an intuitive voice-to-text editor and writing assistant. "
        f"Process the speaker's audio {lang_hint} according to their natural intent:\n"
        "1. If the speaker is improvising or dictating a message, explanation, note, or question for someone else, "
        "edit it into a single clean, coherent, well-written paragraph or list: ALWAYS remove filler words "
        "('eh', 'em', 'este', 'bueno', 'digamos'), repetitions, and abandoned false starts (e.g. 'La unidad se llama, el bloque dos se llama...' -> 'el bloque dos se llama...'), "
        "apply inline self-corrections ('perdón', 'mejor dicho', 'quise decir'), and repair phonetically misheard words using the surrounding context "
        "(e.g. 'disubridida' -> 'subdividida'/'dividida'). Do NOT answer their question as a chatbot.\n"
        "2. If the speaker naturally gives a meta-instruction anywhere in the audio about how to shape or generate the output "
        "(such as asking to shorten or summarize what they say, change tone, translate, or draft a message), "
        "follow that intent intuitively and strip the meta-instruction itself from the output.\n"
        "3. If <clipboard_context> is provided and the speaker refers to existing text, apply their request to it; "
        "otherwise ignore <clipboard_context>.\n"
        "NEVER invent a topic if the audio is silent, static, breath, or unintelligible noise. "
        f"If you do not clearly hear spoken human words, output ONLY {_SILENCE_MARKER}. "
        "Otherwise output ONLY ONE single final ready-to-paste text — zero preamble, no multiple options, no explanations, and no surrounding quotes."
    )
    if initial_prompt.strip():
        prompt += f"\nVocabulary / domain hints: {initial_prompt.strip()}"
    return prompt


class GeminiTranscriber:
    """Calls Gemini multimodal audio models via google-genai for clean dictation or rewrite."""

    COOLDOWN_SECONDS = 300.0

    def __init__(self, config: GeminiConfig) -> None:
        self.config = config
        self._client: genai.Client | None = None
        self._client_key: str = ""
        self._client_timeout: float = 0.0
        self._cooldown_until: dict[str, float] = {}

    @property
    def is_configured(self) -> bool:
        return bool(self.config.effective_api_key())

    @property
    def backend_summary(self) -> str:
        return f"Gemini ({self.config.model})"

    def _get_client(self) -> genai.Client:
        key = self.config.effective_api_key()
        if not key:
            raise RuntimeError("Missing GEMINI_API_KEY")
        if (
            self._client is None
            or self._client_key != key
            or self._client_timeout != self.config.timeout
        ):
            # Keep per-attempt HTTP retries at 1 so we switch immediately to fallback_models on 503/504
            self._client = genai.Client(
                api_key=key,
                http_options=types.HttpOptions(
                    timeout=int(self.config.timeout * 1000),
                    retry_options=types.HttpRetryOptions(attempts=1),
                ),
            )
            self._client_key = key
            self._client_timeout = self.config.timeout
        return self._client

    def _model_chain(self) -> list[str]:
        now = time.monotonic()
        seen: set[str] = set()
        ready: list[str] = []
        cooling: list[str] = []
        for m in [self.config.model, *self.config.fallback_models]:
            if m and m not in seen:
                seen.add(m)
                if self._cooldown_until.get(m, 0.0) > now:
                    cooling.append(m)
                else:
                    ready.append(m)
        return ready + cooling

    def _generate_with_model(
        self,
        client: genai.Client,
        model_name: str,
        user_text: str,
        audio_part: types.Part,
        sys_prompt: str,
        temperature: float,
        thinking_lvl: types.ThinkingLevel,
    ):
        gen_cfg = types.GenerateContentConfig(
            system_instruction=sys_prompt,
            temperature=temperature,
            thinking_config=types.ThinkingConfig(thinking_level=thinking_lvl),
        )
        try:
            return client.models.generate_content(
                model=model_name,
                contents=[user_text, audio_part],
                config=gen_cfg,
            )
        except Exception as exc:
            # Some models (e.g. gemini-3.8-flash) reject MINIMAL thinking_level; retry with LOW
            if thinking_lvl == types.ThinkingLevel.MINIMAL and "thinking" in str(exc).lower():
                log.info("Retrying %s with thinking_level=LOW", model_name)
                gen_cfg = types.GenerateContentConfig(
                    system_instruction=sys_prompt,
                    temperature=temperature,
                    thinking_config=types.ThinkingConfig(thinking_level=types.ThinkingLevel.LOW),
                )
                return client.models.generate_content(
                    model=model_name,
                    contents=[user_text, audio_part],
                    config=gen_cfg,
                )
            raise

    def process_audio(
        self,
        audio: np.ndarray,
        sample_rate: int = 16000,
        language: str = "es",
        mode: str = "dictate",
        initial_prompt: str = "",
        clipboard_context: str | None = None,
    ) -> str:
        """Send recorded audio to Gemini and return clean dictated or rewritten text."""
        client = self._get_client()
        wav_bytes = pcm_float32_to_wav_bytes(audio, sample_rate=sample_rate)
        audio_part = types.Part.from_bytes(data=wav_bytes, mime_type="audio/wav")

        if mode == "rewrite":
            sys_prompt = _build_rewrite_instruction(language, initial_prompt)
            user_text = (
                "Transcribe and polish the spoken audio cleanly: remove fillers ('eh', 'bueno'), "
                "abandoned false starts, and repetitions; fix any contextually misheard words; "
                "or fulfill any spoken request. Output ONLY one final ready-to-paste text."
            )
            if clipboard_context and clipboard_context.strip():
                clipped_ctx = clipboard_context.strip()[:_MAX_CLIPBOARD_CONTEXT_CHARS]
                user_text += f"\n\n<clipboard_context>\n{clipped_ctx}\n</clipboard_context>"
            thinking_lvl = (
                types.ThinkingLevel.MEDIUM
                if self.config.thinking_level in ("minimal", "low")
                else _THINKING_MAP.get(self.config.thinking_level, types.ThinkingLevel.MEDIUM)
            )
        else:
            sys_prompt = _build_dictate_instruction(language, initial_prompt)
            user_text = "Transcribe the attached audio cleanly."
            thinking_lvl = _THINKING_MAP.get(
                self.config.thinking_level, types.ThinkingLevel.MINIMAL
            )

        temperature = 0.0 if mode == "dictate" else 0.1
        models = self._model_chain()
        response = None
        used_model = models[0]
        last_exc: Exception | None = None

        for idx, model_name in enumerate(models):
            try:
                response = self._generate_with_model(
                    client=client,
                    model_name=model_name,
                    user_text=user_text,
                    audio_part=audio_part,
                    sys_prompt=sys_prompt,
                    temperature=temperature,
                    thinking_lvl=thinking_lvl,
                )
                self._cooldown_until.pop(model_name, None)
                used_model = model_name
                break
            except Exception as exc:
                last_exc = exc
                # Do not swallow invalid API key / auth errors
                msg = str(exc)
                if "401" in msg or "403" in msg or "API_KEY_INVALID" in msg:
                    raise
                if any(code in msg for code in ("503", "429", "504", "UNAVAILABLE", "DEADLINE_EXCEEDED")):
                    self._cooldown_until[model_name] = time.monotonic() + self.COOLDOWN_SECONDS
                if idx + 1 < len(models):
                    log.warning("Gemini model %s failed (%s); trying %s", model_name, msg[:120], models[idx + 1])

        if response is None:
            assert last_exc is not None
            raise last_exc

        raw_text = (response.text or "").strip()
        if not raw_text or raw_text.strip(" .") == _SILENCE_MARKER:
            return ""
        text = clean_transcript(raw_text) if mode == "dictate" else raw_text
        log.info(
            "Gemini (%s, mode=%s) processed %.1fs -> %d chars",
            used_model,
            mode,
            audio.size / float(sample_rate),
            len(text),
        )
        return text
