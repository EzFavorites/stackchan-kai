"""Unit tests for the Edge TTS provider.

`subprocess.run` is stubbed so these tests never touch the network: the
fake writes the WAV `ffmpeg` would have produced, and the provider's
transcode + headroom stages run for real against it.
"""

from __future__ import annotations

import struct
import subprocess
import wave
from pathlib import Path

import pytest

from stackchan_sidecar.tts import EdgeTTSProvider, TTSError

_TEXT = "我是 Stack-chan"
_EDGE = "/usr/bin/edge-tts"
_FFMPEG = "/usr/bin/ffmpeg"


def _frames(values: list[int]) -> bytes:
    return b"".join(struct.pack("<h", v) for v in values)


def _full_scale_frames(count: int) -> bytes:
    """Low noise with exactly one full-scale sample at the tail."""
    return _frames([128] * (count - 1) + [32767])


class _FakeRun:
    """Stand-in for `subprocess.run`.

    Emulates the two-stage pipeline: `edge-tts` drops an MP3 at the
    `--write-media=` path, `ffmpeg` re-encodes it into a 24 kHz mono
    s16 WAV at the trailing argv element — the real service's output
    shape, without the network.
    """

    def __init__(self, frames: bytes) -> None:
        self.calls: list[list[str]] = []
        self.error: Exception | None = None
        self._frames = frames

    def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        self.calls.append(list(argv))
        if self.error is not None:
            raise self.error
        if argv[0].endswith("edge-tts"):
            target = next(a for a in argv if a.startswith("--write-media="))
            Path(target.removeprefix("--write-media=")).write_bytes(b"\xff\xf3\x88\x00fake-mp3")
        else:
            with wave.open(str(Path(argv[-1])), "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(24_000)
                w.writeframes(self._frames)
        return subprocess.CompletedProcess(argv, 0, "", "")


def _install(
    monkeypatch: pytest.MonkeyPatch,
    fake: _FakeRun,
    *,
    edge: str | None = _EDGE,
    ffmpeg: str | None = _FFMPEG,
) -> None:
    found = {"edge-tts": edge, "ffmpeg": ffmpeg}
    monkeypatch.setattr("stackchan_sidecar.tts.edge_tts.shutil.which", found.__getitem__)
    monkeypatch.setattr("stackchan_sidecar.tts.edge_tts.subprocess.run", fake)


def _peak(pcm: bytes) -> int:
    return int(max(abs(int(s)) for s in struct.unpack(f"<{len(pcm) // 2}h", pcm)))


@pytest.mark.asyncio
async def test_setup_error_when_edge_tts_missing(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _FakeRun(_full_scale_frames(2400)), edge=None)
    with pytest.raises(TTSError) as exc_info:
        await EdgeTTSProvider().synthesize(_TEXT)
    assert exc_info.value.stage == "setup"
    assert "edge-tts" in exc_info.value.detail


@pytest.mark.asyncio
async def test_setup_error_when_ffmpeg_missing(monkeypatch: pytest.MonkeyPatch) -> None:
    # Edge TTS only ever emits MP3, so a missing decoder is a setup
    # failure, not a per-request one.
    _install(monkeypatch, _FakeRun(_full_scale_frames(2400)), ffmpeg=None)
    with pytest.raises(TTSError) as exc_info:
        await EdgeTTSProvider().synthesize(_TEXT)
    assert exc_info.value.stage == "setup"
    assert "ffmpeg" in exc_info.value.detail


@pytest.mark.asyncio
async def test_rejects_empty_text(monkeypatch: pytest.MonkeyPatch) -> None:
    fake = _FakeRun(_full_scale_frames(2400))
    _install(monkeypatch, fake)
    with pytest.raises(TTSError, match="empty text"):
        await EdgeTTSProvider().synthesize("   \n\t")
    assert fake.calls == []


@pytest.mark.asyncio
async def test_synthesize_resamples_edge_output_to_16khz_pcm(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    fake = _FakeRun(_full_scale_frames(24_000))  # 1 s at Edge's 24 kHz
    _install(monkeypatch, fake)
    provider = EdgeTTSProvider(voice="zh-CN-XiaoxiaoNeural")

    result = await provider.synthesize(_TEXT)

    assert result.provider == "edge_tts"
    assert result.voice == "zh-CN-XiaoxiaoNeural"
    assert len(result.pcm) % 2 == 0
    # 24 kHz -> 16 kHz is a 2/3 sample ratio; the WAV had 24 000 frames.
    assert len(result.pcm) // 2 == 16_000
    assert abs(result.duration_seconds - 1.0) < 0.01
    assert len(fake.calls) == 2
    assert "--voice=zh-CN-XiaoxiaoNeural" in fake.calls[0]
    assert f"--text={_TEXT}" in fake.calls[0]


@pytest.mark.asyncio
async def test_full_scale_edge_audio_is_attenuated_to_chirp_headroom(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Edge masters near full scale, which clips the AW88298 on the
    # CoreS3 speaker; the provider lands at the -12 dBFS peak the baked
    # phrase assets use.
    _install(monkeypatch, _FakeRun(_full_scale_frames(2400)))
    result = await EdgeTTSProvider().synthesize(_TEXT)
    assert _peak(result.pcm) == 8192


@pytest.mark.asyncio
async def test_quiet_output_is_not_amplified(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _FakeRun(_frames([300] * 2400)))
    result = await EdgeTTSProvider().synthesize(_TEXT)
    assert _peak(result.pcm) == 300


@pytest.mark.asyncio
async def test_edge_tts_failure_raises_synthesize(monkeypatch: pytest.MonkeyPatch) -> None:
    fake = _FakeRun(_full_scale_frames(2400))
    fake.error = subprocess.CalledProcessError(1, [_EDGE], stderr=b"NoAudioReceived")
    _install(monkeypatch, fake)
    with pytest.raises(TTSError) as exc_info:
        await EdgeTTSProvider().synthesize(_TEXT)
    assert exc_info.value.stage == "synthesize"
    assert "NoAudioReceived" in exc_info.value.detail


@pytest.mark.asyncio
async def test_timeout_raises_synthesize(monkeypatch: pytest.MonkeyPatch) -> None:
    fake = _FakeRun(_full_scale_frames(2400))
    fake.error = subprocess.TimeoutExpired(cmd=[_EDGE], timeout=1.0)
    _install(monkeypatch, fake)
    provider = EdgeTTSProvider(voice="zh-CN-XiaoxiaoNeural", timeout_seconds=1.0)
    with pytest.raises(TTSError) as exc_info:
        await provider.synthesize(_TEXT)
    assert exc_info.value.stage == "synthesize"
    assert "timed out" in exc_info.value.detail
