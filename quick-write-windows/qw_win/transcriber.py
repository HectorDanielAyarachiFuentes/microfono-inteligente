"""Local speech-to-text transcriber powered by faster-whisper."""

from __future__ import annotations

import logging
import os
import re
import threading
from typing import Callable

os.environ.setdefault("HF_HUB_DISABLE_SYMLINKS_WARNING", "1")

import numpy as np
from faster_whisper import WhisperModel

from .config import WhisperConfig

log = logging.getLogger("qw-win")

DEFAULT_PROMPTS: dict[str, str] = {
    "es": "Transcripción en español natural, bien puntuada y con ortografía correcta.",
}

_SPACE_BEFORE_PUNCT = re.compile(r"\s+([,.;:!?])")
_MISSING_SPACE_SENTENCE = re.compile(r"([.!?])([A-ZÁÉÍÓÚÜÑ¿¡])")
_MISSING_SPACE_CLAUSE = re.compile(r"([,;])([A-Za-zÁÉÍÓÚÜÑáéíóúüñ¿¡])")
_MULTI_SPACE = re.compile(r"[ \t]{2,}")


def clean_transcript(text: str) -> str:
    """Normalize punctuation spacing without breaking filenames, decimals, or URLs."""
    cleaned = text.strip()
    if not cleaned:
        return ""
    cleaned = _SPACE_BEFORE_PUNCT.sub(r"\1", cleaned)
    cleaned = _MISSING_SPACE_SENTENCE.sub(r"\1 \2", cleaned)
    cleaned = _MISSING_SPACE_CLAUSE.sub(r"\1 \2", cleaned)
    cleaned = _MULTI_SPACE.sub(" ", cleaned)
    return cleaned.strip()


class WhisperTranscriber:
    """Lazy/preloaded wrapper around faster-whisper with automatic CUDA -> CPU fallback."""

    def __init__(self, config: WhisperConfig) -> None:
        self.config = config
        self._lock = threading.Lock()
        self._model: WhisperModel | None = None
        self._active_device: str = config.device
        self._active_compute: str = config.compute_type
        self._load_error: str | None = None

    @property
    def is_loaded(self) -> bool:
        return self._model is not None

    @property
    def load_error(self) -> str | None:
        return self._load_error

    @property
    def backend_summary(self) -> str:
        return f"{self.config.model} ({self._active_device}/{self._active_compute})"

    def set_language(self, language: str) -> None:
        """Update target language ('auto', 'es', 'en', etc.) at runtime."""
        self.config.language = language

    def ensure_loaded(self, on_status: Callable[[str], None] | None = None) -> WhisperModel:
        """Load the Whisper model once, falling back from CUDA to CPU int8 if needed."""
        with self._lock:
            if self._model is not None:
                return self._model

            if on_status:
                on_status(f"Cargando modelo {self.config.model}...")

            device = self.config.device
            compute = self.config.compute_type
            if device == "auto":
                # Try CUDA first when available, otherwise use CPU int8
                try:
                    import ctranslate2

                    if ctranslate2.get_cuda_device_count() > 0:
                        return self._load_with_fallback(on_status)
                except Exception as exc:
                    log.info("CUDA check fell back to CPU: %s", exc)
                device = "cpu"

            if compute == "auto":
                compute = "float16" if device == "cuda" else "int8"

            self._model = self._build_model(device, compute)
            self._active_device = device
            self._active_compute = compute
            self._load_error = None
            log.info("Whisper model ready: %s", self.backend_summary)
            return self._model

    def _load_with_fallback(self, on_status: Callable[[str], None] | None) -> WhisperModel:
        cuda_compute = "float16" if self.config.compute_type == "auto" else self.config.compute_type
        try:
            model = self._build_model("cuda", cuda_compute)
            # Run a tiny dummy check or verify library loading cleanly
            self._model = model
            self._active_device = "cuda"
            self._active_compute = cuda_compute
            self._load_error = None
            log.info("Whisper model ready on CUDA: %s", self.backend_summary)
            return model
        except Exception as exc:
            log.warning("CUDA initialization failed (%s), falling back to CPU int8", exc)
            if on_status:
                on_status(f"Cargando {self.config.model} en CPU...")
            model = self._build_model("cpu", "int8")
            self._model = model
            self._active_device = "cpu"
            self._active_compute = "int8"
            self._load_error = None
            log.info("Whisper model ready on CPU: %s", self.backend_summary)
            return model

    def _build_model(self, device: str, compute_type: str) -> WhisperModel:
        try:
            kwargs: dict[str, object] = {
                "device": device,
                "compute_type": compute_type,
            }
            if device == "cpu":
                kwargs["cpu_threads"] = min(4, os.cpu_count() or 4)
            return WhisperModel(self.config.model, **kwargs)  # type: ignore[arg-type]
        except Exception as exc:
            self._load_error = str(exc)
            raise

    def transcribe(self, audio: np.ndarray) -> str:
        """Transcribe 16kHz mono float32 audio into text."""
        model = self.ensure_loaded()
        lang = None if self.config.language in ("", "auto") else self.config.language
        prompt = self.config.initial_prompt or (DEFAULT_PROMPTS.get(lang or "", "") or None)
        transcribe_kwargs = {
            "language": lang,
            "beam_size": self.config.beam_size,
            "vad_filter": True,
            "vad_parameters": {
                "threshold": 0.35,
                "min_silence_duration_ms": 650,
                "speech_pad_ms": 350,
            },
            "condition_on_previous_text": False,
            "initial_prompt": prompt,
        }

        try:
            segments, info = model.transcribe(audio, **transcribe_kwargs)
            parts = [seg.text.strip() for seg in segments if seg.text and seg.text.strip()]
        except Exception as exc:
            # Guard against runtime CUDA DLL errors (e.g. missing cublas/cudnn only hit on inference)
            if self._active_device == "cuda" and self.config.device == "auto":
                log.warning("CUDA inference failed (%s), switching to CPU int8 and retrying", exc)
                with self._lock:
                    self._model = self._build_model("cpu", "int8")
                    self._active_device = "cpu"
                    self._active_compute = "int8"
                    model = self._model
                segments, info = model.transcribe(audio, **transcribe_kwargs)
                parts = [seg.text.strip() for seg in segments if seg.text and seg.text.strip()]
            else:
                raise

        text = clean_transcript(" ".join(parts))
        log.info(
            "Transcribed %.1fs -> %d chars (lang=%s prob=%.2f)",
            audio.size / 16000.0,
            len(text),
            getattr(info, "language", "?"),
            getattr(info, "language_probability", 0.0),
        )
        return text
