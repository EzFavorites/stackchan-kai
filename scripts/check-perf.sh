#!/usr/bin/env bash
# check-perf.sh — steady-state performance / health guard for a soak log.
#
# Complements `check-boot.sh` (boot golden lines + unexpected WARN/ERROR):
# this script reads the throttled perf probe lines emitted while the firmware
# runs and fails when a metric crosses its threshold. It works on any saved
# log (`SCFMR_LOG=/tmp/scfmr.log just verify-perf`), so a soak captured with
# `just fmr-agent` can be re-checked offline at any time.
#
# Always-on invariants (independent of probes):
#   - no `wake-word: lagged` warnings
#   - no PANIC / panicked lines
#   - no `head: read_pose timed out` / response-error lines
#   - no `watchdog: channel '...' silent` warnings
#
# Probe windows (skipped with a note when a probe is absent — e.g. after the
# temporary perf probes are compiled out again):
#   wake-word: consuming audio ...  detect_us_avg, wait_max_us, msgs,
#                                   chunks (only windows with gated=0)
#   render: perf ...                draw_us_avg, blit_us_avg, loop_ms_avg
#                                   (r13+ breakdown fields, informational:
#                                   blit_active_us_avg, blit_spi_us_avg,
#                                   blit_yield_us_avg, blit_bands_avg,
#                                   blit_bytes_avg, blit_txn_avg)
#   camera: perf ...                tracker_us_avg, cascade_slice_max_us,
#                                   frame_ms, cascade_slices
#   imu: perf ...                   period_ms_avg, read_max_us
#
# Warm-up: probe windows stamped before WARMUP_MS (default 20000 ms) are
# skipped. Boot, Wi-Fi connect, and the first full-frame blit are transient
# by design; invariants (above) still scan the entire log.
#
# Thresholds are calibrated against r11–r13 camera-off soaks (2026-12-21):
#   wake wait_max_us steady p50≈168 ms / max≈175 ms (audio publish cadence)
#   gated windows (sleep/TX) are excluded from wait_max: their chunk waits
#   run to the ~254 ms gate timeout by design
#   render blit p50 22.1→13.2 ms, p99≈31 ms, max≈35 ms; draw p95≈15–19 ms, max≈46 ms
#   imu read_max steady p50≈4.6 ms, p95≈14 ms; rare 45–70 ms single-read
#   stalls appear on every long run (defmt/USB-serial-JTAG backpressure)
# Override from the environment, e.g.
#   MAX_DRAW_US=12000 MAX_WAKE_WAIT_US=20000 just verify-perf
# or disable warm-up with WARMUP_MS=0.
#
# Usage:
#   SCFMR_LOG=/tmp/scfmr.log just verify-perf
#   bash scripts/check-perf.sh /tmp/scfmr-r11.log
set -euo pipefail

usage() {
    sed -n '2,44p' "$0" | sed -E 's/^# ?//'
}

case "${1:-}" in
    -h|--help) usage; exit 0 ;;
esac

LIVE="${1:-${SCFMR_LOG:-/tmp/scfmr.log}}"

WARMUP_MS="${WARMUP_MS:-20000}"
MAX_WAKE_DETECT_US="${MAX_WAKE_DETECT_US:-20000}"
MAX_WAKE_WAIT_US="${MAX_WAKE_WAIT_US:-250000}"
MIN_WAKE_MSGS="${MIN_WAKE_MSGS:-95}"
MIN_WAKE_CHUNKS="${MIN_WAKE_CHUNKS:-55}"
MAX_DRAW_US="${MAX_DRAW_US:-60000}"
MAX_BLIT_US="${MAX_BLIT_US:-50000}"
MAX_LOOP_MS="${MAX_LOOP_MS:-60}"
MAX_TRACKER_US="${MAX_TRACKER_US:-20000}"
MAX_CASCADE_SLICE_US="${MAX_CASCADE_SLICE_US:-10000}"
MAX_FRAME_MS="${MAX_FRAME_MS:-250}"
MAX_IMU_PERIOD_MS="${MAX_IMU_PERIOD_MS:-15}"
MAX_IMU_READ_US="${MAX_IMU_READ_US:-80000}"

