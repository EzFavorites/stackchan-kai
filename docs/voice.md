---
title: Voice agent — wake word, sidecar, on-device loop
---

# Voice agent

End-to-end setup for the operator-visible "say a wake phrase, get a
reply" path. The firmware ships with no LLM, STT, or TTS — instead it
runs an on-device wake-word detector and forwards captured audio to an
HTTP sidecar the operator points it at. Everything is opt-in; without
configuration the device stays local-first and the voice path is
inert.

This page is the onboarding flow. For the wire protocol the firmware
speaks to the sidecar, see [Sidecar agent](sidecar.md); for the
underlying audio capture path, see [UDP audio debug](audio-debug.md).

## The loop, as seen on the device

1. **Wake** — wake word fires, or the operator hits `POST /listen` on
   the dashboard. The avatar plays an acknowledge chirp, the head
   eases into a cocked-head listen pose, and the ear decorator
   appears in the upper-left of the face.
2. **Capture** — the firmware records ~4 s of 16 kHz mono PCM from
   the ES7210 microphone (the wake-word fire defaults to 4 000 ms;
   `POST /listen` defaults to 3 000 ms; the body's `duration_ms`
   field overrides).
3. **Round-trip** — the captured PCM uploads to the sidecar over
   plain HTTP/1.1. The ear fades and a thought-bubble appears at
   the upper-right while the request is in flight.
4. **Reply** — the sidecar responds with `{"text": "...", "emotion":
   "...", "audio_url": "..."}`. The thought-bubble fades, the
   avatar's emotion mirrors the tag, and the reply text scrolls in
   the toast band beneath the face.
5. **Speak (optional)** — if the sidecar synthesised TTS, the
   firmware fetches the audio URL and plays the reply through the
   AW88298 amp. Audio is fetched lazily *after* the text + emotion
   surface, so a slow cloud TTS provider never delays the visible
   reply.

If the sidecar fails or times out, the thought-bubble fades, the
face flips to Sad for ~2.5 s, and a warn-class toast (`sidecar:
post failed`, `sidecar: timed out`, `sidecar: link down`) explains
what happened. The avatar returns to autonomous behavior after the
hold expires. If text + emotion shipped but the audio fetch failed,
the avatar plays no audio and the failure stays log-only — the
visible reply is already on screen and "missing voice" doesn't
warrant a face-level Sad beat.

## Prerequisites

- Wi-Fi configured via `/sd/STACKCHAN.RON` so the firmware has a
  route to the sidecar. SD-less boots and units without a Wi-Fi
  station keep the voice task parked.
- SD card present and writable. The runtime config + wake-word
  model both live on it.
- Optional but recommended: a sidecar reachable from the device's
  LAN, served on a raw IPv4 literal (DNS resolution is not wired
  up).

## Enable the sidecar (cloud-or-not, you choose)

Add the agent block to `/sd/STACKCHAN.RON`:

```ron
behavior: (
    agent_sidecar_url: "http://192.168.1.42:8080/v1/listen",
    agent_sidecar_token: "sk-sidecar-shared-secret",
    // ... other behavior flags ...
)
```

Empty `agent_sidecar_url` parks the agent task entirely — the
firmware still runs the cosmetic listen window (ear decorator + ack
chirp) on every `POST /listen`, but never posts audio anywhere.

The dashboard's Settings panel exposes both fields and round-trips
them through `PUT /settings` with `***`-redaction on `GET`, the same
shape as the Wi-Fi PSK and the dashboard auth token.

### Reference sidecar

The repo's [`sidecar/`](../sidecar/README.md) directory carries a
working implementation: Python 3.12 + FastAPI,
faster-whisper for STT, configurable LLM backend (Anthropic, OpenAI,
or Ollama), per-`X-Session-Id` conversation memory, structured JSON
logs, `/healthz` probe, Dockerfile, and an example systemd unit.
Operators who want a turnkey loop run `uv sync && uv run
stackchan-sidecar` inside `sidecar/` and point the firmware at it.

