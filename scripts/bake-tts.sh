#!/usr/bin/env bash
#
# bake-tts.sh — regenerate verbal-phrase PCM from the manifest.
#
# Reads `crates/stackchan-tts/assets/manifest.toml` and writes raw
# 16 kHz / 16-bit / mono / little-endian PCM to
# `crates/stackchan-tts/assets/<locale>/<phrase_id>.pcm`.
#
# Pipeline per locale — see `ENGINE_FOR` below:
#   piper: Piper synthesises 22050 Hz / 16-bit / mono raw PCM on
#   stdout; sox resamples to 16 kHz.
#   edge:  Edge TTS (Microsoft's online service) writes MP3 — its only
#   output format — so ffmpeg decodes it to raw and trims the engine's
#   lead/tail silence.
# No WAV header at any step in either pipeline — matches the firmware
# audio task's I²S format so playback is decode-free.
#
# Piper voice models live under $PIPER_VOICE_DIR (defaults to
# ~/.local/share/piper). Piper needs the model downloaded once; Edge TTS
# needs no model but does need internet access at bake time. Locale →
# engine / voice mapping is at the top of this script — extend when
# adding locales.
#
# Usage:
#   scripts/bake-tts.sh                      # all locales × all phrases
#   scripts/bake-tts.sh en greeting          # one specific entry
#
# Prereqs, checked only for the engine a locale actually uses (errors
# out with install hints if missing):
#   piper  https://github.com/rhasspy/piper
#   sox    apt install sox / brew install sox
#   edge-tts   pip install edge-tts  (or: uv tool install edge-tts)
#   ffmpeg  apt install ffmpeg / brew install ffmpeg
#   python3 (toml parsing via stdlib `tomllib`)

set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
ASSETS="$ROOT/crates/stackchan-tts/assets"
MANIFEST="$ASSETS/manifest.toml"
PIPER_VOICE_DIR="${PIPER_VOICE_DIR:-$HOME/.local/share/piper}"

# Locale → bake engine. `piper` = local ONNX model, `edge` = Microsoft's
# Edge TTS web service. Extend when adding locales.
declare -A ENGINE_FOR=(
    [en]="piper"
    [ja]="piper"
    [zh]="edge"
)

# Locale → engine voice. Piper entries are ONNX model base-names under
# $PIPER_VOICE_DIR; Edge entries are `edge-tts --list-voices` names.
declare -A VOICE_FOR=(
    [en]="en_US-amy-medium"
    [ja]="ja_JP-test-medium"
    [zh]="zh-CN-XiaoxiaoNeural"
)

# Every baked phrase is peak-normalized to this level, matching the
# chirp tables' amplitude (8192) in `src/baked.rs`.
TARGET_PEAK_DBFS=-12
# Edge TTS pads short phrases with silence; samples quieter than this
# at either end are trimmed off.
EDGE_SILENCE_THRESHOLD="-55dB"

TMP_DIR=""
tmp_dir() {
    if [[ -z "$TMP_DIR" ]]; then TMP_DIR=$(mktemp -d); fi
    printf '%s' "$TMP_DIR"
}
cleanup() { [[ -n "$TMP_DIR" ]] && rm -rf "$TMP_DIR"; }
trap cleanup EXIT

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "bake-tts: '$1' not on PATH." >&2
        echo "  install: $2" >&2
        exit 1
    }
}

# ----- prereq checks -----
require_cmd python3 'python 3.11+ (stdlib tomllib)'

# Parse manifest into "<locale>\t<phrase>\t<text>" lines.
parse_manifest() {
    python3 - "$MANIFEST" <<'PY'
import sys
import tomllib
with open(sys.argv[1], "rb") as f:
    data = tomllib.load(f)
for phrase, locales in data.items():
    if not isinstance(locales, dict):
        continue
    for locale, text in locales.items():
        print(f"{locale}\t{phrase}\t{text}")
PY
}

# Render one entry. `$1` = locale, `$2` = phrase_id, `$3` = text.
bake_one() {
    local locale="$1" phrase="$2" text="$3"
    local engine="${ENGINE_FOR[$locale]:-}"
    local voice="${VOICE_FOR[$locale]:-}"
    if [[ -z "$engine" || -z "$voice" ]]; then
        echo "bake-tts: no bake engine / voice configured for locale '$locale'" >&2
        return 1
    fi
    local out_dir="$ASSETS/$locale"
    local out_path="$out_dir/$phrase.pcm"
    mkdir -p "$out_dir"

    case "$engine" in
        piper) bake_piper "$voice" "$text" "$out_path" ;;
        edge) bake_edge "$voice" "$text" "$out_path" ;;
        *)
            echo "bake-tts: unknown engine '$engine' for locale '$locale'" >&2
            return 1
            ;;
    esac

    local size
    size=$(stat -c %s "$out_path" 2>/dev/null || stat -f %z "$out_path")
    local samples=$((size / 2))
    local ms=$((samples * 1000 / 16000))
    printf "  %-8s  %-20s  %5d ms  %6d bytes  %s\n" \
        "$locale" "$phrase" "$ms" "$size" "$out_path"
}