if [ -t 1 ]; then
    G=$'\033[32m'; Y=$'\033[33m'; R=$'\033[31m'; N=$'\033[0m'
else
    G=""; Y=""; R=""; N=""
fi

if [ ! -f "$LIVE" ]; then
    echo "${R}check-perf:${N} no log at $LIVE — flash first or pass a path" >&2
    exit 1
fi

fails=0
warns=0
fail() { printf "  %s✗%s %s\n" "$R" "$N" "$1"; fails=$((fails + 1)); }
warn() { printf "  %s!%s %s\n" "$Y" "$N" "$1"; warns=$((warns + 1)); }
pass() { printf "  %s✓%s %s\n" "$G" "$N" "$1"; }

# Extract `key=123` from a log line (first occurrence), empty if absent.
field() {
    local line="$1" key="$2" val
    val=$(printf '%s\n' "$line" | grep -oE "(^| )${key}=[0-9]+" | head -1 | cut -d= -f2 || true)
    printf '%s' "$val"
}

count_lines() {
    local pat="$1" n
    n=$(grep -cE "$pat" "$LIVE" || true)
    printf '%s' "${n:-0}"
}

# Leading defmt timestamp in milliseconds (`12345 ms [INFO ] ...`); empty
# when the line has no timestamp prefix.
stamp_ms() {
    printf '%s\n' "$1" | sed -nE 's/^([0-9]+) ms .*/\1/p' | head -1
}

# True when a probe line falls inside the warm-up skip window. Lines without
# a parseable timestamp are never skipped.
in_warmup() {
    local t
    t=$(stamp_ms "$1")
    [ -n "$t" ] && [ "$t" -lt "$WARMUP_MS" ]
}

echo "check-perf: $LIVE (warmup ${WARMUP_MS} ms skipped for probe windows)"
echo

echo "Invariants:"
n=$(count_lines "wake-word: lagged")
if [ "$n" -eq 0 ]; then pass "wake-word: lagged = 0"; else fail "wake-word: lagged ×$n"; fi

n=$(count_lines "PANIC|panicked")
if [ "$n" -eq 0 ]; then pass "no PANIC lines"; else fail "PANIC/panicked ×$n"; fi

n=$(count_lines "read_pose timed out|read_pose response error|MalformedResponse")
if [ "$n" -eq 0 ]; then pass "head read_pose errors = 0"; else fail "head read_pose error/timeout ×$n"; fi

n=$(count_lines "watchdog: channel")
if [ "$n" -eq 0 ]; then pass "watchdog silent-channel warnings = 0"; else fail "watchdog silent-channel warnings ×$n"; fi

echo
echo "Probe windows:"

# --- wake-word: consuming audio -------------------------------------------
wake_lines=$(grep -E "wake-word: consuming audio" "$LIVE" || true)
if [ -z "$wake_lines" ]; then
    echo "  - wake-word probe absent (skipped)"
