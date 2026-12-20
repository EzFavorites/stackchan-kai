"""Edge TTS provider.

Microsoft's Edge TTS web service. No API key and no model file, but it
needs internet access and `ffmpeg`: the service only ever emits MP3
(`outputFormat: audio-24khz-48kbitrate-mono-mp3`, hardcoded in
`edge_tts/communicate.py`), so the MP3 goes through ffmpeg into a WAV
that the shared transcoder turns into 16 kHz mono s16 LE PCM.

Mandarin voices (`zh-CN-XiaoxiaoNeural` and friends) are the reason
this engine exists — Piper has no Mandarin model. `edge-tts
--list-voices` enumerates the whole catalogue; `edge_voice` picks one.
"""

from __future__ import annotations

import asyncio
import logging
import shutil
import subprocess
import tempfile
from pathlib import Path

import numpy as np

from ._audio import wav_to_pcm
from .errors import TTSError
from .protocol import TTSResult

_LOG = logging.getLogger("stackchan_sidecar.tts.edge_tts")

# Mandarin (Female, News/Novel) — matches the zh bake voice in
# `scripts/bake-tts.sh`. Override with any `--list-voices` name.
_DEFAULT_VOICE = "zh-CN-XiaoxiaoNeural"
# Network round trip per stage; the service answers a short sentence in
# well under a second, so this only bounds a hung/degraded connection.
_DEFAULT_TIMEOUT_S = 15.0
# -12 dBFS — the same peak target `scripts/bake-tts.sh` bakes the phrase
# assets to. Edge masters near full scale (measured ~20 k of 32 767),
# which drives the AW88298 into audible clipping on the CoreS3 speaker.
_TARGET_PEAK = 8192


def _normalize_peak(pcm: bytes) -> bytes:
    """Scale the utterance so its peak sits at `_TARGET_PEAK`.

    Gain is only ever turned down — quiet output is left alone rather
    than amplified out of the noise floor. `pcm` is never empty;
    `wav_to_pcm` rejects empty audio.
    """
    samples = np.frombuffer(pcm, dtype=np.int16).astype(np.int32)
    peak = int(np.max(np.abs(samples)))
    if peak <= _TARGET_PEAK:
        return pcm
    return np.round(samples * (_TARGET_PEAK / peak)).astype(np.int16).tobytes()


class EdgeTTSProvider:
    """Shells out to `edge-tts`, then ffmpeg, then transcodes the WAV.

    Both binaries are probed lazily so a sidecar running a different
    provider doesn't need them installed.
    """

    name: str = "edge_tts"

    def __init__(
        self,
        *,
        voice: str = _DEFAULT_VOICE,
        timeout_seconds: float = _DEFAULT_TIMEOUT_S,
    ) -> None:
        self._voice = voice
        self._timeout_seconds = timeout_seconds

    async def synthesize(self, text: str) -> TTSResult:
        edge = shutil.which("edge-tts")
        if edge is None:
            raise TTSError("setup", "edge-tts binary not found in PATH (pip install edge-tts)")
        # Edge TTS has no raw-audio mode; without a decoder the reply
        # can never reach the firmware's PCM contract.
        ffmpeg = shutil.which("ffmpeg")
        if ffmpeg is None:
            raise TTSError("setup", "ffmpeg binary not found in PATH (edge-tts output is MP3-only)")
        if not text.strip():
            raise TTSError("synthesize", "empty text")
        return await asyncio.to_thread(self._synthesize_sync, edge, ffmpeg, text)

    def _synthesize_sync(self, edge: str, ffmpeg: str, text: str) -> TTSResult:
        with tempfile.TemporaryDirectory() as tmp:
            mp3 = Path(tmp) / "edge.mp3"
            wav = Path(tmp) / "edge.wav"
            # `--flag=value` form so a reply that starts with `-` can't
            # be read as another option.
            self._run(
                [
                    edge,
                    "--no-progress",
                    f"--voice={self._voice}",
                    f"--text={text}",
                    f"--write-media={mp3}",
                ],
                "edge-tts",
            )
            self._run(
                [ffmpeg, "-y", "-v", "error", "-i", str(mp3), "-f", "wav", str(wav)],
                "ffmpeg",
            )
            # 24 kHz mono in, 16 kHz mono s16 LE out, then down to the
            # headroom the baked phrase assets use.
            pcm = _normalize_peak(wav_to_pcm(wav, provider="edge-tts"))
        _LOG.debug("edge-tts synthesized %d bytes (voice=%s)", len(pcm), self._voice)
        return TTSResult(pcm=pcm, provider=self.name, voice=self._voice)

    def _run(self, argv: list[str], provider: str) -> None:
        try:
            subprocess.run(argv, check=True, timeout=self._timeout_seconds, capture_output=True)
        except subprocess.CalledProcessError as e:
            stderr = (e.stderr or b"").decode(errors="replace").strip()
            raise TTSError("synthesize", f"{provider} exited {e.returncode}: {stderr[:120]}") from e
        except subprocess.TimeoutExpired as e:
            raise TTSError("synthesize", f"{provider} timed out") from e