# Piper: text on stdin, raw 22050 Hz / 16-bit / mono on stdout.
# sox: resample to 16 kHz, same bit-depth/channels, raw out.
# `gain -n -12` normalizes to -12 dBFS: Piper masters near full
# scale, which overdrives the CoreS3's 1 W speaker through the
# AW88298 boost into audible clipping. -12 dBFS matches the
# firmware's chirp tables (amplitude 8192 in stackchan-tts).
bake_piper() {
    local voice="$1" text="$2" out_path="$3"
    require_cmd piper "https://github.com/rhasspy/piper"
    require_cmd sox "apt install sox  (Linux) / brew install sox  (macOS)"
    local model_path="$PIPER_VOICE_DIR/$voice.onnx"
    if [[ ! -f "$model_path" ]]; then
        echo "bake-tts: voice model missing: $model_path" >&2
        echo "  download from https://github.com/rhasspy/piper/blob/master/VOICES.md" >&2
        return 1
    fi
    printf '%s' "$text" | piper \
        --model "$model_path" \
        --output_raw \
      | sox -t raw -r 22050 -e signed -b 16 -c 1 - \
            -t raw -r 16000 -e signed -b 16 -c 1 "$out_path" \
            gain -n "$TARGET_PEAK_DBFS"
}

# Edge TTS: `edge-tts` only ever requests MP3 (`audio-24khz-48kbitrate-
# mono-mp3`, hardcoded in `edge_tts/communicate.py`), so the MP3 goes
# through ffmpeg straight into raw 16 kHz / 16-bit / mono. ffmpeg then
# drops the engine's lead-in and trailing silence — a 2-character
# phrase comes back as 1.9 s of which ~1.4 s is silence — and applies
# the same -12 dBFS peak normalization the Piper path uses.
bake_edge() {
    local voice="$1" text="$2" out_path="$3"
    require_cmd edge-tts "pip install edge-tts  (or: uv tool install edge-tts)"
    require_cmd ffmpeg "apt install ffmpeg  (Linux) / brew install ffmpeg  (macOS)"

    local tmp; tmp=$(tmp_dir)
    local mp3="$tmp/edge.mp3" flat="$tmp/flat.raw" trimmed="$tmp/trimmed.raw"
    edge-tts --no-progress --voice "$voice" --text "$text" --write-media "$mp3"
    ffmpeg -y -v error -i "$mp3" -f s16le -ar 16000 -ac 1 "$flat"

    # Trim head and tail in one pass: reverse, strip the new head, flip
    # back. `start_silence` keeps a short ramp so the first consonant
    # isn't clipped by the threshold.
    local af="silenceremove=start_periods=1:start_silence=0.02:start_threshold=$EDGE_SILENCE_THRESHOLD,areverse,silenceremove=start_periods=1:start_silence=0.02:start_threshold=$EDGE_SILENCE_THRESHOLD,areverse"
    ffmpeg -y -v error -f s16le -ar 16000 -ac 1 -i "$flat" -af "$af" \
        -f s16le -ar 16000 -ac 1 "$trimmed"

    local gain_db
    gain_db=$(peak_gain_db "$trimmed")
    ffmpeg -y -v error -f s16le -ar 16000 -ac 1 -i "$trimmed" \
        -af "volume=${gain_db}dB" -f s16le -ar 16000 -ac 1 "$out_path"
}

# Print the dB gain that moves the file's peak sample to
# $TARGET_PEAK_DBFS. Stdlib only; exits non-zero on silent output so a
# failed bake never commits a flat clip.
peak_gain_db() {
    python3 - "$1" "$TARGET_PEAK_DBFS" <<'PY'
import math
import struct
import sys

data = open(sys.argv[1], "rb").read()
n = len(data) // 2
if n == 0:
    sys.exit("bake-tts: engine produced no audio")
peak = max((abs(s) for s in struct.unpack(f"<{n}h", data)), default=0)
if peak == 0:
    sys.exit("bake-tts: engine produced silent audio")
target = 32768 * 10 ** (float(sys.argv[2]) / 20.0)
print(f"{20 * math.log10(target / peak):+.2f}")
PY
}

# ----- main -----
echo "bake-tts: reading $MANIFEST"

if [[ $# -eq 2 ]]; then
    # Single-entry mode: locale + phrase.
    locale="$1"
    phrase="$2"
    line=$(parse_manifest | awk -F'\t' -v l="$locale" -v p="$phrase" \
        '$1 == l && $2 == p { print; exit }')
    if [[ -z "$line" ]]; then
        echo "bake-tts: no manifest entry for $locale/$phrase" >&2
        exit 1
    fi
    IFS=$'\t' read -r _l _p text <<<"$line"
    bake_one "$locale" "$phrase" "$text"
elif [[ $# -eq 0 ]]; then
    # Full bake.
    while IFS=$'\t' read -r locale phrase text; do
        bake_one "$locale" "$phrase" "$text"
    done < <(parse_manifest)
else
    echo "usage: $0 [<locale> <phrase>]" >&2
    exit 1
fi

echo "bake-tts: done. Commit the regenerated .pcm files alongside any manifest changes."