The persona prompt is a single editable markdown file at
`sidecar/personas/stack-chan.md`. Copy it for a different voice.

### Multiple personas on one sidecar

One sidecar can serve several personas — the firmware picks which
one to use per request via the `X-Persona-Name` header.

1. Drop more persona files into `sidecar/personas/`, one `.md` per
   voice (`desk-buddy.md`, `wake-only.md`, etc.). Each follows the
   same frontmatter shape as the bundled `stack-chan.md`.
2. Set `persona_name: "desk-buddy"` in the `behavior:` block of the
   device's `/sd/STACKCHAN.RON` (RON uses `:` between key and value,
   not `=`). Equivalent JSON for `PUT /settings`:
   `"persona_name": "desk-buddy"`. Empty / unset keeps the firmware's
   wire surface header-free, and the sidecar falls back to its
   baked-in `settings.persona`.
3. Confirm with `curl http://sidecar:port/v1/personas` — the
   response lists every deployed slug plus the configured default
   and a `default_deployed` flag that tells you upfront whether
   the install is healthy.

Validation runs at both boundaries: the firmware rejects slugs
longer than 64 bytes, with control characters, or containing path
separators / `..`; the sidecar re-checks per request so a curl
caller bypassing the firmware can't pivot the filesystem lookup.
Invalid slug → `400`; well-formed but missing file → `404`;
sidecar's default missing → `500` (operator misconfig, not your
caller's fault).

Conversation memory is partitioned per `(session_id, persona)`.
A device that switches personas under the same session_id (a
firmware reflash, or a future mid-runtime swap) gets a clean
slate for the new voice — the old voice's history stays
addressable under its own bucket until TTL expires.

## Spoken locale (baked phrases)

The firmware ships baked PCM for three phrases (greeting,
acknowledge-name, battery-low) in `en`, `ja`, and `zh`. Operator-driven
`POST /speak` and BLE speak commands carry a per-request `locale`
field; see [docs/http.md](http.md) for the wire format.

Firmware-initiated speech has no request to carry a locale, so it
uses `behavior.speech_locale` in `/sd/STACKCHAN.RON` (or `PUT
/settings`):

```ron
behavior: (
    speech_locale: "zh",   // "en" (default) | "ja" | "zh"
),
```

Empty or omitted resolves to English. The setting is captured at
boot by the hourly chime, reminder dispatcher, and desktop-permission
task; changing it requires a reboot (`PUT /settings` reports
`reboot_required: true`). Baked non-verbal chirps (wake / pickup /
startle) ignore the locale today — it is threaded through now so
those phrases speak the configured language once they migrate to
verbal `PhraseId` variants.

To change the *sidecar's* reply language instead, set the TTS
provider's voice (e.g. `edge_voice=zh-CN-XiaoxiaoNeural` below) —
that path is independent of `behavior.speech_locale`.

## Pick a TTS provider (optional)

Without TTS configured, the sidecar still ships text + emotion and
the firmware renders them on the toast band. Adding a TTS provider
makes the avatar actually *speak* the reply over the AW88298. All
providers emit raw 16 kHz mono s16 LE PCM, cached behind a
short-lived `/v1/audio/<token>` URL the firmware fetches lazily
after the reply text surfaces.

Set `tts_provider` in the sidecar's `.env`:

| Provider | Setup cost | Voice quality | Per-call cost |
|---|---|---|---|
| `espeak_ng` *(default)* | Install `espeak-ng` binary (`apt install espeak-ng` / `brew install espeak-ng`). No model file, no API key. | Robotic — intentionally so. The desk-toy aesthetic. | Free, local. |
| `piper` | Install `piper` binary + download an ONNX voice model + JSON metadata. ~50 MB per voice. | Competent neural. The middle option — much clearer than espeak-ng without an API bill. | Free, local. |
| `elevenlabs` | Set `ELEVENLABS_API_KEY` + (optionally) `elevenlabs_voice_id`. **Requires the Starter tier ($5/mo) or higher** — the free tier returns MP3 only, and the sidecar asks for raw PCM at 16 kHz so the firmware skips an MP3 decoder. | Human-grade. Indistinguishable from a recording. | Cloud API; per-character billing. |
| `edge_tts` | Install `edge-tts` (`pip install edge-tts`) **and `ffmpeg`**. No API key, no model file — but the service only ever returns MP3, so ffmpeg decodes it, and every call needs internet access. | Human-grade Mandarin out of the box (`zh-CN-XiaoxiaoNeural`); ~400 voices across ~40 locales. | Free, cloud. |

