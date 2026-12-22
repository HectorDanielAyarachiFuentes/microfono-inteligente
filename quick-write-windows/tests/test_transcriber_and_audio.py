"""Tests for AudioRecorder filtering and WhisperTranscriber fallback behavior."""

from types import SimpleNamespace

import numpy as np

from qw_win.audio import AudioRecorder
from qw_win.config import WhisperConfig
from qw_win.transcriber import WhisperTranscriber, clean_transcript


def test_clean_transcript_fixes_spacing_preserving_paths_and_numbers() -> None:
    assert clean_transcript("hola.Bueno ,esto funciona.Aquí 3.14 y config.toml y 1,5") == (
        "hola. Bueno, esto funciona. Aquí 3.14 y config.toml y 1,5"
    )
    assert clean_transcript("¿Cómo anda?Bien!Genial") == "¿Cómo anda? Bien! Genial"
    assert clean_transcript("ver https://antigravity.google y C:\\Users\\test") == (
        "ver https://antigravity.google y C:\\Users\\test"
    )


def test_audio_recorder_discards_short_or_silent() -> None:
    rec = AudioRecorder(sample_rate=16000, min_duration=0.25)
    rec._chunks = [np.ones(1600, dtype=np.float32) * 0.1]  # 0.1s < 0.25s
    assert rec.stop() is None

    rec._chunks = [np.zeros(8000, dtype=np.float32)]  # silent
    assert rec.stop() is None

    rec._chunks = [np.ones(4000, dtype=np.float32) * 0.05, np.ones(4000, dtype=np.float32) * 0.05]
    out = rec.stop()
    assert out is not None
    assert out.shape == (8000,)
    assert out.dtype == np.float32
    assert float(np.max(np.abs(out))) > 0.15


def test_transcriber_falls_back_to_cpu_and_joins_segments(monkeypatch) -> None:
    calls: list[tuple[str, str]] = []

    class FakeModel:
        def __init__(self, device: str) -> None:
            self.device = device

        def transcribe(self, audio, **_kwargs):
            if self.device == "cuda":
                raise RuntimeError("cublas64_12.dll not found")
            segs = [SimpleNamespace(text=" Hola "), SimpleNamespace(text=""), SimpleNamespace(text="mundo. ")]
            info = SimpleNamespace(language="es", language_probability=0.98)
            return segs, info

    def fake_build(self, device: str, compute_type: str):
        calls.append((device, compute_type))
        return FakeModel(device)

    monkeypatch.setattr(WhisperTranscriber, "_build_model", fake_build)
    monkeypatch.setattr("ctranslate2.get_cuda_device_count", lambda: 1)

    tr = WhisperTranscriber(WhisperConfig(model="small", language="auto", device="auto"))
    text = tr.transcribe(np.ones(8000, dtype=np.float32) * 0.05)

    assert text == "Hola mundo."
    assert calls == [("cuda", "float16"), ("cpu", "int8")]
