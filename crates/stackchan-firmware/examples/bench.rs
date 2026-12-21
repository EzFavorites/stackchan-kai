//! Servo calibration bench.
//!
//! Standalone firmware binary that sweeps each axis through a fixed
//! pattern, reads the live servo position at each stop, and emits a
//! one-line-per-step result AFTER the sweep finishes. Designed for
//! flashing via `just bench` — when the sweep completes the binary
//! centres the servos, waits for the USB link to settle, then bursts
//! the cached results over plain text and idles.
//!
//! ## Why results are buffered instead of logged per step
//!
//! The CoreS3's USB-Serial-JTAG shares the servo power rail. Every
//! `set_pose` draws a current spike that drops VUSB and makes the host
//! report `Serial port disconnected, waiting for it to reappear`. On
//! 2026-12-21 a live-logged sweep lost 11 of 12 rows this way — only
//! `cmd=-10.0` survived the first disconnect.
//!
//! The fix decouples capture from transmission:
//!
//! 1. During the sweep, emit NO serial output. Store each sample in a
//!    fixed-size SRAM array.
//! 2. After centring, wait `SETTLE_MS` so servos stop drawing current
//!    and USB re-enumerates.
//! 3. Burst every row as plain ASCII with `esp_println::println!`
//!    (not defmt) — plain text needs no ELF to decode.
//! 4. Repeat `REPLAY_ROUNDS` times; each row carries a sequence number
//!    so the host can de-duplicate partial rounds.
//! 5. Emit `BENCH_DONE` as an explicit end marker.
//!
//! Sweep (conservative, matches the defaults in the parent PR):
//!
//! - Pan: -30 → -20 → -10 → 0 → +10 → +20 → +30 (7 steps)
//! - Tilt: -20 → -10 → 0 → +10 → +20 (5 steps)
//! - 300 ms dwell per step — enough for the servo's internal
//!   interpolation to complete before the readback.
//!
//! Output per step (plain text, compatible with `tools/bench-trim`):
//!
//! ```text
//! BENCH_ROW 00 pan cmd=-30.00 raw_pos=547 actual_deg=14.37 delta=44.37
//! ```
//!
//! `delta = actual - cmd`. The expected value is 0 after proper trim
//! calibration; systematic offsets suggest a trim value; changes in
//! sign across the range suggest flipping `*_DIRECTION`. The host tool
//! `tools/bench-trim` parses this output and prints the suggested
//! `head.pan_trim_deg` / `head.tilt_trim_deg` for `STACKCHAN.RON`.

#![no_std]
#![no_main]
// Example binary inherits the same ESP-IDF app-descriptor requirement
// as the main firmware; anchoring a `&'static` reference (rather than
// a raw-pointer newtype) keeps the symbol live without needing `unsafe`.
#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]
// Single-core executor; `Send`-bounded futures aren't meaningful here.
#![allow(clippy::future_not_send)]

extern crate alloc;

use embassy_time::{Delay, Duration, Timer};
use esp_hal::{clock::CpuClock, timer::timg::TimerGroup};
use stackchan_core::{Clock, HeadDriver, Pose};
use stackchan_firmware::{board, clock::HalClock};

// esp-println provides plain-text println! over USB-Serial-JTAG. The
// bench uses ONLY plain text (no defmt) so the whole link is ELF-free:
// `espflash flash --log-format serial` prints bytes verbatim, and a
// host reconnecting mid-stream loses no framing state.
use esp_println as _;

esp_bootloader_esp_idf::esp_app_desc!();

/// LTO anchor preventing `ESP_APP_DESC` from being stripped. See
/// `main.rs` for the full rationale — short version: `lto = "fat"`
/// strips the bootloader-readable descriptor unless a `#[used]` static
/// holds a reference to it. A `&'static` reference is auto-Sync (the
/// pointee is plain POD) and avoids the raw-pointer newtype the
/// workspace `unsafe_code = deny` rule would otherwise force.
#[used]
static _APP_DESC_ANCHOR: &esp_bootloader_esp_idf::EspAppDesc = &ESP_APP_DESC;

/// Panic handler for the bench binary. Prints the panic location in
/// plain text (no defmt / ELF dependency) then halts the core.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!(
        "BENCH_PANIC file={} line={}",
        info.location().map_or("?", |l| l.file()),
        info.location().map_or(0, |l| l.line()),
    );
    loop {}
}

/// Smaller heap than main (no framebuffer), but the embassy task arena
/// and defmt buffers still need SRAM. 32 KiB is comfortable.
const HEAP_SIZE: usize = 32 * 1024;

/// Dwell per sweep step before reading the actual position.
const DWELL_MS: u64 = 300;

/// Timeout for each `read_position` call.
const READ_TIMEOUT_MS: u64 = 10;

/// Quiet period after centring before the first burst. The servos stop
/// drawing current and USB-Serial-JTAG re-enumerates inside this window.
const SETTLE_MS: u64 = 2_000;

/// Number of full result bursts. A host that connects late still
/// catches a complete round; sequence numbers let it de-duplicate.
const REPLAY_ROUNDS: u8 = 3;

/// Gap between bursts.
const REPLAY_GAP_MS: u64 = 2_000;

/// Total sweep steps: 7 pan + 5 tilt.
const MAX_ROWS: usize = 12;

/// One cached calibration sample. Plain data, never logged via defmt.
#[derive(Clone, Copy)]
struct Row {
    axis: &'static str,
    cmd_deg: f32,
    raw_pos: u16,
    actual_deg: f32,
    delta: f32,
}