Example `.env`:

```sh
# espeak-ng (default) — robot voice, zero setup
SIDECAR_BEARER_TOKEN=...
ANTHROPIC_API_KEY=...
tts_provider=espeak_ng

# OR: piper — local neural
tts_provider=piper
piper_model_path=/home/operator/piper-voices/en_US-libritts_r-medium.onnx
piper_speaker_id=0   # optional, for multi-speaker models

# OR: elevenlabs — cloud neural
tts_provider=elevenlabs
ELEVENLABS_API_KEY=sk_...
elevenlabs_voice_id=21m00Tcm4TlvDq8ikWAM   # default: Rachel
elevenlabs_model_id=eleven_turbo_v2_5      # default: latency-optimised

# OR: edge_tts — cloud neural, Mandarin-friendly
tts_provider=edge_tts
edge_voice=zh-CN-XiaoxiaoNeural
```

The sidecar refuses to start on misconfig — e.g. `tts_provider=piper`
with no `piper_model_path`, or `tts_provider=elevenlabs` with no
api key — so a typo doesn't silently fall back to text-only.

If TTS fails per request (synthesis exception, ElevenLabs returns
401, piper binary missing), the sidecar still ships text + emotion
with `audio_url: null`. The firmware sees the null, skips the fetch
step, and the reply appears on screen with no audio. Watch the
sidecar logs for `TTSError(stage="...")` to diagnose.

For a self-hosted Japanese TTS engine the firmware drives **directly**
(no sidecar in the path), see [VoiceVox](voice-voicevox.md).

## Enable the wake word (optional)

Wake-word detection is local-only — Espressif ESP-SR `WakeNet` on the
ESP32-S3. The detector and the model ship inside the firmware image
(`crates/esp_sr_sys` vendors the official `libwakenet.a` plus the
packed `wn9` model registry); no SD-card model is needed.

### 1. Pick a model (optional)

Two packed `wn9` wake-word models ship with the firmware:

| `wake_word_model` | Wake phrase |
|---|---|
| `wn9_hiesp` (default) | "Hi, ESP" |
| `wn9_xiaotexiaote_tts2` | "小特小特" |

Empty (the default) selects `wn9_hiesp`. The registry lookup is a
substring match, so `wn9` also resolves.

The firmware has no model trainer — the two Espressif-packaged models
are what they are. If you need a custom phrase, the host-side tooling
is gone with the TFLM path; use `tools/kws-trainer/` only to evaluate
the old `.tflite` models.

A unit with `wake_word_enabled = false` still works — the wake task
parks; the sidecar still fires on `POST /listen`. The model is only
required for the hands-free path.

### 2. Flip the config flag

```ron
behavior: (
    wake_word_enabled: true,
    wake_word_model: "wn9_hiesp",   // packed model; "" = default
    // ... other behavior flags ...
)
```

- `wake_word_enabled` — falls back to `false` if the field is missing.
- `wake_word_model` — packed model directory name; empty (default)
  selects `wn9_hiesp`. Must be ≤ 32 bytes of `[A-Za-z0-9_]`; anything
  else is rejected by `PUT /settings` validation.

A successful boot logs something like:

```
INFO  wake-word: wakenet ready (model="wn9_hiesp", words=1, chunk=480 samples)
INFO  wake-word: phrase="Hi, ESP"
```

When the model fires, the log line is `wake-word: fired`.

