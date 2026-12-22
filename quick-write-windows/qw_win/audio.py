"""On-demand microphone capture using sounddevice (Bluetooth headset friendly)."""

from __future__ import annotations

import threading
from typing import Callable

import numpy as np
import sounddevice as sd


def find_input_device(selector: str) -> int | None:
    """Resolve an input device index by numeric ID or case-insensitive substring."""
    if not selector:
        return None
    if selector.isdigit():
        return int(selector)
    needle = selector.lower()
    for idx, dev in enumerate(sd.query_devices()):
        if dev.get("max_input_channels", 0) > 0 and needle in dev.get("name", "").lower():
            return idx
    raise ValueError(f"No input audio device matching {selector!r}")


class AudioRecorder:
    """Opens the microphone stream only during active dictation and returns 16kHz float32 audio."""

    def __init__(
        self,
        sample_rate: int = 16000,
        min_duration: float = 0.25,
        device: str = "",
        on_level: Callable[[float], None] | None = None,
    ) -> None:
        self.sample_rate = sample_rate
        self.min_duration = min_duration
        self.device = device
        self.on_level = on_level

        self._lock = threading.Lock()
        self._stream: sd.InputStream | None = None
        self._chunks: list[np.ndarray] = []
        self._last_level_emit = 0.0

    def start(self) -> None:
        """Open the input stream and begin buffering mono float32 frames."""
        with self._lock:
            self._close_stream_locked()
            self._chunks = []
            dev_idx = find_input_device(self.device)

            def _callback(indata: np.ndarray, frames: int, time_info, status) -> None:
                chunk = indata[:, 0].copy()
                with self._lock:
                    if self._stream is None:
                        return
                    self._chunks.append(chunk)
                if self.on_level is not None and chunk.size:
                    rms = float(np.sqrt(np.mean(np.square(chunk))))
                    # Normalize typical speech RMS (~0.01-0.25) to 0.0-1.0
                    level = min(1.0, rms * 6.0)
                    self.on_level(level)

            self._stream = sd.InputStream(
                samplerate=self.sample_rate,
                channels=1,
                dtype="float32",
                device=dev_idx,
                blocksize=512,
                callback=_callback,
            )
            self._stream.start()

    def stop(self) -> np.ndarray | None:
        """Stop capturing and return the recorded audio, or None if too short/silent."""
        with self._lock:
            self._close_stream_locked()
            if not self._chunks:
                return None
            audio = np.concatenate(self._chunks, axis=0)
            self._chunks = []

        duration = audio.size / float(self.sample_rate)
        if duration < self.min_duration:
            return None
        peak = float(np.max(np.abs(audio)))
        rms = float(np.sqrt(np.mean(np.square(audio))))
        if peak < 1e-5 or rms < 1e-4:
            return None
        # Boost quiet microphone input (common on Bluetooth HFP) so Silero VAD catches soft speech
        if 0.003 < peak < 0.25:
            gain = min(4.0, 0.4 / peak)
            audio = np.clip(audio * gain, -1.0, 1.0).astype(np.float32)
        return audio

    def cancel(self) -> None:
        """Stop capturing immediately and discard any buffered audio."""
        with self._lock:
            self._close_stream_locked()
            self._chunks = []

    def _close_stream_locked(self) -> None:
        if self._stream is not None:
            try:
                self._stream.stop()
            finally:
                self._stream.close()
                self._stream = None