else
    n_total=0; max_detect=0; max_wait=0; bad_msgs=0; bad_chunks=0
    ungated=0; min_chunks_seen=""
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        in_warmup "$line" && continue
        msgs=$(field "$line" msgs); chunks=$(field "$line" chunks)
        detect=$(field "$line" detect_us_avg); wait_max=$(field "$line" wait_max_us)
        gated=$(field "$line" gated); gated="${gated:-0}"
        # First window (seq=0) is boot warm-up with msgs=1; skip it.
        [ "${msgs:-0}" -le 5 ] && continue
        n_total=$((n_total + 1))
        [ "$detect" -gt "$max_detect" ] && max_detect=$detect
        # Gated windows (operator sleep / TX playback) deliberately skip
        # detection and call `framer.reset()` on each frame. chunk waits
        # then run to the gate's timeout (~254 ms) instead of the audio
        # publish cadence (~168 ms), so counting them in the steady-state
        # wait_max would flag a false regression. The gated windows still
        # count toward `n_total` and are excluded from the msgs/chunks
        # invariants below; apply the same exclusion here.
        if [ "$gated" -eq 0 ]; then
            [ "$wait_max" -gt "$max_wait" ] && max_wait=$wait_max
            ungated=$((ungated + 1))
            if [ "$msgs" -lt "$MIN_WAKE_MSGS" ]; then bad_msgs=$((bad_msgs + 1)); fi
            if [ "$chunks" -lt "$MIN_WAKE_CHUNKS" ]; then bad_chunks=$((bad_chunks + 1)); fi
            if [ -z "$min_chunks_seen" ] || [ "$chunks" -lt "$min_chunks_seen" ]; then
                min_chunks_seen=$chunks
            fi
        fi
    done <<< "$wake_lines"
    if [ "$n_total" -eq 0 ]; then
        echo "  - wake-word probe has no steady windows (skipped)"
    else
        if [ "$max_detect" -le "$MAX_WAKE_DETECT_US" ]; then
            pass "wake detect_us_avg max=$max_detect µs (≤ $MAX_WAKE_DETECT_US)"
        else
            fail "wake detect_us_avg max=$max_detect µs > $MAX_WAKE_DETECT_US"
        fi
        if [ "$max_wait" -le "$MAX_WAKE_WAIT_US" ]; then
            pass "wake wait_max_us max=$max_wait µs (≤ $MAX_WAKE_WAIT_US)"
        else
            fail "wake wait_max_us max=$max_wait µs > $MAX_WAKE_WAIT_US"
        fi
        if [ "$ungated" -gt 0 ]; then
            if [ "$bad_msgs" -eq 0 ] && [ "$bad_chunks" -eq 0 ]; then
                pass "wake ungated windows=$ungated, msgs ≥$MIN_WAKE_MSGS, min chunks=$min_chunks_seen (≥ $MIN_WAKE_CHUNKS)"
            else
                fail "wake ungated windows bad: msgs<${MIN_WAKE_MSGS} ×$bad_msgs, chunks<${MIN_WAKE_CHUNKS} ×$bad_chunks"
            fi
        else
            warn "wake-word was gated for every steady window (sleeping or playing?)"
        fi
    fi
fi

# --- render: perf ---------------------------------------------------------
render_lines=$(grep -E "render: perf" "$LIVE" || true)
if [ -z "$render_lines" ]; then
    echo "  - render probe absent (skipped)"
else
    n_total=0; max_draw=0; max_blit=0; max_loop=0
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        in_warmup "$line" && continue
        draw=$(field "$line" draw_us_avg); blit=$(field "$line" blit_us_avg); loop=$(field "$line" loop_ms_avg)
        n_total=$((n_total + 1))
        [ "${draw:-0}" -gt "$max_draw" ] && max_draw=$draw
        [ -n "$blit" ] && [ "$blit" -gt "$max_blit" ] && max_blit=$blit
        [ -n "$loop" ] && [ "$loop" -gt "$max_loop" ] && max_loop=$loop
    done <<< "$render_lines"
    if [ "$max_draw" -le "$MAX_DRAW_US" ]; then
        pass "render draw_us_avg max=$max_draw µs (≤ $MAX_DRAW_US), windows=$n_total"
    else
        fail "render draw_us_avg max=$max_draw µs > $MAX_DRAW_US"
    fi
    if [ "$max_blit" -le "$MAX_BLIT_US" ]; then
        pass "render blit_us_avg max=$max_blit µs (≤ $MAX_BLIT_US)"
    else
        fail "render blit_us_avg max=$max_blit µs > $MAX_BLIT_US"
    fi
    if [ "$max_loop" -le "$MAX_LOOP_MS" ]; then
        pass "render loop_ms_avg max=$max_loop ms (≤ $MAX_LOOP_MS)"
    else
        fail "render loop_ms_avg max=$max_loop ms > $MAX_LOOP_MS"
    fi