## Verify

### Without the wake word

Smoke-test the sidecar leg first — it removes a moving part.

`$HTTP_TOKEN` below is the device-level bearer token configured as
`auth.token` in `STACKCHAN.RON` (distinct from `agent_sidecar_token`,
which the firmware presents to the sidecar). Drop the
`Authorization` header entirely if `auth.token` is empty.

```sh
curl -H "Authorization: Bearer $HTTP_TOKEN" \
     -H "Content-Type: application/json" \
     -d '{"duration_ms": 3000}' \
     http://stackchan.local/listen
```

The avatar should chirp, show the ear decorator, capture 3 s of
audio, then post it to the sidecar. The reply text lands in the
toast band; if the reply tagged an emotion, the face flips for ~2.5
seconds before returning to autonomous behavior.

### With the wake word

Reboot the unit, watch the defmt monitor for `wake-word: wakenet
ready`, then speak the wake phrase ("Hi, ESP" for the default model).
The path through the firmware is identical to the route-driven test
above — the wake-word detector fires the same
`RemoteCommand::StartListen` the HTTP route does.

The cooldown after a fire is 5 seconds (capture + 1 s padding), so
back-to-back triggers within that window are suppressed silently.

## Troubleshooting

| Symptom | First thing to check |
|---|---|
| `wake-word: disabled (enabled=false); idle` at boot | `wake_word_enabled` is `false`. |
| `wake-word: srmodels registry load failed` | Model registry allocation failed; check the heap-allocator log. |
| `wake-word: no packed model matching … in srmodels.bin` | `wake_word_model` names a model that isn't packed — use `wn9_hiesp` or `wn9_xiaotexiaote_tts2`. |
| `wake-word: WakeNet::new failed` | The model name resolved but the detector couldn't instantiate — usually a heap-allocator issue (see `esp_alloc` stats). |
| `wake-word: model chunk size … != framer 480` | Unpacked a model with a non-480-sample chunk; this build only supports the wn9 family. |
| Wake fires constantly on ambient noise | `WakeNet` is always in `Normal` mode; the wn9 models are tuned for ~0.6 threshold. If noise triggers it, reduce gain or check the mic for clipping. |
| Wake never fires on real utterances | Confirm the mic path works via `audio-debug`; then check the phrase matches the model ("Hi, ESP"). |
| `sidecar: link down` toast | Wi-Fi disconnected between the wake fire and the POST. Check the dashboard's network status. |
| `sidecar: post failed` toast | Sidecar unreachable, returned non-2xx, replied with malformed JSON, or the JSON body has no `text` field. Try `curl`ing the sidecar's `/healthz` directly and confirm the response includes a top-level `"text": "..."` key. |
| `sidecar: timed out` toast | Sidecar took longer than 15 s. Almost always means the LLM call upstream is slow; the firmware bound is fixed. |
| Avatar visibly listens but the reply never renders | Sidecar returned a 2xx but the body has no `text` field. The firmware drops the exchange and surfaces `sidecar: post failed`. |
| Audio capture sounds wrong / silent | Use the [UDP audio debug](audio-debug.md) stream to verify the microphone path independently of the sidecar. |

The firmware logs every fire and every failure via `defmt::info!` /
`defmt::warn!` over the USB-Serial-JTAG monitor. When something
breaks, `just reattach` is the fastest way to see what the device
saw without rebooting it.

## Security posture

Both legs are LAN-only and operator-trusted:

- The wake model runs entirely on-device; no audio leaves the unit
  until the wake fires (or `POST /listen` does).
- The sidecar POST is plain HTTP (no TLS) with optional bearer-token
  auth. Safe on a trusted LAN; never expose the sidecar to the open
  internet without a reverse proxy that terminates TLS and re-issues
  the bearer.
- The captured PCM does not stream — the firmware uploads it in one
  request at the end of the capture window.

Per-tenant or per-session policy belongs in the sidecar (where the
LLM and STT live). The firmware only ferries audio and renders the
reply.
