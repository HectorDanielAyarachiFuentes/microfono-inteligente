"""Tests for GeminiTranscriber WAV encoding, prompts, retries, and provider fallback."""

import io
import wave
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from qw_win.app import QuickWriteApp
from qw_win.config import AppConfig, BackendConfig, GeminiConfig
from qw_win.gemini_engine import GeminiTranscriber, pcm_float32_to_wav_bytes


def test_pcm_float32_to_wav_bytes_valid_header() -> None:
    audio = np.linspace(-0.5, 0.5, 1600, dtype=np.float32)
    wav_bytes = pcm_float32_to_wav_bytes(audio, sample_rate=16000)
    with wave.open(io.BytesIO(wav_bytes), "rb") as wf:
        assert wf.getnchannels() == 1
        assert wf.getsampwidth() == 2
        assert wf.getframerate() == 16000
        assert wf.getnframes() == 1600


def test_gemini_dictate_and_rewrite_modes_with_thinking_retry() -> None:
    recorded_calls: list[dict] = []

    class FakeModels:
        def generate_content(self, *, model, contents, config):
            recorded_calls.append({"model": model, "contents": contents, "config": config})
            lvl = config.thinking_config.thinking_level.name
            if len(recorded_calls) == 1 and lvl == "MINIMAL":
                raise RuntimeError("thinking_level MINIMAL not supported")
            if "clipboard_context" in contents[0]:
                return SimpleNamespace(text="Resumen breve")
            return SimpleNamespace(text="Hola mundo.Todo bien")

    tr = GeminiTranscriber(GeminiConfig(api_key="fake-key", model="gemini-helium", thinking_level="minimal"))
    tr._client = SimpleNamespace(models=FakeModels())
    tr._client_key = "fake-key"
    tr._client_timeout = tr.config.timeout

    audio = np.ones(1600, dtype=np.float32) * 0.1
    dictated = tr.process_audio(audio, mode="dictate", language="es", clipboard_context="secret")
    assert dictated == "Hola mundo. Todo bien"
    assert "clipboard_context" not in recorded_calls[-1]["contents"][0]
    assert len(recorded_calls) == 2  # MINIMAL rejected -> retried with LOW

    rewritten = tr.process_audio(audio, mode="rewrite", language="es", clipboard_context="texto largo")
    assert rewritten == "Resumen breve"
    assert "<clipboard_context>\ntexto largo\n</clipboard_context>" in recorded_calls[-1]["contents"][0]
    assert "self-corrections" in recorded_calls[-1]["config"].system_instruction


def test_gemini_silence_marker_returns_empty() -> None:
    tr = GeminiTranscriber(GeminiConfig(api_key="fake-key"))
    tr._client = SimpleNamespace(
        models=SimpleNamespace(generate_content=lambda **_kw: SimpleNamespace(text=" [SILENCE]. "))
    )
    tr._client_key = "fake-key"
    tr._client_timeout = 15.0
    assert tr.process_audio(np.ones(1600, dtype=np.float32) * 0.1) == ""


def test_gemini_falls_back_to_next_model_on_503() -> None:
    tried: list[str] = []

    class FakeModels:
        def generate_content(self, *, model, contents, config):
            tried.append(model)
            if model == "gemini-helium":
                raise RuntimeError("503 UNAVAILABLE")
            return SimpleNamespace(text="Texto recuperado.")

    tr = GeminiTranscriber(
        GeminiConfig(
            api_key="fake-key",
            model="gemini-helium",
            fallback_models=["gemini-3.5-flash-lite"],
        )
    )
    tr._client = SimpleNamespace(models=FakeModels())
    tr._client_key = "fake-key"
    tr._client_timeout = 15.0

    out = tr.process_audio(np.ones(1600, dtype=np.float32) * 0.1)
    assert out == "Texto recuperado."
    assert tried == ["gemini-helium", "gemini-3.5-flash-lite"]

    # Second call within cooldown should go straight to gemini-3.5-flash-lite
    tried.clear()
    out2 = tr.process_audio(np.ones(1600, dtype=np.float32) * 0.1)
    assert out2 == "Texto recuperado."
    assert tried == ["gemini-3.5-flash-lite"]


def test_app_routing_and_whisper_fallback(monkeypatch, tmp_path: Path) -> None:
    cfg = AppConfig(
        backend=BackendConfig(provider="auto", fallback_to_whisper=True),
        gemini=GeminiConfig(api_key="fake-key"),
    )
    app = QuickWriteApp(cfg, tmp_path / "config.toml", tmp_path / "qw.log")
    monkeypatch.setattr(app.gemini, "process_audio", lambda **_kw: (_ for _ in ()).throw(RuntimeError("network down")))
    monkeypatch.setattr(app.transcriber, "transcribe", lambda _a: "texto offline")
    monkeypatch.setattr(app.pill, "show_transcribing", lambda *_a, **_kw: None)

    audio = np.ones(1600, dtype=np.float32) * 0.1
    assert app._process_audio(audio, mode="dictate", use_gemini=True, clipboard_ctx=None) == "texto offline"

    with pytest.raises(RuntimeError, match="network down"):
        app._process_audio(audio, mode="rewrite", use_gemini=True, clipboard_ctx=None)