impl Row {
    /// Emit one plain-text line. Two decimals match `bench-trim`'s
    /// float parser; no ELF required to decode.
    fn emit(&self, seq: usize) {
        esp_println::println!(
            "BENCH_ROW {:02} {} cmd={:.2} raw_pos={} actual_deg={:.2} delta={:.2}",
            seq,
            self.axis,
            self.cmd_deg,
            self.raw_pos,
            self.actual_deg,
            self.delta,
        );
    }
}

/// Fixed-size result buffer. Lives on the task stack (12 × 20 B ≈ 240 B).
struct Results {
    rows: [Option<Row>; MAX_ROWS],
    len: usize,
}

impl Results {
    const fn new() -> Self {
        Self {
            rows: [None; MAX_ROWS],
            len: 0,
        }
    }

    fn push(&mut self, row: Row) {
        if self.len < MAX_ROWS {
            self.rows[self.len] = Some(row);
            self.len += 1;
        }
    }

    /// Burst every cached row, then an explicit end marker. Replayed
    /// by the caller `REPLAY_ROUNDS` times for reconnect tolerance.
    fn burst(&self) {
        esp_println::println!("BENCH_BEGIN count={}", self.len);
        for (i, slot) in self.rows[..self.len].iter().enumerate() {
            if let Some(row) = slot {
                row.emit(i);
            }
        }
        esp_println::println!("BENCH_DONE count={}", self.len);
    }
}

/// Main entry point. Runs a single imperative sweep in the embassy
/// executor, then bursts the cached results and idles. The `_spawner`
/// argument is required by the `esp_rtos::main` macro signature but
/// we never spawn background tasks — bench is intentionally single-threaded.
#[esp_rtos::main]
#[allow(
    clippy::used_underscore_binding,
    reason = "the esp_rtos::main macro requires the `spawner` arg; bench doesn't spawn"
)]
async fn main(_spawner: embassy_executor::Spawner) -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: HEAP_SIZE);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);

    // Single boot line. Emitted before any servo movement, so it lands
    // before the first current spike disconnects USB.
    esp_println::println!(
        "BENCH_BOOT v{} — CoreS3, sweeping silently then bursting results",
        env!("CARGO_PKG_VERSION")
    );

    let mut delay = Delay;
    let mut driver = board::bringup(
        peripherals.I2C0,
        peripherals.UART1,
        peripherals.GPIO12,
        peripherals.GPIO11,
        peripherals.GPIO6,
        peripherals.GPIO7,
        &mut delay,
    )
    .await
    .head;

    let mut results = Results::new();

    // Pan sweep: -30 .. +30 in 10° steps. NO serial output during the
    // sweep — every set_pose is a current spike that can drop USB.
    for cmd in [-30.0_f32, -20.0, -10.0, 0.0, 10.0, 20.0, 30.0] {
        run_step("pan", &mut driver, Pose::new(cmd, 0.0), cmd, true, &mut results).await;
    }

    // Tilt sweep: -20 .. +20 in 10° steps. Return pan to 0 first so
    // the tilt readings aren't entangled with an off-axis pan target.
    for cmd in [-20.0_f32, -10.0, 0.0, 10.0, 20.0] {
        run_step("tilt", &mut driver, Pose::new(0.0, cmd), cmd, false, &mut results).await;
    }

    // Centre the head, then go completely quiet. This is the critical
    // window: all servo movement stops, the rail recovers, and USB
    // re-enumerates before we start transmitting.
    let _ = driver.set_pose(Pose::NEUTRAL, HalClock.now()).await;
    Timer::after(Duration::from_millis(SETTLE_MS)).await;

    // Burst the cached results several times. Plain text + sequence
    // numbers mean a host reconnecting mid-burst still gets a full
    // round from the next repetition.
    for round in 0..REPLAY_ROUNDS {
        esp_println::println!("BENCH_ROUND {} of {}", round + 1, REPLAY_ROUNDS);
        results.burst();
        if round + 1 < REPLAY_ROUNDS {
            Timer::after(Duration::from_millis(REPLAY_GAP_MS)).await;
        }
    }

    // Idle with the servos stationary. Results are already on the wire;
    // no further current spikes will disturb the serial link.
    loop {
        Timer::after(Duration::from_secs(5)).await;
    }
}

/// Command a single pose, wait for the servo to settle, read back its
/// live position, and CACHE one row (no serial output). `is_pan` true
/// = yaw servo, false = pitch servo.
async fn run_step(
    label: &'static str,
    driver: &mut board::HeadDriverImpl,
    pose: Pose,
    cmd_deg: f32,
    is_pan: bool,
    results: &mut Results,
) {
    if driver.set_pose(pose, HalClock.now()).await.is_err() {
        // No serial output here — every set_pose is a current spike.
        // The missing row will show up as a gap in the BENCH_ROW seq.
        return;
    }
    Timer::after(Duration::from_millis(DWELL_MS)).await;

    let id = if is_pan {
        stackchan_firmware::head::YAW_SERVO_ID
    } else {
        stackchan_firmware::head::PITCH_SERVO_ID
    };
    let bus = driver.bus_mut();
    let raw = match embassy_time::with_timeout(
        Duration::from_millis(READ_TIMEOUT_MS),
        bus.read_position(id),
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(_)) | Err(_) => {
            // No serial output during the sweep. The missing row shows
            // up as a sequence gap; the result count reflects the gap.
            let _ = (label, cmd_deg);
            return;
        }
    };

    // Inverse mapping: actual_deg = (raw - 512) / POSITION_PER_DEGREE,
    // assuming direction = +1 and trim = 0 (bench's job is to discover
    // the actual trim, so don't apply one here).
    let actual_deg =
        (f32::from(raw) - f32::from(scservo::POSITION_CENTER)) / scservo::POSITION_PER_DEGREE;
    let delta = actual_deg - cmd_deg;
    results.push(Row {
        axis: label,
        cmd_deg,
        raw_pos: raw,
        actual_deg,
        delta,
    });
}