fi

# --- camera: perf ---------------------------------------------------------
camera_lines=$(grep -E "camera: perf" "$LIVE" || true)
if [ -z "$camera_lines" ]; then
    echo "  - camera probe absent (skipped)"
else
    n_total=0; max_tracker=0; max_frame=0; max_slice=0; bad_slices=0
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        in_warmup "$line" && continue
        tracker=$(field "$line" tracker_us_avg); frame=$(field "$line" frame_ms)
        slice=$(field "$line" cascade_slice_max_us)
        n=$(field "$line" cascade_n); slices=$(field "$line" cascade_slices)
        n_total=$((n_total + 1))
        [ "${tracker:-0}" -gt "$max_tracker" ] && max_tracker=$tracker
        [ "${frame:-0}" -gt "$max_frame" ] && max_frame=$frame
        if [ -n "$slice" ]; then
            [ "$slice" -gt "$max_slice" ] && max_slice=$slice
            if [ "${n:-0}" -gt 0 ] && [ "${slices:-0}" -eq 0 ]; then
                bad_slices=$((bad_slices + 1))
            fi
        fi
    done <<< "$camera_lines"
    if [ "$max_tracker" -le "$MAX_TRACKER_US" ]; then
        pass "camera tracker_us_avg max=$max_tracker µs (≤ $MAX_TRACKER_US), windows=$n_total"
    else
        fail "camera tracker_us_avg max=$max_tracker µs > $MAX_TRACKER_US"
    fi
    if [ "$max_frame" -le "$MAX_FRAME_MS" ]; then
        pass "camera frame_ms max=$max_frame ms (≤ $MAX_FRAME_MS)"
    else
        fail "camera frame_ms max=$max_frame ms > $MAX_FRAME_MS"
    fi
    if grep -q "cascade_slice_max_us" <<< "$camera_lines"; then
        if [ "$max_slice" -le "$MAX_CASCADE_SLICE_US" ] && [ "$bad_slices" -eq 0 ]; then
            pass "camera cascade_slice_max_us max=$max_slice µs (≤ $MAX_CASCADE_SLICE_US)"
        else
            fail "camera cascade_slice_max_us max=$max_slice µs (> $MAX_CASCADE_SLICE_US) / cascade with 0 slices ×$bad_slices"
        fi
    else
        echo "  - camera cascade slice fields absent (older probe; skipped)"
    fi
fi

# --- imu: perf ------------------------------------------------------------
imu_lines=$(grep -E "imu: perf" "$LIVE" || true)
if [ -z "$imu_lines" ]; then
    echo "  - imu probe absent (skipped)"
else
    n_total=0; max_period=0; max_read=0
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        in_warmup "$line" && continue
        period=$(field "$line" period_ms_avg); rmax=$(field "$line" read_max_us)
        n_total=$((n_total + 1))
        [ "${period:-0}" -gt "$max_period" ] && max_period=$period
        [ "${rmax:-0}" -gt "$max_read" ] && max_read=$rmax
    done <<< "$imu_lines"
    if [ "$max_period" -le "$MAX_IMU_PERIOD_MS" ]; then
        pass "imu period_ms_avg max=$max_period ms (≤ $MAX_IMU_PERIOD_MS), windows=$n_total"
    else
        fail "imu period_ms_avg max=$max_period ms > $MAX_IMU_PERIOD_MS"
    fi
    if [ "$max_read" -le "$MAX_IMU_READ_US" ]; then
        pass "imu read_max_us max=$max_read µs (≤ $MAX_IMU_READ_US)"
    else
        fail "imu read_max_us max=$max_read µs > $MAX_IMU_READ_US"
    fi
fi

echo
if [ "$fails" -gt 0 ]; then
    printf "%scheck-perf: FAIL — %d failure(s), %d warning(s).%s\n" "$R" "$fails" "$warns" "$N" >&2
    exit 1
fi
printf "%scheck-perf: PASS%s (%d warning(s))\n" "$G" "$N" "$warns"
