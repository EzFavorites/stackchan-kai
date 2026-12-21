//! StackChan firmware for the M5Stack CoreS3.
//!
//! Boot sequence: esp-hal init → internal SRAM + PSRAM heaps registered
//! with `esp_alloc` → esp-rtos embassy → AXP2101 LDOs → AW9523 drives the
//! board-level enables and pulses LCD reset → SPI2 + ILI9342C via mipidsi.
//! Main then spawns a ~30 FPS
//! embassy task that runs the full modifier stack
//! (`EmotionCycle` → `StyleFromEmotion` → `Blink` → `Breath` → `IdleDrift`)
//! against an `Avatar`, draws into a PSRAM-backed framebuffer, and
//! blits the whole frame to the LCD in one `fill_contiguous` call.
//! Main drops into a heartbeat loop so "render task alive" and "main
//! alive" show up as separate signals in the defmt log.

#![no_std]
#![no_main]
// Firmware main is the hardware boundary: init failures can't be bubbled
// to a caller, so `panic!` IS the error-handling layer. The workspace-wide
// `panic`/`expect`/`unwrap` lints are a library-code rule; they don't
// fit at the top of a `#[no_main]` binary.
#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]
// embassy tasks are polled on fixed cores (core 0 executor + the
// wake-word/camera core 1 executor); `Send`-bounded futures aren't
// meaningful across cooperative embassy task boundaries here. The
// nursery lint fires on every task.
#![allow(clippy::future_not_send)]

extern crate alloc;

use stackchan_firmware::{
    ambient, audio, ble, board, body_touch, camera, clock, event_log, framebuffer, head, imu, ir,
    leds, net, power, sd_spi, sleep, storage, toast, touch, tracking_trace, wallclock, watchdog,
};

use board::{HeadDriverImpl, SharedI2c};
use clock::HalClock;
use core::cell::RefCell;
use core::num::NonZeroU32;
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_executor::Spawner;
use embassy_time::{Delay, Duration, Timer};
use embedded_graphics::{
    Drawable,
    draw_target::DrawTarget,
    geometry::{Point as EgPoint, Size},
    mono_font::{MonoTextStyle, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    pixelcolor::raw::RawU16,
    primitives::{Primitive, PrimitiveStyleBuilder, Rectangle},
    text::{Alignment, Text},
};
// `RefCellDevice` shares the SPI2 bus between the LCD and the SD card
// client. The LCD blit runs on the core-0 executor and every SPI
// transaction there is synchronous, so the `RefCell` borrow cannot be
// re-entered while held; SD I/O also lives on core 0 (boot / PUT
// /settings only).
// `SpiDevice` is the sync SPI contract mipidsi drives.
use embedded_hal::spi::{ErrorType, Operation, SpiDevice};
use embedded_hal_bus::spi::RefCellDevice;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    gpio::{Flex, InputSignal, Level, Output, OutputConfig},
    interrupt::software::SoftwareInterruptControl,
    rng::Rng,
    spi::{
        Mode as SpiMode,
        master::{Config as SpiConfig, Spi},
    },
    system::Stack,
    time::Rate,
    timer::timg::{MwdtStage, TimerGroup, Wdt},
};
use framebuffer::{Framebuffer, HEIGHT as FB_HEIGHT, WIDTH as FB_WIDTH};
use mipidsi::{
    Builder, NoResetPin,
    interface::SpiInterface,
    models::ILI9342CRgb565,
    options::{ColorInversion, ColorOrder},
};
use stackchan_core::{
    Attention, BAND_COUNT, BAND_ROWS, Clock, Director, DirtyBands, Entity, Face, HeadDriver,
    LedFrame, Modifier, RemoteCommand, Skill,
    modifiers::{
        AttentionFromTracking, BatteryOverlayFromPerception, Blink, Breath, BubbleExpiry,
        DancePlayer, DecoratorExpiry, DecoratorFromBodyTouch, DecoratorFromEmotion,
        DecoratorFromListening, DecoratorFromLoud, DecoratorFromShake, DecoratorFromThinking,
        DormancyFromActivity, EmotionCycle, EmotionFromAmbient, EmotionFromBattery,
        EmotionFromIntent, EmotionFromRemote, EmotionFromTouch, EmotionFromVoice,
        GazeFromAttention, HeadFromAttention, HeadFromBodyGesture, HeadFromEmotion, HeadFromIntent,
        IdleDrift, IdleHeadDrift, IdleMicroExpression, IntentFromBodyTouch, IntentFromLoud,
        LostTargetSearch, MicrosaccadeFromAttention, MouthFromAudio, RemoteCommandModifier,
        Soliloquy, StyleFromEmotion, StyleFromIntent, StyleFromMood,
    },
    render_leds,
    skills::{Handling, Listening, Petting},
    voice::{ChirpKind, PhraseId, Utterance},
};
use static_cell::StaticCell;

// esp-println registers a `#[defmt::global_logger]` that writes
// defmt-encoded bytes to the USB-Serial-JTAG peripheral. Importing for
// side effects only — no init call needed.
use esp_println as _;

// defmt 1.0 requires a timestamp provider linked into the binary.
// Embassy's `Instant::now()` reads the timer driver that esp-rtos has
// already started by the time the first log macro fires.
defmt::timestamp!("{=u64} ms", embassy_time::Instant::now().as_millis());

// The ESP-IDF second-stage bootloader reads an `app_desc` struct at a
// fixed offset; the macro emits one in a dedicated linker section.
esp_bootloader_esp_idf::esp_app_desc!();

/// LTO anchor for `ESP_APP_DESC`.
///
/// The macro above emits `pub static ESP_APP_DESC` without `#[used]`, so
/// `lto = "fat"` strips it and espflash refuses the image. Anchoring a
/// `&'static` reference in a `#[used]` static keeps the symbol live in
/// `.rodata_desc.appdesc` without any raw pointer or `unsafe impl Sync`
/// (`EspAppDesc` is plain POD, so the reference is auto-Sync).
#[used]
static _APP_DESC_ANCHOR: &esp_bootloader_esp_idf::EspAppDesc = &ESP_APP_DESC;

/// Panic handler. Records the panic into the persistent crash latch,
/// increments the RTC-backed crash streak, then soft-resets.
///
/// Reset (rather than halting) keeps the device reachable: a halt leaves
/// the chip parked with no HTTP and no USB until a human intervenes —
/// the exact failure mode that made bench calibration unrecoverable.
/// The reboot-loop risk is handled at boot time instead: [`boot_state`]
/// counts consecutive panics and, after `CRASH_STREAK_LIMIT`, comes up
/// in Recovery mode with the risky subsystems gated off. So a
/// deterministic boot-time panic resets a bounded number of times, then
/// lands in a state where the operator can still reach it over HTTP.
///
/// The latch is written *before* the reset; RTC fast RAM survives, so the
/// next boot's `crash::consume_latch()` still delivers the snapshot to
/// `/sd/CRASH.LOG`.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    defmt::error!("panic: {}", defmt::Display2Format(info));
    stackchan_firmware::crash::record_panic(info);
    stackchan_firmware::boot_state::note_panic();
    defmt::error!("PANIC RESET — streak saved to RTC latch; rebooting");
    esp_hal::system::software_reset();
}

/// Consecutive panics before the next boot comes up in Recovery mode.
/// Below this, an isolated crash self-heals via `software_reset` and the
/// streak is cleared by the health task after `HEALTH_WINDOW_MS`.
const CRASH_STREAK_LIMIT: u32 = 3;

/// Uptime after which the firmware is considered stable and the crash
/// streak is cleared. 30 s covers boot, Wi-Fi join, and the first render
/// frames — the window in which boot-time panics normally fire.
const HEALTH_WINDOW_MS: u64 = 30_000;

/// Hardware watchdog timeout. `watchdog_task` feeds it every 5 s; a
/// wedged task that stops the executor lets this expire and hard-resets
/// the chip. 20 s = four missed feeds, tolerant of transient scheduling
/// jitter but far shorter than any unattended hang is acceptable.
const HW_WDT_TIMEOUT: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(20);

/// Internal SRAM heap, registered first so short-lived allocations (embassy
/// task arena, defmt buffers) stay in fast on-chip RAM. The 150 KiB
/// framebuffer spills to the PSRAM region registered below. 72 KiB matches
/// the esp-generate default and leaves ample margin for `esp-rtos` state.
const HEAP_SIZE: usize = 72 * 1024;

/// PSRAM-backed allocator for the ESP-SR C library, exported as a C symbol.
///
/// `esp-alloc` exposes `malloc` / `malloc_internal` but no PSRAM equivalent,
/// so `esp_sr_sys` cannot satisfy `MALLOC_CAP_SPIRAM` requests (`WakeNet`'s
/// ~300 KB of model weights and FFT tables) without spilling them into the
/// 72 KiB internal heap and starving Wi-Fi task stacks. This shim allocates
/// from the registered PSRAM region using the exact same 4-byte size header
/// as `esp-alloc`'s `malloc`, so the ordinary C `free` releases it correctly.
///
/// # Safety
///
/// The caller must treat the returned pointer like `malloc`: it is null on
/// failure, valid for `size` bytes on success, and must be released with the
/// standard C `free` (never manually). Only call after the PSRAM heap region
/// is registered at boot.
#[allow(unsafe_code)] // C ABI export: raw heap header write + no_mangle symbol.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sr_malloc_psram(size: usize) -> *mut u8 {
    use core::alloc::Layout;

    let Some(total) = size.checked_add(4) else {
        return core::ptr::null_mut();
    };
    let Ok(layout) = Layout::from_size_align(total, 4) else {
        return core::ptr::null_mut();
    };
    // SAFETY: layout has non-zero size; allocation is from the PSRAM region
    // registered at boot. Header format mirrors esp-alloc::malloc exactly:
    // a 4-byte size prefix (align 4 guarantees the usize write is aligned).
    let ptr =
        unsafe { esp_alloc::HEAP.alloc_caps(esp_alloc::MemoryCapability::External.into(), layout) };
    if ptr.is_null() {
        return ptr;
    }
    // `free` reads the header as `usize` from the same offset; the layout's
    // align-4 guarantee makes this actually aligned on Xtensa (usize = 4 B).
    unsafe { ptr.cast::<usize>().write_unaligned(total) };
    unsafe { ptr.add(4) }
}

/// Size threshold above which a bare `malloc`/`calloc` is served from PSRAM.
/// Vendored ESP-SR (`wakenet.a`) allocates model weights and FFT tables via
/// plain `malloc` with no caps hint; at ~300 KB total they exhaust the
/// 72 KiB internal pool and starve Wi-Fi task stacks. Small allocations stay
/// on the internal heap via the real allocator.
const PSRAM_MALLOC_THRESHOLD: usize = 1024;

// `--wrap=malloc` / `--wrap=calloc` redirect the vendored C library's plain
// allocations here. `__real_*` are the actual esp-alloc symbols.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn __real_malloc(size: usize) -> *mut u8;
    fn __real_calloc(count: usize, size: usize) -> *mut u8;
}

/// `--wrap=malloc` interposer: large blocks to PSRAM, small to internal.
///
/// # Safety
///
/// Same contract as C `malloc`: null on failure, otherwise `size` usable
/// bytes freed with `free`. Installed via `-Wl,--wrap=malloc` at link time.
#[allow(unsafe_code)] // C ABI wrappers linked via --wrap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_malloc(size: usize) -> *mut u8 {
    if size > PSRAM_MALLOC_THRESHOLD {
        unsafe { sr_malloc_psram(size) }
    } else {
        unsafe { __real_malloc(size) }
    }
}

/// `--wrap=calloc` interposer: large blocks to PSRAM, small to internal.
///
/// # Safety
///
/// Same contract as C `calloc`: zeroed memory, null on failure, freed with
/// `free`. Installed via `-Wl,--wrap=calloc` at link time.
#[allow(unsafe_code)] // C ABI wrappers linked via --wrap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_calloc(count: usize, size: usize) -> *mut u8 {
    let Some(total) = count.checked_mul(size) else {
        return core::ptr::null_mut();
    };
    if total > PSRAM_MALLOC_THRESHOLD {
        let p = unsafe { sr_malloc_psram(total) };
        if !p.is_null() {
            unsafe { core::ptr::write_bytes(p, 0, total) };
        }
        p
    } else {
        unsafe { __real_calloc(count, size) }
    }
}

/// Render cadence. 33 ms ≈ 30 FPS.
///
/// The loop paces itself with an explicit deadline (`next_frame_at`) rather
/// than `Ticker::every`: a frame whose body exceeds the period (a full-frame
/// blit alone is ~51 ms) must resync from "now" instead of catching up, or it
/// would spin back-to-back and starve every other task on the executor.
const FRAME_PERIOD_MS: u64 = 33;

/// Head-update cadence. 20 ms = 50 Hz, matching the `SCServo`
/// recommended command rate. Running faster buys nothing — the servo's
/// internal interpolation smooths between commands — and keeps the
/// UART bus utilisation below 2% even with two servos per tick.
const HEAD_PERIOD_MS: u64 = 20;

/// SPI device wrapper that accumulates the wall time and count of blocking
/// `SpiDevice::transaction` calls issued by the LCD interface.
///
/// The `render: perf` probe measures the whole `blit_banded` call; this
/// wrapper splits that wall time into actual SPI bus transactions (wire
/// time + driver overhead) versus pixel packing, window commands and
/// inter-band yields. Counters are reset at the start of every
/// `blit_banded` call and read at the end; only the render task on core 0
/// drives this device, so relaxed atomics suffice. `u32` microseconds cover
/// a single blit with room to spare (max ~71 minutes).
struct TimedSpiDevice<D> {
    /// Underlying shared-bus device.
    inner: D,
}

/// Cumulative microseconds spent inside LCD SPI transactions since the last
/// `blit_banded` reset.
static LCD_SPI_US: AtomicU32 = AtomicU32::new(0);
/// Number of LCD SPI transactions since the last `blit_banded` reset.
static LCD_SPI_TXN: AtomicU32 = AtomicU32::new(0);

impl<D> TimedSpiDevice<D> {
    /// Wrap `inner` with transaction timing.
    const fn new(inner: D) -> Self {
        Self { inner }
    }
}

impl<D: ErrorType> ErrorType for TimedSpiDevice<D> {
    type Error = D::Error;
}

impl<D: SpiDevice<u8>> SpiDevice<u8> for TimedSpiDevice<D> {
    fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), Self::Error> {
        let t0 = embassy_time::Instant::now();
        let result = self.inner.transaction(operations);
        let elapsed = u32::try_from(t0.elapsed().as_micros()).unwrap_or(u32::MAX);
        let prev = LCD_SPI_US.load(Ordering::Relaxed);
        LCD_SPI_US.store(prev.saturating_add(elapsed), Ordering::Relaxed);
        LCD_SPI_TXN.fetch_add(1, Ordering::Relaxed);
        result
    }
}

/// Reset the per-blit LCD SPI counters.
fn lcd_spi_stats_reset() {
    LCD_SPI_US.store(0, Ordering::Relaxed);
    LCD_SPI_TXN.store(0, Ordering::Relaxed);
}

/// Microseconds spent inside LCD SPI transactions since the last reset.
fn lcd_spi_us() -> u32 {
    LCD_SPI_US.load(Ordering::Relaxed)
}

/// Number of LCD SPI transactions since the last reset.
fn lcd_spi_txn() -> u32 {
    LCD_SPI_TXN.load(Ordering::Relaxed)
}

/// Concrete type of the assembled LCD display. Spelled out once here so the
/// render task (which the `#[embassy_executor::task]` macro requires to be
/// non-generic) can name it cleanly. The `'static` lifetimes flow from
/// esp-hal peripheral ownership and the `StaticCell`-parked SPI buffer.
type LcdDisplay = mipidsi::Display<
    SpiInterface<
        'static,
        TimedSpiDevice<RefCellDevice<'static, Spi<'static, Blocking>, Output<'static>, Delay>>,
        Flex<'static>,
    >,
    ILI9342CRgb565,
    NoResetPin,
>;

/// Pixel source for [`blit_banded`]. Avatar frames already live as
/// `Rgb565` in the framebuffer; camera frames are big-endian RGB565
/// byte pairs captured by the GC0308.
#[derive(Clone, Copy)]
enum BlitSource<'a> {
    /// Avatar framebuffer slice (row-major `FB_WIDTH × FB_HEIGHT`) plus
    /// the per-band dirty spans to push.
    Avatar {
        /// Row-major avatar pixels (`FB_WIDTH × FB_HEIGHT`).
        pixels: &'a [Rgb565],
        /// Per-band dirty spans to push; `None` = whole frame.
        bands: Option<DirtyBands>,
    },
    /// Camera frame bytes (row-major `FB_WIDTH × FB_HEIGHT × 2`).
    Camera(&'a [u8]),
}

/// Cumulative active blit time one `blit_banded` call may accumulate
/// before inserting a real 1 ms inter-band yield. Yielding at every
/// band boundary costs ~1.4 ms per boundary regardless of how short
/// the bands are; with the budget in place a frame of 3 short bands
/// (~2 ms active each) completes with at most one yield, while a
/// camera-frame blit (12 full-width bands) still yields every ~2
/// bands. The worst-case contiguous SPI hold is budget + one band
/// (~6 ms at 80 MHz), comfortably inside the 10 ms IMU poll cadence.
const BLIT_YIELD_BUDGET_US: u64 = 4_000;

/// Per-blit work accounting returned by [`blit_banded`].
///
/// The caller's wall-clock total splits into `active_us` (inside
/// `fill_contiguous`: pixel conversion/packing, mipidsi window commands,
/// and SPI data transfers) and `yield_us` (cooperative `Timer::after(1ms)`
/// waits between bands). `spi_us` is the subset of `active_us` spent
/// blocked inside `SpiDevice::transaction`.
#[derive(Clone, Copy, Default)]
struct BlitStats {
    /// Number of band rectangles actually pushed.
    bands: u32,
    /// RGB565 bytes pushed to the panel.
    bytes: u64,
    /// Time inside `fill_contiguous` summed over all bands.
    active_us: u64,
    /// Wall time spent sleeping between bands.
    yield_us: u64,
    /// Time inside LCD SPI transactions (subset of `active_us`).
    spi_us: u64,
    /// Number of LCD SPI transactions issued.
    spi_txn: u32,
}

/// Result of one [`blit_banded`] call.
struct BlitOutcome {
    /// `true` when every pushed band transferred successfully.
    ok: bool,
    /// Timing and volume accounting for the probe.
    stats: BlitStats,
}

/// Blit a frame — or only its dirty bands — to the LCD in [`BAND_ROWS`]-row
/// bands, yielding cooperatively between pushed bands so I²C / head /
/// audio tasks on the same executor keep running.
async fn blit_banded(display: &mut LcdDisplay, source: BlitSource<'_>) -> BlitOutcome {
    lcd_spi_stats_reset();
    let mut stats = BlitStats::default();
    let mut since_yield_us = 0u64;
    let row_pixels = FB_WIDTH as usize;
    for band in 0..BAND_COUNT {
        let Ok(band_index) = u32::try_from(band) else {
            continue;
        };
        let y0 = band_index.saturating_mul(BAND_ROWS);
        let rows = BAND_ROWS.min(FB_HEIGHT.saturating_sub(y0));
        if rows == 0 {
            continue;
        }
        let (x0, x1) = match source {
            BlitSource::Avatar {
                bands: Some(bands), ..
            } => match bands.band(band) {
                Some(span) => span,
                None => continue,
            },
            _ => (0, FB_WIDTH),
        };
        let x0 = x0.min(FB_WIDTH);
        let x1 = x1.min(FB_WIDTH);
        if x0 >= x1 {
            continue;
        }
        if stats.bands > 0 && since_yield_us >= BLIT_YIELD_BUDGET_US {
            // Give timer-driven tasks (10 ms IMU, 20 ms head, 16 ms
            // touch) a real scheduling point. `yield_now` re-queues this
            // task immediately and often runs it again before a timer
            // whose IRQ fired during the blocking band; sleeping 1 ms
            // keeps core-0 poll cadence within the watchdog budget.
            // Only paid once the accumulated SPI hold since the last
            // yield crosses the budget — short band runs finish with
            // fewer (often zero) forced waits.
            let yield_t0 = embassy_time::Instant::now();
            Timer::after(Duration::from_millis(1)).await;
            stats.yield_us += yield_t0.elapsed().as_micros();
            since_yield_us = 0;
        }
        let width = x1 - x0;
        let rect = Rectangle::new(
            EgPoint::new(
                i32::try_from(x0).unwrap_or(0),
                i32::try_from(y0).unwrap_or(0),
            ),
            Size::new(width, rows),
        );
        let active_t0 = embassy_time::Instant::now();
        let transfer = match source {
            BlitSource::Avatar { pixels, .. } => {
                let x0_usize = x0 as usize;
                let width_usize = width as usize;
                let band_y0 = y0 as usize;
                let band_y1 = band_y0 + rows as usize;
                let pixels_in_band = (band_y0..band_y1).flat_map(move |row| {
                    let start = row * row_pixels + x0_usize;
                    pixels[start..start + width_usize].iter().copied()
                });
                display.fill_contiguous(&rect, pixels_in_band)
            }
            BlitSource::Camera(bytes) => {
                let start = (y0 as usize) * row_pixels;
                let count = (rows as usize) * row_pixels;
                let band_bytes = &bytes[start * 2..(start + count) * 2];
                let pixels = band_bytes.chunks_exact(2).map(|chunk| {
                    Rgb565::from(RawU16::new(
                        (u16::from(chunk[0]) << 8) | u16::from(chunk[1]),
                    ))
                });
                display.fill_contiguous(&rect, pixels)
            }
        };
        let band_active_us = active_t0.elapsed().as_micros();
        stats.active_us += band_active_us;
        since_yield_us += band_active_us;
        if let Err(e) = transfer {
            defmt::error!(
                "render: blit failed at y={=u32}: {}",
                y0,
                defmt::Debug2Format(&e)
            );
            stats.spi_us = u64::from(lcd_spi_us());
            stats.spi_txn = lcd_spi_txn();
            return BlitOutcome { ok: false, stats };
        }
        stats.bands += 1;
        stats.bytes += u64::from(width) * u64::from(rows) * 2;
    }
    stats.spi_us = u64::from(lcd_spi_us());
    stats.spi_txn = lcd_spi_txn();
    BlitOutcome { ok: true, stats }
}

/// 30 FPS render task. Double-buffered via a PSRAM-backed [`Framebuffer`]:
/// each frame we run the modifier stack, draw the avatar into the off-screen
/// buffer (no LCD traffic), then blit the whole buffer to the LCD in one
/// `fill_contiguous` call — which mipidsi lowers to a single
/// `CASET`/`RASET`/`RAMWR` + bulk SPI write. The LCD only ever sees a
/// complete frame, so the white-clear flicker from direct-draw is gone.
///
/// Modifier order is the canonical stackchan-core stack:
/// `EmotionFromTouch` → `EmotionCycle` → `StyleFromEmotion` → `Blink` →
/// `Breath` → `IdleDrift` → `IdleHeadDrift` → `HeadFromEmotion` →
/// `HeadFromAttention` → `LostTargetSearch` → `HeadFromIntent`.
/// `EmotionFromTouch` runs first so a tap queued from the touch task
/// becomes the active emotion before `EmotionCycle` checks the
/// `manual_until` gate. `IdleHeadDrift` writes the base
/// `entity.motor.head_pose` (slow wander); `HeadFromEmotion` adds an
/// emotion-keyed bias on top; `HeadFromAttention` adds an upward
/// listening tilt when the `Listening` skill (registered separately)
/// sets `mind.attention = Listening`. `LostTargetSearch` rides on top
/// of those, animating a brief directional saccade after the
/// engagement falling-edge so the avatar reads as "looking for where
/// they went." `HeadFromIntent` (priority 30) runs last in the Motion
/// phase so its asymmetric startle recoil composes additively over
/// the rest of the stack.
/// The final pose is published to the 50 Hz head task via
/// [`head::POSE_SIGNAL`]. `frame_eq` short-circuits blits when no
/// pixel-affecting modifier changed anything — pose updates alone never
/// trigger a redundant LCD blit because `head_pose` is excluded from
/// `frame_eq`.
#[embassy_executor::task]
#[allow(
    clippy::too_many_lines,
    reason = "tick body composes 12+ modifiers + sensor drains + render — splitting fragments the per-frame ordering invariants"
)]
async fn render_task(
    mut display: LcdDisplay,
    drift_seed: NonZeroU32,
    head_drift_seed: NonZeroU32,
    micro_expression_seed: NonZeroU32,
) {
    let clock = HalClock;
    let mut fb = Framebuffer::new();
    defmt::debug!(
        "framebuffer allocated in PSRAM: {=u32}x{=u32} Rgb565",
        FB_WIDTH,
        FB_HEIGHT
    );
    let mut entity = Entity::default();
    let mut emotion_from_touch = EmotionFromTouch::new();
    // Empty remote mapping by default. Populate with your specific
    // NEC `(address, command, emotion)` tuples after running
    // `examples/ir_bench.rs` to discover your remote's codes.
    let mut remote = EmotionFromRemote::new();
    let mut emotion_from_intent = EmotionFromIntent::new();
    let mut emotion_from_ambient = EmotionFromAmbient::new();
    let mut emotion_from_battery = EmotionFromBattery::new();
    let mut emotion_from_voice = EmotionFromVoice::new();
    let mut intent_from_loud = IntentFromLoud::new();
    let mut attention_from_tracking = AttentionFromTracking::new();
    let mut remote_command = RemoteCommandModifier::new();
    let mut dormancy_from_activity = DormancyFromActivity::new();
    let mut cycle = EmotionCycle::new();
    let mut style = StyleFromEmotion::new();
    let mut style_from_intent = StyleFromIntent::new();
    let mut style_from_mood = StyleFromMood::new();
    let mut gaze_from_attention = GazeFromAttention::new();
    let mut microsaccade = MicrosaccadeFromAttention::new();
    let mut blink = Blink::new();
    let mut breath = Breath::new();
    // Both idle modifiers seed from independent ESP32-S3 hardware RNG
    // samples (`esp_hal::rng::Rng`) taken once at boot in `main()`
    // before this task spawns. Each boot produces a distinct schedule,
    // and the two schedules aren't correlated within a unit — so the
    // eye drift and head glance don't fall into a shared rhythm.
    let mut drift = IdleDrift::with_seed(drift_seed);
    let mut head_drift = IdleHeadDrift::with_seed(head_drift_seed);
    let mut idle_micro_expression = IdleMicroExpression::with_seed(micro_expression_seed);
    let mut head_from_emotion = HeadFromEmotion::new();
    let mut head_from_attention = HeadFromAttention::new();
    let mut lost_target_search = LostTargetSearch::new();
    let mut head_from_intent = HeadFromIntent::new();
    let mut head_from_body_gesture = HeadFromBodyGesture::new();
    let mut dance_player = DancePlayer::new();
    let mut mouth_from_audio = MouthFromAudio::new();
    let mut listening = Listening::new();
    let mut petting = Petting::new();
    let mut handling = Handling::new();
    let mut intent_from_body_touch = IntentFromBodyTouch::new();
    let mut bubble_expiry = BubbleExpiry::new();
    // `behavior.soliloquy_enabled` flips at boot via STACKCHAN.RON; if
    // the operator later toggles it via PUT /settings, the change
    // takes effect on the next reboot. The modifier is always
    // constructed; `enabled = false` short-circuits its `update` to a
    // no-op so there's no cost when disabled.
    let mut soliloquy = {
        let enabled = stackchan_firmware::storage::CONFIG_SNAPSHOT
            .lock()
            .await
            .as_ref()
            .is_some_and(|c| c.behavior.soliloquy_enabled);
        Soliloquy::with_enabled(enabled)
    };
    let mut decorator_expiry = DecoratorExpiry::new();
    let mut decorator_from_emotion = DecoratorFromEmotion::new();
    let mut decorator_from_body_touch = DecoratorFromBodyTouch::new();
    let mut decorator_from_listening = DecoratorFromListening::new();
    let mut decorator_from_loud = DecoratorFromLoud::new();
    let mut decorator_from_shake = DecoratorFromShake::new();
    let mut decorator_from_thinking = DecoratorFromThinking::new();
    // `behavior.battery_icon_enabled` flips at boot via STACKCHAN.RON;
    // if the operator later toggles it via PUT /settings, the change
    // takes effect on the next reboot (same as soliloquy_enabled
    // above). The modifier is always constructed; `enabled = false`
    // short-circuits its `update` to a no-op so there's no cost when
    // disabled.
    let mut battery_overlay = {
        let enabled = stackchan_firmware::storage::CONFIG_SNAPSHOT
            .lock()
            .await
            .as_ref()
            .is_some_and(|c| c.behavior.battery_icon_enabled);
        BatteryOverlayFromPerception::with_enabled(enabled)
    };
    let toast_overlay_enabled = stackchan_firmware::storage::CONFIG_SNAPSHOT
        .lock()
        .await
        .as_ref()
        .is_some_and(|c| c.behavior.toast_overlay_enabled);
    let mut last_rendered: Option<Face> = None;
    // Last on-screen pairing passkey. Tracked separately from
    // `last_rendered` so a passkey transition forces a redraw even
    // when the avatar face is bit-equal across frames.
    let mut last_passkey: Option<u32> = None;
    // Last on-screen toast. Same dirty-check escape as `last_passkey`:
    // a toast push needs to redraw even when the face hasn't changed.
    let mut last_toast: Option<toast::ToastDisplay> = None;
    // Dirty box (min_x, min_y, max_x, max_y) of the avatar frame last
    // successfully pushed to the LCD. Unioned with the current frame's
    // dirty box so a partial blit covers both the new pixels and the
    // cleared remains of the previous frame.
    let mut last_dirty: DirtyBands = DirtyBands::EMPTY;
    // Last instant TX was observed playing. Drives the post-playback
    // tail of the audio_rms gate so the mic doesn't pick up the
    // speaker's residual response immediately after a chirp ends.
    let mut last_tx_active_at: Option<stackchan_core::Instant> = None;
    // Camera-tracking observability. Compiles to a ZST + no-op methods
    // unless the `tracking-trace` cargo feature is on; see
    // [`tracking_trace`] for what the feature-on path emits.
    let mut tracking_trace = tracking_trace::TraceState::new();
    let mut perf_frames: u32 = 0;
    let mut perf_blits: u32 = 0;
    let mut perf_blit_us: u64 = 0;
    let mut perf_blit_active_us: u64 = 0;
    let mut perf_blit_spi_us: u64 = 0;
    let mut perf_blit_yield_us: u64 = 0;
    let mut perf_blit_bands: u64 = 0;
    let mut perf_blit_bytes: u64 = 0;
    let mut perf_blit_txn: u64 = 0;
    let mut perf_draw_us: u64 = 0;
    let mut perf_t0 = embassy_time::Instant::now();

    // Build the Director and register the canonical modifier stack
    // plus skills (via add_skill).
    // Phase ordering (Affect → Expression → Motion → Audio) is enforced
    // by `ModifierMeta::phase`; intra-phase ordering is registration
    // order modulated by per-modifier `priority`. See AGENTS.md and
    // `crates/stackchan-core/src/director.rs` for the rationale.
    let mut director = Director::new();
    // Registration order, grouped by phase. Within a phase the Director
    // sorts by (priority, registration_order), so the grouping is just
    // for human readers — moving a name between groups doesn't change
    // tick order. Phase::Decoration intentionally lists `decorator_expiry`
    // first (priority -10) so the expiry sweep runs before the
    // decorator-triggering modifiers each frame.
    let modifiers = [
        // Phase::Affect — emotion + intent inputs.
        &mut emotion_from_touch as &mut dyn Modifier,
        &mut intent_from_body_touch,
        &mut remote,
        &mut emotion_from_intent,
        &mut emotion_from_voice,
        &mut intent_from_loud,
        &mut emotion_from_ambient,
        &mut emotion_from_battery,
        &mut cycle,
        // Phase::Cognition — perception + remote-driven state.
        &mut attention_from_tracking,
        &mut remote_command,
        &mut dormancy_from_activity,
        // Phase::Expression — style, gaze, face primitives.
        &mut style,
        &mut style_from_intent,
        &mut style_from_mood,
        &mut gaze_from_attention,
        &mut microsaccade,
        &mut blink,
        &mut breath,
        &mut drift,
        &mut idle_micro_expression,
        // Phase::Decoration — overlays that read final emotion/style.
        &mut decorator_expiry,
        &mut bubble_expiry,
        &mut soliloquy,
        &mut decorator_from_emotion,
        &mut decorator_from_body_touch,
        &mut decorator_from_loud,
        &mut decorator_from_shake,
        &mut decorator_from_listening,
        &mut decorator_from_thinking,
        &mut battery_overlay,
        // Phase::Motion — head pose drivers.
        &mut head_drift,
        &mut head_from_emotion,
        &mut head_from_attention,
        &mut lost_target_search,
        &mut head_from_intent,
        &mut head_from_body_gesture,
        &mut dance_player,
        // Phase::Audio — mouth shape from TX RMS.
        &mut mouth_from_audio,
    ];
    for m in modifiers {
        director.add_modifier(m).expect("modifier registry full");
    }
    let skills = [
        &mut listening as &mut dyn Skill,
        &mut petting,
        &mut handling,
    ];
    for s in skills {
        director.add_skill(s).expect("skill registry full");
    }
    let mut led_frame = LedFrame::default();
    // Camera-mode state. The button task's long-press handler is the
    // sole producer of `CAMERA_MODE_SIGNAL`; we mirror it locally so
    // every render tick can branch quickly without re-checking the
    // signal. Starts `false` (avatar mode).
    let mut camera_mode: bool = false;
    // Most-recently completed camera frame as a `&'static [u8]`. The
    // camera task publishes one of these on `CAMERA_FRAME_SIGNAL`
    // after copying each ping-pong buffer into a scratch slot; we
    // hold the latest so we keep blitting it until a fresher frame
    // arrives. `None` until the first capture completes.
    let mut latest_camera_frame: Option<&'static [u8]> = None;

    // Pre-compute the blit rect once; it never changes.

    // Frame pacer: sleep until the next deadline, and on overrun resync
    // rather than catch up. `embassy_time::Ticker::next()` returns `Ready`
    // immediately while behind, so a frame body longer than the period
    // (a full-frame blit alone is ~51 ms against this 33 ms period) would
    // loop back-to-back without ever awaiting `Pending` and starve every
    // other task on the executor.
    let frame_period = Duration::from_millis(FRAME_PERIOD_MS);
    let mut next_frame_at = embassy_time::Instant::now() + frame_period;
    defmt::info!("render task: {=u64} ms tick", FRAME_PERIOD_MS);

    loop {
        let now = clock.now();

        // Drain camera-mode toggle edges from the button task. Each
        // signal is a fresh "user wants this mode" assertion; we mirror
        // it locally + fire the appropriate audio chirp on transitions.
        // CAMERA_MODE_SIGNAL is now a display-only toggle: the camera
        // task always streams (for tracking); this flag only decides
        // whether the LCD shows the camera preview or the avatar.
        if let Some(active) = camera::CAMERA_MODE_SIGNAL.try_take()
            && active != camera_mode
        {
            camera_mode = active;
            if active {
                // Camera frames are only snapshotted while preview is
                // active; drop any slice cached from a previous session.
                latest_camera_frame = None;
            }
            let phrase = if active {
                PhraseId::CameraModeEnteredChirp
            } else {
                PhraseId::CameraModeExitedChirp
            };
            if let Err(e) = audio::try_dispatch_utterance(&Utterance::phrase(phrase)) {
                defmt::warn!("audio: camera-mode chirp dropped ({:?})", e);
            }
        }
        // Tell the camera task whether to snapshot frames for the LCD.
        // Avatar mode skips the ~34 ms PSRAM copy entirely.
        camera::PREVIEW_ACTIVE.store(camera_mode, core::sync::atomic::Ordering::Relaxed);
        // Drain any newly completed camera frame slice. Latest-wins:
        // we hold the most recent slice ref until the camera task
        // publishes a fresher one.
        if let Some(frame) = camera::CAMERA_FRAME_SIGNAL.try_take() {
            latest_camera_frame = Some(frame);
        }

        // Drain any tap edges the touch task or power-button task
        // published since last frame. Both sources publish to the
        // same signal so a button press is UX-indistinguishable from
        // a screen tap. `try_take` is non-blocking; a missing signal
        // is the common case and means `EmotionFromTouch::update` only
        // does the expired-hold cleanup work this tick.
        if touch::TAP_SIGNAL.try_take().is_some() {
            if camera_mode {
                // In camera mode a tap means "capture this frame":
                // ask the camera task to log stats + a thumbnail
                // strip over RTT next frame, instead of cycling
                // emotion (which the user can't see anyway).
                camera::CAMERA_CAPTURE_REQUEST.signal(());
                defmt::debug!("render: tap in camera mode → capture request");
            } else {
                entity.input.tap_pending = true;
            }
        }
        // Drain IR-remote decoded commands, if any.
        if let Some(cmd) = ir::REMOTE_SIGNAL.try_take() {
            entity.input.remote_pending = Some((cmd.address, cmd.command));
        }
        // Drain HTTP control-plane commands queued since the last
        // tick. `REMOTE_COMMAND_QUEUE` is a bounded channel (was a
        // single-slot `Signal` until 2026-05-19); rapid MCP
        // sequencing — `set_emotion` then `look_at` then `speak`
        // fired in the same ~33 ms render-loop interval — used to
        // drop all but the last. The channel preserves order so
        // each command lands.
        //
        // Each variant has its own routing:
        // - `Speak` short-circuits to `audio::try_dispatch_utterance`
        //   directly; the modifier graph would see it as a no-op.
        // - `StartListen` fans out to `PTT_TRIGGER` *and* the
        //   modifier slot so the sidecar captures while the avatar
        //   cosmetic state holds (`Attention::Listening`).
        // - `EnterThinking` and other modifier-bound variants land
        //   in `entity.input.remote_command`. The slot is a single
        //   `Option` so two commands of the same variant in one
        //   tick still latest-wins at the modifier surface (same
        //   pre-existing behaviour). Different variants land
        //   sequentially through the tick; the modifier consumes
        //   the latest and re-asserts each tick until the hold
        //   expires.
        while let Ok(cmd) = net::http::REMOTE_COMMAND_QUEUE.try_receive() {
            match cmd {
                RemoteCommand::Speak {
                    phrase,
                    locale,
                    priority,
                } => {
                    let utterance = Utterance::phrase(phrase)
                        .with_locale(locale)
                        .with_priority(priority);
                    if let Err(e) = audio::try_dispatch_utterance(&utterance) {
                        defmt::warn!("speak: dispatch failed ({})", e);
                    }
                }
                RemoteCommand::StartListen { duration_ms } => {
                    stackchan_firmware::agent_sidecar::PTT_TRIGGER.signal(duration_ms);
                    entity.input.remote_command = Some(RemoteCommand::StartListen { duration_ms });
                }
                RemoteCommand::EnterThinking { hold_ms } => {
                    entity.input.remote_command = Some(RemoteCommand::EnterThinking { hold_ms });
                }
                other => entity.input.remote_command = Some(other),
            }
        }
        // Drain pending mood selections from `POST /mood`. Latest-wins;
        // mood persists across emotion changes and only flips on an
        // explicit operator action.
        if let Some(mood) = net::http::MOOD_SIGNAL.try_take() {
            entity.mind.mood = mood;
        }
        // Drain the latest palette selection from `POST /palette`.
        // Same latest-wins semantics as MOOD_SIGNAL — the palette
        // persists across operator-driven changes and emotion swings,
        // and only flips on explicit re-selection. The selection
        // itself survives reboots via /sd/RUNTIME.RON (see
        // `runtime_store::update_palette`).
        if let Some(palette) = net::http::PALETTE_SIGNAL.try_take() {
            entity.face.palette = palette;
        }
        // Drain the latest face-geometry preset. Routed through
        // `Face::set_geometry` so blink phase / mouth open amount
        // survive the swap — a geometry change mid-blink continues
        // the blink at the new baseline radii rather than snapping
        // eyes open.
        if let Some(geometry) = net::http::FACE_GEOMETRY_SIGNAL.try_take() {
            entity.face.set_geometry(geometry);
        }
        // Drain a freshly-uploaded dance script from `POST /dance`
        // into `entity.input.dance_script`; the `DancePlayer`
        // modifier consumes it inside `Director::run`. Latest-wins.
        if let Some(script) = net::http::DANCE_SCRIPT_SIGNAL.try_take() {
            entity.input.dance_script = Some(script);
        }
        // Drain the latest IMU reading.
        if let Some(m) = imu::IMU_SIGNAL.try_take() {
            entity.perception.accel_g = m.accel_g;
            entity.perception.gyro_dps = m.gyro_dps;
        }
        // Drain the latest ambient reading.
        if let Some(lux) = ambient::AMBIENT_LUX_SIGNAL.try_take() {
            entity.perception.ambient_lux = Some(lux);
        }
        // Drain the latest power status from the AXP2101 task.
        // The `EmotionFromBattery` modifier owns the arming-edge logic
        // for the alert chirp now — it sets
        // `entity.voice.chirp_request = Some(ChirpKind::LowBatteryAlert)`
        // and the post-`run()` dispatch below enqueues it.
        if let Some(status) = power::POWER_STATUS_SIGNAL.try_take() {
            entity.perception.battery_percent = Some(status.battery_percent);
            entity.perception.usb_power_present = Some(status.usb_power);
        }
        // Drain the latest mic-RMS sample, gated by TX activity so the
        // speaker doesn't re-trigger sound-reactive modifiers on its
        // own chirps. While TX is playing — or for `TX_GATE_TAIL_MS`
        // afterwards to cover the speaker's mechanical decay —
        // `audio_rms` is held at `None` and any pending RMS signal is
        // drained so a stale window doesn't leak through post-gate.
        let tx_playing = audio::AUDIO_TX_PLAYING.load(core::sync::atomic::Ordering::Relaxed);
        if tx_playing {
            last_tx_active_at = Some(now);
        }
        let gate_active = tx_playing
            || last_tx_active_at
                .is_some_and(|t| now.saturating_duration_since(t) < audio::TX_GATE_TAIL_MS);
        if gate_active {
            entity.perception.audio_rms = None;
            let _ = audio::AUDIO_RMS_SIGNAL.try_take();
        } else if let Some(rms) = audio::AUDIO_RMS_SIGNAL.try_take() {
            entity.perception.audio_rms = Some(rms.0);
        }
        // TX-side lip-sync drain. While the audio task is playing
        // speech, MouthFromAudio reads `tx_lip_sync` in preference to
        // the (gated) mic. When playback ends, we observe the
        // AUDIO_TX_PLAYING transition and clear the field so the next
        // mic-driven path takes over.
        if tx_playing {
            if let Some(hint) = audio::TX_LIP_SYNC_SIGNAL.try_take() {
                entity.perception.tx_lip_sync = Some(hint);
            }
        } else {
            // Drop any in-flight signal value plus the perception
            // entry so MouthFromAudio falls back to the mic path.
            let _ = audio::TX_LIP_SYNC_SIGNAL.try_take();
            entity.perception.tx_lip_sync = None;
        }
        // Drain the latest body-touch (back-of-head Si12T) reading.
        if let Some(touch) = body_touch::BODY_TOUCH_SIGNAL.try_take() {
            entity.perception.body_touch = Some(touch);
        }
        // Drain the latest camera tracker observation. Cognition
        // modifiers read entity.perception.tracking to decide whether
        // to flip mind.attention to Tracking{target}.
        if let Some(observation) = camera::CAMERA_TRACKING_SIGNAL.try_take() {
            tracking_trace.note_observation(now);
            entity.perception.tracking = Some(observation);
        }

        // Run the entire modifier graph in one call. The Director sorts
        // by (phase, priority, registration order) and ticks each
        // modifier — see `crate::director` for the full pipeline.
        director.run(&mut entity, now);
        tracking_trace.observe(&entity, now);
        // Drain operator-commanded sleep state into the cache.
        // After this point, `sleep::is_sleeping()` reflects the
        // latest HTTP / MCP / wake-on-touch decision; the face
        // override below + the head/LED gates further down all
        // read from the same cache.
        sleep::pump();

        // Hint the camera task about Listening attention so it can
        // widen face detection past motion-only candidates: a still
        // speaker (voice fires while they sit motionless) gets a
        // frame-centre cascade scan instead of an Idle engagement and
        // the head turns toward them rather than just tilting up.
        camera::LISTENING_HINT_SIGNAL
            .signal(matches!(entity.mind.attention, Attention::Listening { .. }));

        // Drain speech intents raised this tick. Two parallel paths
        // during the chirp → utterance migration:
        //
        // - `entity.voice.chirp_request` (legacy): translated to a
        //   non-verbal `PhraseId` and dispatched through the same
        //   speech path. Modifiers that still publish ChirpKind keep
        //   working without code changes; once they migrate to
        //   `utterance_request`, this arm goes away with `ChirpKind`.
        // - `entity.voice.utterance_request` (current): structured
        //   speech intent. Routed straight through.
        if let Some(kind) = entity.voice.chirp_request.take() {
            // ChirpKind is `non_exhaustive`; the catch-all `_` arm
            // is required syntactically and there's no stable way
            // to force every known variant to appear above it.
            // Adding a `ChirpKind` variant in core compiles silently
            // here — but `ChirpKind` is being retired alongside the
            // `voice.chirp_request` field, so the surface is shrinking
            // (no new variants expected).
            let phrase = match kind {
                ChirpKind::Pickup => Some(PhraseId::PickupChirp),
                ChirpKind::Wake => Some(PhraseId::WakeChirp),
                ChirpKind::Startle => Some(PhraseId::StartleChirp),
                ChirpKind::LowBatteryAlert => Some(PhraseId::LowBatteryChirp),
                ChirpKind::CameraModeEntered => Some(PhraseId::CameraModeEnteredChirp),
                ChirpKind::CameraModeExited => Some(PhraseId::CameraModeExitedChirp),
                _ => None,
            };
            if let Some(phrase) = phrase {
                let utterance = Utterance::phrase(phrase);
                if let Err(e) = audio::try_dispatch_utterance(&utterance) {
                    defmt::warn!(
                        "audio: chirp {:?} dropped ({:?})",
                        defmt::Debug2Format(&kind),
                        e,
                    );
                }
            }
        }
        if let Some(utterance) = entity.voice.utterance_request.take()
            && let Err(e) = audio::try_dispatch_utterance(&utterance)
        {
            defmt::warn!(
                "audio: utterance {:?} dropped ({:?})",
                defmt::Debug2Format(&utterance),
                e,
            );
        }

        // Apply the operator-sleep face override after the modifier
        // pipeline runs so wake resumes the live face state without
        // a transition glitch. The override clamps eyes shut, flat
        // mouth, no overlays — the dirty-check below picks up the
        // change so the LCD blits one closed-eyes frame and then
        // sits idle.
        sleep::apply_to_face(&mut entity.face);

        // Publish the final pose to the head task — but only when
        // awake. While sleeping, the head task gets no fresh signal
        // and holds whatever pose it last commanded; the head
        // task itself further skips `set_pose` to drop servo
        // torque. See `sleep::is_sleeping` consumers.
        if !sleep::is_sleeping() {
            head::POSE_SIGNAL.signal(entity.motor.head_pose);
        }

        // Update the read-only avatar snapshot the HTTP `/state`
        // handler reads. Per-frame is cheap (one mutex, one struct
        // copy) and avoids a second consumer racing the existing
        // latest-wins `Signal`s.
        net::snapshot::update_avatar(
            entity.mind.affect.emotion,
            entity.motor.head_pose,
            Some(entity.motor.head_pose_actual),
            entity.face.decorator.map(|d| d.kind),
            entity.mind.mood,
            entity.face.geometry,
        );
        net::snapshot::update_battery(entity.perception.battery_percent, None);
        // Push the latest snapshot to any connected SSE subscribers.
        // Throttled internally so a 30 Hz render doesn't firehose
        // GET /state/stream clients.
        net::snapshot::publish_if_changed();

        // Render the LED ring from the same entity state — or send
        // an all-off frame when sleeping so the ring stays dark
        // alongside the face.
        if sleep::is_sleeping() {
            led_frame = LedFrame::default();
        } else {
            render_leds(&entity, now, &mut led_frame);
        }
        leds::LED_FRAME_SIGNAL.signal(led_frame);

        // Drain the latest observed pose from the head task.
        if let Some(actual) = head::HEAD_POSE_ACTUAL_SIGNAL.try_take() {
            entity.motor.head_pose_actual = actual;
        }

        // Pick a blit target based on mode:
        //  - camera mode: grab the latest completed camera frame and
        //    blit those QVGA RGB565 bytes directly. The camera frame
        //    is 320×240 (= the LCD resolution) so it's a 1:1 blit;
        //    we just unpack the byte stream into `Rgb565` pixels for
        //    `fill_contiguous`. We zero `last_rendered` so the next
        //    avatar-mode render does a full redraw rather than
        //    incorrectly thinking the avatar is already on screen.
        //  - avatar mode: the existing `frame_eq`-gated avatar blit.
        if camera_mode {
            if let Some(frame) = latest_camera_frame {
                let _ = blit_banded(&mut display, BlitSource::Camera(frame)).await;
            }
            last_rendered = None;
            last_dirty = DirtyBands::EMPTY;
        } else {
            // Avatar mode: redraw whenever the face changed OR the BLE
            // pairing passkey transitioned (visible/hidden/different).
            // Compare faces directly: `Face` has `PartialEq` derived on
            // every visual field. Non-visual state (pose, sensors,
            // mind, events, tick) lives elsewhere on `Entity` and so
            // can't trigger spurious blits — `IdleHeadDrift` mutates
            // `motor.head_pose`, which is invisible to this dirty
            // check by construction.
            let current_passkey = ble::read_passkey();
            let current_toast = if toast_overlay_enabled {
                toast::current(now)
            } else {
                None
            };
            let face_changed = last_rendered
                .as_ref()
                .is_none_or(|prev| *prev != entity.face);
            let passkey_changed = current_passkey != last_passkey;
            let toast_changed = current_toast != last_toast;
            if face_changed || passkey_changed || toast_changed {
                // Element-level diff redraw fast path: when only the
                // mouth or the eye groups changed against the last
                // rendered face (lip-sync, blinks), repaint just those
                // regions instead of clearing + redrawing the whole
                // face. Overlays (passkey/toast) draw outside the diff
                // groups' bounds, so the fast path only runs when none
                // is active. Falls back to the full path whenever
                // `diff` says no (palette/geometry/overlay changed).
                let used_diff = if face_changed
                    && current_passkey.is_none()
                    && current_toast.is_none()
                    && let Some(prev) = last_rendered.as_ref()
                    && entity.face.diff(prev).is_some()
                {
                    let _stale = fb.consume_dirty();
                    let pd0 = embassy_time::Instant::now();
                    let _ = entity.face.draw_diff(prev, &mut fb);
                    perf_draw_us += pd0.elapsed().as_micros();
                    true
                } else {
                    false
                };
                if !used_diff {
                    // Draw is Infallible on `Framebuffer`; the `let _ =`
                    // discards the `Result<(), Infallible>` without
                    // triggering unwrap lints.
                    let pd0 = embassy_time::Instant::now();
                    let _ = entity.face.draw(&mut fb);
                    perf_draw_us += pd0.elapsed().as_micros();
                    if let Some(passkey) = current_passkey {
                        draw_passkey_overlay(&mut fb, passkey);
                    }
                    if let Some(t) = current_toast.as_ref() {
                        draw_toast_overlay(&mut fb, t);
                    }
                }
                // Only push what can differ on the LCD: this frame's
                // dirty box united with last frame's (whose pixels were
                // just cleared back to background in the buffer, so the
                // LCD must repaint them too). Full-frame on the first
                // avatar frame after boot / camera mode, or whenever the
                // palette background changed (whole canvas repainted).
                // The diff path already consumed the stale spans — its
                // fresh marks cover exactly the erased+redrawn regions,
                // and the LCD matches fb everywhere else, so no union.
                let current_dirty = fb.dirty_bands();
                let bands = if used_diff {
                    Some(current_dirty)
                } else if last_rendered.is_none() || fb.last_clear_was_full() {
                    None
                } else {
                    Some(last_dirty.union(current_dirty))
                };
                let pb0 = embassy_time::Instant::now();
                let outcome = blit_banded(
                    &mut display,
                    BlitSource::Avatar {
                        pixels: fb.as_slice(),
                        bands,
                    },
                )
                .await;
                perf_blit_us += pb0.elapsed().as_micros();
                perf_blits += 1;
                perf_blit_active_us += outcome.stats.active_us;
                perf_blit_spi_us += outcome.stats.spi_us;
                perf_blit_yield_us += outcome.stats.yield_us;
                perf_blit_bands += u64::from(outcome.stats.bands);
                perf_blit_bytes += outcome.stats.bytes;
                perf_blit_txn += u64::from(outcome.stats.spi_txn);
                if outcome.ok {
                    last_rendered = Some(entity.face);
                    last_passkey = current_passkey;
                    last_toast = current_toast;
                    last_dirty = current_dirty;
                } else {
                    // Unknown on-LCD state after a partial transfer:
                    // force a full redraw + full blit on the next tick.
                    last_rendered = None;
                    last_dirty = DirtyBands::EMPTY;
                }
            }
        }

        perf_frames += 1;
        if perf_frames >= 30 {
            let elapsed_ms = perf_t0.elapsed().as_millis();
            let per_blit = |total: u64| -> u64 {
                if perf_blits == 0 {
                    0
                } else {
                    total / u64::from(perf_blits)
                }
            };
            let blit_avg = per_blit(perf_blit_us);
            let draw_avg = per_blit(perf_draw_us);
            let active_avg = per_blit(perf_blit_active_us);
            let spi_avg = per_blit(perf_blit_spi_us);
            let yield_avg = per_blit(perf_blit_yield_us);
            let bands_avg = per_blit(perf_blit_bands);
            let bytes_avg = per_blit(perf_blit_bytes);
            let txn_avg = per_blit(perf_blit_txn);
            defmt::info!(
                "render: perf frames={=u32} loop_ms_avg={=u64} blit_n={=u32} blit_us_avg={=u64} draw_us_avg={=u64} blit_active_us_avg={=u64} blit_spi_us_avg={=u64} blit_yield_us_avg={=u64} blit_bands_avg={=u64} blit_bytes_avg={=u64} blit_txn_avg={=u64} emo={=u8} dec={=u8} bub={=bool} pal={=u8} att={=u8}",
                perf_frames,
                elapsed_ms / u64::from(perf_frames),
                perf_blits,
                blit_avg,
                draw_avg,
                active_avg,
                spi_avg,
                yield_avg,
                bands_avg,
                bytes_avg,
                txn_avg,
                entity.mind.affect.emotion.wire_byte(),
                probe_decorator_idx(entity.face.decorator.map(|d| d.kind)),
                entity.face.bubble.is_some(),
                probe_palette_idx(entity.face.palette),
                probe_attention_idx(&entity.mind.attention),
            );
            perf_frames = 0;
            perf_blits = 0;
            perf_blit_us = 0;
            perf_blit_active_us = 0;
            perf_blit_spi_us = 0;
            perf_blit_yield_us = 0;
            perf_blit_bands = 0;
            perf_blit_bytes = 0;
            perf_blit_txn = 0;
            perf_draw_us = 0;
            perf_t0 = embassy_time::Instant::now();
        }
        let now_t = embassy_time::Instant::now();
        if next_frame_at <= now_t {
            // This tick overran its period: restart the cadence from
            // now instead of spinning to catch up on missed ticks.
            next_frame_at = now_t + frame_period;
        }
        Timer::at(next_frame_at).await;
        next_frame_at += frame_period;
    }
}

/// Draw a short toast band across the bottom of the framebuffer.
/// Colour matches the toast severity (warn = amber, error = red);
/// text is centred in white `FONT_10X20`.
fn draw_toast_overlay(fb: &mut Framebuffer, toast: &toast::ToastDisplay) {
    use embedded_graphics::pixelcolor::RgbColor;
    let height: u32 = 24;
    #[allow(
        clippy::cast_possible_wrap,
        reason = "framebuffer dimensions are well under i32::MAX"
    )]
    let top_y = FB_HEIGHT as i32 - height as i32;
    let band = Rectangle::new(EgPoint::new(0, top_y), Size::new(FB_WIDTH, height));
    let bg = PrimitiveStyleBuilder::new()
        .fill_color(match toast.level {
            toast::ToastLevel::Info => Rgb565::new(0, 40, 16),
            toast::ToastLevel::Warn => Rgb565::new(31, 40, 0),
            toast::ToastLevel::Error => Rgb565::new(31, 8, 4),
        })
        .build();
    if band.into_styled(bg).draw(fb).is_err() {
        return;
    }
    #[allow(
        clippy::cast_possible_wrap,
        reason = "framebuffer dimensions are well under i32::MAX"
    )]
    // FONT_10X20 baseline sits 16 px below the cell top (4 px
    // descender below). For the 24 px toast band, anchoring the
    // baseline at top_y + 18 leaves 2 px of margin above and below
    // the alphabetic glyph extent — same arithmetic the 32 px
    // passkey banner uses at y=22.
    let center = EgPoint::new(FB_WIDTH as i32 / 2, top_y + 18);
    let style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let _ = Text::with_alignment(toast.text.as_str(), center, style, Alignment::Center).draw(fb);
}

// Compact enum indices appended to the `render: perf` window line so
// long-run logs can attribute draw/blit cost to the active face state
// (emotion, decorator, palette, attention) without new channels.

/// Map a decorator kind to a compact probe index.
const fn probe_decorator_idx(d: Option<stackchan_core::decorator::Decorator>) -> u8 {
    use stackchan_core::decorator::Decorator as D;
    match d {
        None => 0,
        Some(D::Heart) => 1,
        Some(D::Sweat) => 2,
        Some(D::Dizzy) => 3,
        Some(D::Ear) => 4,
        Some(D::Pairing) => 5,
        Some(D::Angry) => 6,
        Some(D::Shy) => 7,
        Some(D::Thinking) => 8,
        Some(_) => u8::MAX,
    }
}

/// Map an attention variant to a compact probe index.
const fn probe_attention_idx(a: &Attention) -> u8 {
    match a {
        Attention::None => 0,
        Attention::Listening { .. } => 1,
        Attention::Thinking { .. } => 2,
        Attention::Tracking { .. } => 3,
        Attention::Point { .. } => 4,
        _ => u8::MAX,
    }
}

/// Map a palette preset to a compact probe index.
const fn probe_palette_idx(p: stackchan_core::palette::Palette) -> u8 {
    use stackchan_core::palette::Palette as P;
    match p {
        P::Default => 0,
        P::Dark => 1,
        P::Cute => 2,
        P::Dog => 3,
        _ => u8::MAX,
    }
}

/// Draw a transient pairing-passkey banner across the top of the
/// framebuffer. Called by the render task while a BLE central is in
/// the middle of LE Secure Connections pairing — the user reads the
/// number off the LCD and types it on the phone. Cleared on
/// `PairingComplete` / `PairingFailed` / `Disconnected` (see
/// `crate::ble::clear_passkey`).
///
/// Layout: black 32-px-tall band at y=0..32 with the 6-digit code
/// centered in white `FONT_10X20`. Sits above the eyes regardless of
/// the avatar's current expression — operator-priority chrome, not
/// part of the modifier-driven render.
fn draw_passkey_overlay(fb: &mut Framebuffer, passkey: u32) {
    use core::fmt::Write as _;
    use embedded_graphics::pixelcolor::RgbColor;
    let banner = Rectangle::new(EgPoint::new(0, 0), Size::new(FB_WIDTH, 32));
    // `Rgb565::new(r, g, b)` takes raw component values bounded by
    // their bit widths (R: 0..=31, G: 0..=63, B: 0..=31). Use the
    // named constants instead of literal byte values so we can't
    // accidentally over-saturate or pick the wrong tint when the
    // intent is just black-and-white chrome.
    let bg = PrimitiveStyleBuilder::new()
        .fill_color(Rgb565::BLACK)
        .build();
    if banner.into_styled(bg).draw(fb).is_err() {
        return;
    }
    let mut buf: heapless::String<8> = heapless::String::new();
    if write!(&mut buf, "{passkey:06}").is_err() {
        return;
    }
    #[allow(clippy::cast_possible_wrap)]
    let center = EgPoint::new(FB_WIDTH as i32 / 2, 22);
    let style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let _ = Text::with_alignment(buf.as_str(), center, style, Alignment::Center).draw(fb);
}

/// 50 Hz head-update task. Consumes [`head::POSE_SIGNAL`] and commands
/// the `SCServo` bus. Holds the last-seen pose between updates — servos
/// hold their position via internal torque, so a slow render task
/// never leaves the head wobbling.
///
/// Every `POSITION_POLL_EVERY` ticks (= 1 Hz at 50 Hz command cadence),
/// the task also reads back each servo's live position and publishes it
/// via [`head::HEAD_POSE_ACTUAL_SIGNAL`] for the render task to write
/// onto `entity.motor.head_pose_actual` + logs a `cmd vs actual` line.
///
/// Operator sleep ([`crate::sleep`]): on the awake→sleeping transition
/// the task releases servo torque once and stops commanding pose
/// entirely (render stops publishing while asleep anyway); on wake it
/// re-enables torque and forces a pose rewrite. A failed transition
/// command retries on the next tick.
///
/// UART write/read failures log at `warn` and continue: a transient
/// bus glitch shouldn't blank the face or reboot the binary.
#[embassy_executor::task]
#[allow(
    clippy::too_many_lines,
    reason = "single embassy task body: signal-drain + pose dispatch + torque-saver + read-back \
              loop. Splitting fragments the long-lived locals the loop carries forward."
)]
async fn head_task(mut driver: HeadDriverImpl) {
    /// Poll position every N command ticks. `HEAD_PERIOD_MS` × N = 1 s.
    const POSITION_POLL_EVERY: u32 = 50;
    /// Per-read upper bound for the `read_position` calls: 30 ms covers two half-duplex `SCServo`
    /// request/response round-trips (each preceded by a ≤300 µs RX
    /// flush) even when the core-0 executor is descheduled by a
    /// full-frame LCD band blit or a Wi-Fi interrupt burst. 10 ms
    /// timed out ~9 times / 72 s under steady load.
    const READ_TIMEOUT_MS: u64 = 30;

    let clock = HalClock;
    let auto_release_ms: u64 = u64::from(
        stackchan_firmware::storage::CONFIG_SNAPSHOT
            .lock()
            .await
            .as_ref()
            .map_or(0_u32, |c| c.behavior.auto_torque_release_ms),
    );
    let mut current = stackchan_core::Pose::NEUTRAL;
    let mut last_commanded = current;
    // Last pose confirmed written to the servos. The bus is only
    // touched when the commanded pose actually changes: repeating an
    // identical goal position every 20 ms buys nothing (the servo
    // holds its goal internally) and adds two UART frames + two ack
    // drains per tick, which is pure noise on a half-duplex bus that
    // must also carry the 1 Hz position read-back.
    let mut last_written: Option<stackchan_core::Pose> = None;
    let mut last_pose_change_at = clock.now();
    let mut torque_released = false;
    // True while the head is limp because the operator put the device
    // to sleep. Distinct from `torque_released` (the idle-saver): the
    // sleep drop happens once per sleep transition and the wake path
    // always re-enables torque + forces a pose rewrite.
    let mut sleep_torque_dropped = false;
    let mut offsets = head::HeadOffsets::default();
    let mut tick_count: u32 = 0;
    defmt::info!(
        "head task: {=u64} ms tick, consumes POSE_SIGNAL for SCServo IDs {=u8} (yaw) / {=u8} (pitch), reads actual @ {=u64} ms, auto-torque-release after {=u64} ms (0 = disabled)",
        HEAD_PERIOD_MS,
        head::YAW_SERVO_ID,
        head::PITCH_SERVO_ID,
        HEAD_PERIOD_MS.saturating_mul(u64::from(POSITION_POLL_EVERY)),
        auto_release_ms,
    );
    loop {
        watchdog::HEAD.beat();
        if let Some(next) = head::POSE_SIGNAL.try_take() {
            current = next;
        }
        if let Some(next_offsets) = head::OFFSETS_SIGNAL.try_take() {
            offsets = next_offsets;
            head::OFFSETS_CACHE.lock(|cell| cell.set(next_offsets));
            defmt::info!(
                "head: offsets updated yaw={=f32} tilt={=f32}",
                offsets.yaw_offset_deg,
                offsets.tilt_offset_deg,
            );
        }
        let sleeping = sleep::is_sleeping();
        if sleeping {
            // Operator sleep: release torque once, then stop touching
            // the bus until wake. The render task stops publishing
            // poses while asleep, so `set_pose` would only fight the
            // limp servos; the 1 Hz position poll is also skipped —
            // the pose can't move with torque off.
            if !sleep_torque_dropped {
                match driver.set_torque(false).await {
                    Ok(()) => {
                        sleep_torque_dropped = true;
                        torque_released = false;
                        // Force a rewrite on wake even if the pose
                        // didn't change while asleep.
                        last_written = None;
                        defmt::info!("head: sleep — servo torque released");
                    }
                    Err(e) => defmt::warn!(
                        "head: sleep torque release failed: {} (will retry next tick)",
                        defmt::Debug2Format(&e)
                    ),
                }
            }
            Timer::after(Duration::from_millis(HEAD_PERIOD_MS)).await;
            continue;
        }
        if sleep_torque_dropped {
            // Wake from operator sleep: restore torque, then fall
            // through so the pending pose rewrite below runs this
            // tick (`last_written` was cleared on the sleep edge). A
            // failed re-enable logs and retries next tick; writing a
            // goal to a limp servo in the meantime is harmless.
            match driver.set_torque(true).await {
                Ok(()) => {
                    sleep_torque_dropped = false;
                    defmt::info!("head: wake — servo torque re-enabled");
                }
                Err(e) => defmt::warn!(
                    "head: wake torque re-enable failed: {} (will retry next tick)",
                    defmt::Debug2Format(&e)
                ),
            }
        }
        let now = clock.now();
        let pose_changed = current.pan_deg.to_bits() != last_commanded.pan_deg.to_bits()
            || current.tilt_deg.to_bits() != last_commanded.tilt_deg.to_bits();
        if pose_changed {
            last_pose_change_at = now;
            if torque_released {
                match driver.set_torque(true).await {
                    Ok(()) => {
                        defmt::info!("head: torque re-enabled (operator commanded new pose)");
                        torque_released = false;
                        last_commanded = current;
                    }
                    Err(e) => {
                        // Leave `last_commanded` un-advanced so the next
                        // tick still sees `pose_changed = true` and
                        // retries the re-enable. Otherwise a transient
                        // bus glitch would keep the servo slack until
                        // the operator commanded a *different* pose.
                        defmt::warn!(
                            "head: torque re-enable failed: {}; will retry next tick",
                            defmt::Debug2Format(&e)
                        );
                    }
                }
            } else {
                last_commanded = current;
            }
        }
        let commanded = offsets.apply(current);
        let pose_dirty = last_written.is_none_or(|p| {
            p.pan_deg.to_bits() != commanded.pan_deg.to_bits()
                || p.tilt_deg.to_bits() != commanded.tilt_deg.to_bits()
        });
        if pose_dirty {
            match driver.set_pose(commanded, now).await {
                Ok(()) => last_written = Some(commanded),
                Err(e) => {
                    defmt::warn!("head: SCServo write failed: {}", defmt::Debug2Format(&e));
                }
            }
        }
        if auto_release_ms > 0
            && !torque_released
            && now.saturating_duration_since(last_pose_change_at) >= auto_release_ms
        {
            match driver.set_torque(false).await {
                Ok(()) => {
                    defmt::info!(
                        "head: torque released after {=u64} ms idle (saver: {=u64} ms)",
                        now.saturating_duration_since(last_pose_change_at),
                        auto_release_ms,
                    );
                    torque_released = true;
                }
                Err(e) => defmt::warn!("head: torque release failed: {}", defmt::Debug2Format(&e)),
            }
        }
        tick_count = tick_count.wrapping_add(1);
        if tick_count.is_multiple_of(POSITION_POLL_EVERY) {
            match embassy_time::with_timeout(
                Duration::from_millis(READ_TIMEOUT_MS),
                driver.read_pose(),
            )
            .await
            {
                Ok(Ok(actual)) => {
                    head::HEAD_POSE_ACTUAL_SIGNAL.signal(actual);
                    defmt::info!(
                        "head: cmd=({=f32}, {=f32}) actual=({=f32}, {=f32})",
                        current.pan_deg,
                        current.tilt_deg,
                        actual.pan_deg,
                        actual.tilt_deg,
                    );
                }
                Ok(Err(e)) => defmt::warn!(
                    "head: read_pose response error: {}",
                    defmt::Debug2Format(&e)
                ),
                Err(_) => {
                    defmt::warn!("head: read_pose timed out after {=u64} ms", READ_TIMEOUT_MS);
                }
            }
            // Health snapshot (voltage / temp / moving / fault) for
            // both servos, same 1 Hz cadence as the position poll.
            // Four bus round-trips per call; the doubled outer bound
            // covers a servo that stops answering mid-sweep. A silent
            // servo already trips the read_pose invariant above, so
            // this warn string stays distinct from the perf gates.
            match embassy_time::with_timeout(
                Duration::from_millis(READ_TIMEOUT_MS * 2),
                driver.read_status(),
            )
            .await
            {
                Ok(Ok(status)) => defmt::info!(
                    "head: status yaw v={=u8} t={=u8} m={} f={=u8} | pitch v={=u8} t={=u8} m={} f={=u8}",
                    status.yaw.voltage_decivolt,
                    status.yaw.temp_c,
                    status.yaw.moving,
                    status.yaw.fault,
                    status.pitch.voltage_decivolt,
                    status.pitch.temp_c,
                    status.pitch.moving,
                    status.pitch.fault,
                ),
                Ok(Err(e)) => {
                    defmt::warn!("head: status read failed: {}", defmt::Debug2Format(&e));
                }
                Err(_) => defmt::warn!("head: status sweep timed out"),
            }
        }
        Timer::after(Duration::from_millis(HEAD_PERIOD_MS)).await;
    }
}

/// Sensor-hub task. Single owner of every periodic internal-I²C0
/// consumer: FT6336U touch, `Si12T` body touch, BMI270 IMU (advanced
/// through its resumable init machine), LTR-553 ambient light, AXP2101
/// power button and battery gauge, and the PY32 LED-ring output sink.
/// Replaces the seven per-device tasks that used to contend for the
/// bus and core-0 scheduler; see
/// [`stackchan_firmware::sensor_hub`] for the schedule and degraded
/// boot behaviour.
#[embassy_executor::task]
async fn sensor_hub_task(i2c_bus: &'static board::SharedI2cBus) -> ! {
    stackchan_firmware::sensor_hub::run_sensor_hub(i2c_bus).await
}

/// IR RX task on the RMT peripheral. Decodes NEC-protocol frames
/// from the IR receiver and publishes them on [`ir::REMOTE_SIGNAL`].
#[embassy_executor::task]
async fn ir_task(
    rmt: esp_hal::peripherals::RMT<'static>,
    pin: esp_hal::peripherals::GPIO21<'static>,
) -> ! {
    ir::run_ir_loop(rmt, pin).await
}

/// Audio task. Owns the I²S0 peripheral + DMA. Runs full bring-up
/// (I²S MCLK first so ES7210 can answer I²C, both codecs over I²C,
/// AW88298 volume + un-mute, then RX + TX DMA), then runs the RX RMS
/// loop (publishing on [`audio::AUDIO_RMS_SIGNAL`]) and TX feeder
/// (boot greeting + silence) concurrently inside this single task.
#[embassy_executor::task]
async fn audio_task(peripherals: audio::AudioPeripherals) -> ! {
    audio::run_audio_task(peripherals).await
}

/// Camera task. Owns the `LCD_CAM` peripheral + `DMA_CH1` + 11 DVP pins,
/// shares the I²C0 bus for SCCB control. Runs the GC0308 register
/// init at boot, then streams continuously: alternates ping-pong DMA
/// captures and copies each completed frame into a PSRAM scratch slot,
/// publishing the slice via [`camera::CAMERA_FRAME_SIGNAL`] for the
/// render task to blit AND running the block-grid tracker on every
/// frame, with results published on [`camera::CAMERA_TRACKING_SIGNAL`].
#[embassy_executor::task]
async fn camera_task(peripherals: camera::CameraPeripherals) -> ! {
    camera::run_camera_task(peripherals).await
}

/// Watchdog supervisor. Polls per-channel heartbeat counters (audio,
/// IMU, ambient, power, head) every 5 s and warns when any falls
/// silent. See `src/watchdog.rs` for the cadence-aware logic.
#[embassy_executor::task]
async fn watchdog_task() -> ! {
    watchdog::run_watchdog_loop().await
}

/// Marks a freshly OTA'd slot valid once it survives its trial window.
/// See `ota::confirm_after_trial`.
#[embassy_executor::task]
async fn ota_trial_task() {
    stackchan_firmware::ota::confirm_after_trial().await;
}

/// Clears the crash streak after the firmware has stayed up for a full
/// health window. A single isolated panic then self-heals without ever
/// reaching Recovery mode; only *consecutive* crashes within the window
/// accumulate toward the limit.
#[embassy_executor::task]
async fn health_task() {
    Timer::after(Duration::from_millis(HEALTH_WINDOW_MS)).await;
    stackchan_firmware::boot_state::note_healthy();
    defmt::info!("health: stable {=u64} s — crash streak cleared", HEALTH_WINDOW_MS / 1000);
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));

    // Two heap regions registered with the single `esp_alloc::HEAP`:
    //   1. Internal SRAM (reclaimed post-init) — fast, small, first-preference
    //      for the embassy task arena, defmt buffers, and short-lived allocs.
    //   2. External PSRAM — 8 MiB of slower memory the 150 KiB framebuffer
    //      lives in. Registered second so small allocs don't waste PSRAM.
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: HEAP_SIZE);
    esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);
    defmt::info!(
        "heap: internal_free={=usize}",
        esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into()),
    );

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);

    // ---- Reliability: boot mode + hardware watchdog -----------------
    // Decide Normal vs Recovery from the RTC-backed streak BEFORE any
    // subsystem that can panic is brought up. A manual `POST /restart`
    // override wins over the streak (so an operator can force either
    // mode); otherwise three consecutive panics trip Recovery.
    let requested = stackchan_firmware::boot_state::take_request();
    let streak = stackchan_firmware::boot_state::crash_streak();
    let recovery = match requested {
        Some(stackchan_firmware::boot_state::RequestedMode::Recovery) => true,
        Some(stackchan_firmware::boot_state::RequestedMode::Normal) => false,
        None => streak >= CRASH_STREAK_LIMIT,
    };
    // Recovery is a soft landing, not a permanent state: clear the
    // streak so a healthy Recovery boot does not stay pinned there.
    if recovery {
        stackchan_firmware::boot_state::note_healthy();
    }
    stackchan_firmware::boot_state::set_current_mode(recovery);
    defmt::info!(
        "boot mode: {=str} (crash_streak={=u32}, requested={=bool})",
        if recovery { "recovery" } else { "normal" },
        streak,
        requested.is_some(),
    );

    // Arm the TIMG0 hardware watchdog. `esp_hal::init()` disables all
    // WDTs, so without this a wedged executor hangs forever with no
    // path back. `watchdog_task` feeds it every 5 s; four missed feeds
    // (20 s) hard-reset the chip. Recovery mode gets the same guard.
    let mut hw_wdt = Wdt::<esp_hal::peripherals::TIMG0<'static>>::new();
    hw_wdt.set_timeout(MwdtStage::Stage0, HW_WDT_TIMEOUT);
    hw_wdt.enable();
    stackchan_firmware::watchdog::install_hw_wdt(hw_wdt);
    defmt::info!("hw watchdog: armed, {=u64} s timeout", HW_WDT_TIMEOUT.as_secs());

    // Runs before LCD, SD, or radio bring-up so a crashing update
    // rolls back before it can crash again. Peeks the crash latch
    // rather than draining it: a rollback reset leaves the panic for
    // the recovered image to save.
    let mut flash = peripherals.FLASH;
    let boot_image = stackchan_firmware::ota::check_boot_image(
        flash.reborrow(),
        stackchan_firmware::crash::latch_pending(),
    );

    // Drain the crash latch now, before anything else can panic, so
    // the next boot's OTA check only sees a crash from this boot. The
    // SD branch further down writes the snapshot to CRASH.LOG.
    let crash = stackchan_firmware::crash::consume_latch();
    if let Some(snap) = &crash {
        defmt::warn!(
            "crash recovery: previous boot panicked at {=str}:{=u32}",
            snap.file_str(),
            snap.line,
        );
    }

    // Park the FLASH peripheral for the OTA path so a later
    // `POST /firmware/update` can claim it without re-acquiring
    // peripherals from main. No-op cost when OTA isn't enabled at
    // build time: the static slot still gets populated, but
    // `perform_update` returns `Disabled` before reading it.
    stackchan_firmware::ota::install_flash_peripheral(flash);

    defmt::info!(
        "stackchan-firmware v{} — CoreS3 boot",
        env!("CARGO_PKG_VERSION")
    );

    let mut delay = Delay;
    let mut board_io = board::bringup(
        peripherals.I2C0,
        peripherals.UART1,
        peripherals.GPIO12,
        peripherals.GPIO11,
        peripherals.GPIO6,
        peripherals.GPIO7,
        &mut delay,
    )
    .await;

    // CoreS3 LCD (ILI9342C) on SPI2.
    //   SCK  = GPIO36
    //   MOSI = GPIO37
    //   CS   = GPIO3  (active low)
    //   DC   = GPIO35 (0 = command, 1 = data)
    //   RST  = AW9523 P1_1 (handled above — mipidsi sees `NoResetPin`)
    //   BL   = AXP2101 BLDO1 (handled by `enable_lcd_rails`)
    let spi_cfg = SpiConfig::default()
        .with_frequency(Rate::from_hz(sd_spi::LCD_SCK_HZ))
        .with_mode(SpiMode::_0);
    let spi_bus = match Spi::new(peripherals.SPI2, spi_cfg) {
        Ok(bus) => bus
            .with_sck(peripherals.GPIO36)
            .with_mosi(peripherals.GPIO37),
        Err(e) => defmt::panic!("SPI2 config rejected: {}", defmt::Debug2Format(&e)),
    };
    let cs = Output::new(peripherals.GPIO3, Level::High, OutputConfig::default());
    // GPIO35 is dual-purpose on CoreS3: LCD DC (output) AND SD-card MISO
    // (input) share this one physical pin. A `Flex` drives DC for the LCD
    // while keeping its input buffer live so the SPI2 peripheral can sample
    // the SD card; `sd_spi` toggles the output-enable per SD transaction so
    // the card can drive the line. The FSPIQ→GPIO35 matrix route below is the
    // other half: without it SPI2 reads an unconnected input (0x00) and SD
    // card init spins forever in embedded-sdmmc's CMD0 loop.
    let mut dc = Flex::new(peripherals.GPIO35);
    dc.apply_output_config(&OutputConfig::default());
    dc.set_output_enable(true);
    dc.set_input_enable(true);
    dc.set_low();
    InputSignal::FSPIQ.connect_to(&dc);

    // SPI2 is shared territory on CoreS3: LCD + SD card both sit on
    // SCK=GPIO36 + MOSI=GPIO37, and SD MISO is wired to GPIO35 — the
    // same physical pin as LCD DC. Park the bus in a `'static RefCell`
    // so each peripheral can hold its own `RefCellDevice` against the
    // same underlying `Spi` without contention.
    #[allow(clippy::items_after_statements)]
    static SPI2_BUS: StaticCell<RefCell<Spi<'static, Blocking>>> = StaticCell::new();
    let spi_bus = SPI2_BUS.init(RefCell::new(spi_bus));

    let spi_device = match RefCellDevice::new(spi_bus, cs, Delay) {
        Ok(dev) => TimedSpiDevice::new(dev),
        Err(e) => defmt::panic!("RefCellDevice init failed: {}", defmt::Debug2Format(&e)),
    };

    // mipidsi's `SpiInterface` batches pixel writes through a caller-owned
    // buffer. 4 KiB ≈ 2048 px per SPI transaction — a good speed/RAM balance
    // for 320x240 clears on the internal SRAM heap. Parked in a `StaticCell`
    // so the buffer outlives this frame and never needs reallocation.
    #[allow(clippy::items_after_statements)]
    static SPI_DI_BUF: StaticCell<[u8; 4096]> = StaticCell::new();
    let spi_di_buf = SPI_DI_BUF.init([0u8; 4096]);
    let di = SpiInterface::new(spi_device, dc, spi_di_buf);

    // `NoResetPin` is implied by omitting `.reset_pin(...)` — the hardware
    // reset is already done via AW9523 above. BGR color order matches the
    // CoreS3 panel wiring; without `invert_colors` the image appears as a
    // color-inverted negative on this specific module.
    let display: LcdDisplay = match Builder::new(ILI9342CRgb565, di)
        .display_size(320, 240)
        .color_order(ColorOrder::Bgr)
        .invert_colors(ColorInversion::Inverted)
        .init(&mut Delay)
    {
        Ok(d) => d,
        Err(e) => defmt::panic!("mipidsi init failed: {}", defmt::Debug2Format(&e)),
    };
    defmt::info!("ILI9342C ready — spawning render task");

    // SD-card boot config (offline-first). The SD shares SPI2 with
    // the LCD and routes its MISO line to GPIO35 — the same pin the
    // LCD uses as DC — so `SdSpiDevice` flips GPIO35's OE bit per CS
    // edge (see `sd_spi.rs`). A missing card or unparseable file is
    // not fatal: the firmware logs a warn and uses `Config::default`.
    let sd_cs = Output::new(peripherals.GPIO4, Level::High, OutputConfig::default());
    let mut net_config = match storage::Storage::mount(spi_bus, sd_cs) {
        Ok(mut sd) => {
            let cfg = match sd.read_config() {
                Ok(c) => {
                    storage::log_config_summary(&c);
                    // Mirror credentials into RTC RAM so a later boot
                    // whose SD card is unreadable can still join Wi-Fi
                    // and stay reachable for recovery.
                    stackchan_firmware::boot_state::cache_wifi(&c.wifi.ssid, &c.wifi.psk);
                    c
                }
                Err(e) => {
                    defmt::warn!("SD: read /sd/STACKCHAN.RON failed ({}); using defaults", e);
                    stackchan_net::Config::default()
                }
            };
            // Park the mounted storage handle in the shared mutex so
            // PUT /settings can write back without re-mounting, and
            // mirror the read config into the snapshot so GET /settings
            // sees what's actually persisted.
            storage::install_storage(sd).await;
            *storage::CONFIG_SNAPSHOT.lock().await = Some(cfg.clone());
            // Mirror persisted audio settings into the live snapshot
            // so `GET /state` shows the right volume / mute on the
            // first request — and so the SSE stream stays consistent
            // with what the amp actually applies at boot.
            net::snapshot::update_audio(cfg.audio);
            // If the previous boot panicked, write the snapshot drained
            // from the crash latch at boot to /sd/CRASH.LOG so
            // `GET /crash` can surface it to the operator. A failed SD
            // write is logged but not fatal — defmt still has the
            // panic line for anyone watching the console.
            if let Some(snap) = &crash {
                // Record the true hardware reset cause (software reset
                // from the panic handler, power-on, brown-out, WDT...).
                // Previously this was hardcoded to "panic", which hid
                // whether the recovery path actually reset the chip.
                let reason = esp_hal::system::reset_reason().map_or_else(
                    || alloc::string::String::from("unknown"),
                    |r| alloc::format!("{r:?}"),
                );
                let log = stackchan_firmware::crash::render_log_entry(snap, &reason);
                // Match the SD-write outcome so a failure logs the
                // panic body to defmt; without this the message
                // disappears across the reboot if SD write fails.
                match storage::with_storage(|s| s.write_crash(&log)).await {
                    Some(Ok(())) => {}
                    Some(Err(e)) => defmt::warn!(
                        "crash recovery: SD write failed ({}); message={=str}",
                        defmt::Debug2Format(&e),
                        snap.message_str(),
                    ),
                    None => defmt::warn!(
                        "crash recovery: storage not mounted; message={=str}",
                        snap.message_str(),
                    ),
                }
            }
            // Restore the operator-tuned palette + mood from the
            // SD-backed runtime store. Tolerant of a missing /
            // malformed file: any failure leaves the cache (and the
            // signal fan-out below) at variant defaults.
            let runtime = stackchan_firmware::runtime_store::load_into_cache(&cfg.appearance).await;
            net::http::PALETTE_SIGNAL.signal(runtime.palette);
            net::http::MOOD_SIGNAL.signal(runtime.mood);
            net::http::FACE_GEOMETRY_SIGNAL.signal(runtime.face_geometry);
            // Seed the head task's offset signal + cache directly so
            // the first head tick already applies the persisted trim.
            // Without the explicit cache seed, `GET /head/offsets`
            // would return zero between boot and the head task's
            // first signal-drain.
            head::OFFSETS_SIGNAL.signal(runtime.head_offsets);
            head::OFFSETS_CACHE.lock(|cell| cell.set(runtime.head_offsets));
            defmt::info!(
                "runtime store: restored palette={=str} mood={=str} face_geometry={=str} head_offsets=({=f32}, {=f32})",
                runtime.palette.wire_str(),
                runtime.mood.wire_str(),
                runtime.face_geometry.wire_str(),
                runtime.head_offsets.yaw_offset_deg,
                runtime.head_offsets.tilt_offset_deg,
            );
            cfg
        }
        Err(e) => {
            defmt::warn!(
                "SD: mount failed ({}); booting offline-first with defaults",
                e
            );
            // No SD ⇒ leave CONFIG_SNAPSHOT as None so GET /settings
            // returns 503 (matches PUT /settings, which also 503s).
            stackchan_net::Config::default()
        }
    };

    // Reliability: if the SD card was unreadable but a previous boot
    // mirrored credentials into RTC RAM, restore them so Wi-Fi still
    // comes up and the device remains reachable for recovery. Without
    // this, an SD fault means empty SSID → no network → no way in.
    if net_config.wifi.ssid.trim().is_empty()
        && let Some((ssid, psk)) = stackchan_firmware::boot_state::cached_wifi()
    {
        defmt::warn!(
            "wifi: SD credentials unavailable — using RTC-cached SSID {=str}",
            ssid.as_str()
        );
        net_config.wifi.ssid = ssid;
        net_config.wifi.psk = psk;
    }
    // Cryptographic-grade entropy for BLE Secure Connections pairing.
    // `TrngSource` mixes the ESP32-S3's RNG block with ADC1 noise; once
    // active, `Trng::try_new()` succeeds anywhere in the firmware.
    // Parked in a `StaticCell` so the entropy source lives forever —
    // dropping it would silently downgrade `Trng` reads to plain RNG
    // (which esp-hal explicitly does not assert as cryptographic).
    #[allow(clippy::items_after_statements)]
    static TRNG_SOURCE: StaticCell<esp_hal::rng::TrngSource<'static>> = StaticCell::new();
    let _trng_source = TRNG_SOURCE.init(esp_hal::rng::TrngSource::new(
        peripherals.RNG,
        peripherals.ADC1,
    ));

    // Bring up the radio + Wi-Fi station + embassy-net TCP/IP stack.
    // `esp_rtos::start` ran at boot (line above), which `esp_radio::init`
    // requires before claiming the WIFI peripheral. Both the
    // `Controller` and `WifiController` live in static cells so the
    // spawned tasks can borrow them for `'static`.
    #[allow(clippy::items_after_statements)]
    static RADIO: StaticCell<esp_radio::Controller<'static>> = StaticCell::new();
    let radio = match esp_radio::init() {
        Ok(c) => RADIO.init(c),
        Err(e) => defmt::panic!("esp-radio init failed: {}", defmt::Debug2Format(&e)),
    };
    let (wifi_controller, interfaces) =
        match esp_radio::wifi::new(radio, peripherals.WIFI, esp_radio::wifi::Config::default()) {
            Ok(r) => r,
            Err(e) => defmt::panic!("wifi::new failed: {}", defmt::Debug2Format(&e)),
        };

    let net_rng = Rng::new();
    let net_seed: u64 = u64::from(net_rng.random()) | (u64::from(net_rng.random()) << 32);
    let stack_resources = net::stack::STACK_RESOURCES
        .init(embassy_net::StackResources::<{ net::stack::STACK_SOCKETS }>::new());
    let (net_stack, net_runner) = embassy_net::new(
        interfaces.sta,
        embassy_net::Config::dhcpv4(embassy_net::DhcpConfig::default()),
        stack_resources,
        net_seed,
    );
    if let Err(e) = spawner.spawn(net::stack::net_runner_task(net_runner)) {
        defmt::panic!("spawn(net_runner_task) failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = spawner.spawn(net::wifi::wifi_task(
        wifi_controller,
        net_stack,
        net_config.wifi.ssid.clone(),
        net_config.wifi.psk.clone(),
    )) {
        defmt::panic!("spawn(wifi_task) failed: {}", defmt::Debug2Format(&e));
    }
    // ESP-NOW receive task. Boots inert when `esp_now.enabled = false`
    // — the task exits without claiming the radio queue. With it
    // enabled, `interfaces.esp_now` is the handle gated behind the
    // `esp-now` feature on `esp-radio`.
    if let Err(e) = spawner.spawn(net::esp_now::esp_now_task(
        interfaces.esp_now,
        net_config.esp_now.clone(),
    )) {
        defmt::panic!("spawn(esp_now_task) failed: {}", defmt::Debug2Format(&e));
    }
    let sntp_rtc_bus = SharedI2c::new(board_io.i2c_bus);
    if let Err(e) = spawner.spawn(net::sntp::sntp_task(
        net_stack,
        sntp_rtc_bus,
        net_config.time.sntp_servers.clone(),
    )) {
        defmt::panic!("spawn(sntp_task) failed: {}", defmt::Debug2Format(&e));
    }
    for _ in 0..net::http::HTTP_WORKER_COUNT {
        if let Err(e) = spawner.spawn(net::http::http_worker(net_stack)) {
            defmt::panic!("spawn(http_worker) failed: {}", defmt::Debug2Format(&e));
        }
    }
    if let Err(e) = spawner.spawn(net::mdns::mdns_task(
        net_stack,
        net_config.mdns.hostname.clone(),
        net_config.behavior.follower_leader_hostname.clone(),
    )) {
        defmt::panic!("spawn(mdns_task) failed: {}", defmt::Debug2Format(&e));
    }

    // Mimic-follower — opt-in via
    // `behavior.follower_leader_hostname`. Empty hostname parks
    // the task; non-empty drains LEADER_POSE_SIGNAL (set by
    // mdns_task's serve_loop when an inbound TXT matches) into
    // RemoteCommand::LookAt holds.
    if let Err(e) = spawner.spawn(net::mdns_follower::follower_task(
        net_config.behavior.follower_leader_hostname.clone(),
    )) {
        defmt::panic!(
            "spawn(mdns_follower::follower_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // UDP audio debug stream — opt-in via
    // `behavior.audio_debug_udp_target`. Empty target parks the task
    // immediately; non-empty subscribes to AUDIO_FRAME_PUBSUB and
    // forwards each frame as a raw little-endian s16 datagram.
    if let Err(e) = spawner.spawn(stackchan_firmware::audio_debug::audio_debug_task(
        net_stack,
        net_config.behavior.audio_debug_udp_target.clone(),
    )) {
        defmt::panic!(
            "spawn(audio_debug_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // Per-device session identifier sent on every sidecar POST as
    // `X-Session-Id`. Persisted as a canonical UUIDv4 in
    // `/sd/SESSION.UUID` so the sidecar can scope conversation
    // memory to this physical unit across reboots. First boot mints
    // a fresh ID; SD-less boots get an ephemeral ID that rotates
    // each cold start (degraded mode — the sidecar simply sees a
    // new conversation each time).
    let session_uuid: alloc::string::String = match storage::with_storage(
        stackchan_firmware::storage::Storage::read_session_uuid,
    )
    .await
    {
        Some(Ok(Some(s))) if !s.is_empty() => {
            defmt::info!("sidecar session: hydrated {=str}", s.as_str());
            s
        }
        other => {
            if let Some(Err(ref e)) = other {
                defmt::warn!(
                    "sidecar session: read /sd/SESSION.UUID failed ({}); minting fresh",
                    e
                );
            }
            let rng = Rng::new();
            let mut bytes = [0_u8; 16];
            for chunk in bytes.chunks_mut(4) {
                chunk.copy_from_slice(&rng.random().to_le_bytes());
            }
            let minted = stackchan_firmware::agent_sidecar::format_uuid_v4(bytes);
            match storage::with_storage(|s| s.write_session_uuid(&minted)).await {
                Some(Ok(())) => {
                    defmt::info!(
                        "sidecar session: minted + persisted {=str}",
                        minted.as_str()
                    );
                }
                Some(Err(e)) => defmt::warn!(
                    "sidecar session: persist failed ({}); ID will rotate next boot",
                    e
                ),
                None => defmt::info!(
                    "sidecar session: SD not mounted; ephemeral {=str}",
                    minted.as_str()
                ),
            }
            minted
        }
    };

    // Sidecar agent client — opt-in via
    // `behavior.agent_sidecar_url`. Empty URL parks the task; a
    // configured URL turns `POST /listen` into a PCM capture +
    // HTTP round-trip to the operator's sidecar. Replies surface
    // on the toast band and (if `emotion` is set) drive a
    // `SetEmotion` through `REMOTE_COMMAND_QUEUE`.
    if let Err(e) = spawner.spawn(stackchan_firmware::agent_sidecar::agent_sidecar_task(
        net_stack,
        net_config.behavior.agent_sidecar_url.clone(),
        net_config.behavior.agent_sidecar_token.clone(),
        session_uuid.clone(),
        net_config.behavior.persona_name.clone(),
    )) {
        defmt::panic!(
            "spawn(agent_sidecar_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // VoiceVox synthesis — opt-in via `behavior.voicevox_url`. Empty
    // URL parks the task; a configured URL turns a sidecar reply with
    // no sidecar-synthesised audio into a two-step VoiceVox round-trip
    // that enqueues the spoken WAV on `AUDIO_TX_QUEUE`.
    if let Err(e) = spawner.spawn(stackchan_firmware::voicevox::voicevox_task(
        net_stack,
        net_config.behavior.voicevox_url.clone(),
        net_config.behavior.voicevox_speaker_id,
    )) {
        defmt::panic!("spawn(voicevox_task) failed: {}", defmt::Debug2Format(&e));
    }

    // On-device wake-word detector — opt-in via
    // `behavior.wake_word_enabled`. The detector subscribes to
    // `AUDIO_FRAME_PUBSUB`, frames each 20 ms frame into 30 ms
    // chunks, and runs ESP-SR `WakeNet` on the packed `srmodels.bin`
    // registry linked into the image. A positive detection signals
    // `REMOTE_COMMAND_QUEUE` with `RemoteCommand::StartListen`,
    // converging on the same path operator-initiated `POST /listen`
    // takes — sidecar PCM capture plus the cosmetic modifier graph
    // (`Attention::Listening`, ear decorator, ack chirp).
    // `behavior.wake_word_model` names the packed model directory
    // (empty selects the `wn9_hiesp` default); `wake_word_enabled =
    // false` parks the task before it touches the registry.
    let mut wake_word_model: heapless::String<32> = heapless::String::new();
    if wake_word_model
        .push_str(&net_config.behavior.wake_word_model)
        .is_err()
    {
        // SD-loaded configs skip `Config::validate`, so a hand-edited
        // over-long name lands here; fall back to the default model.
        defmt::warn!(
            "wake-word: model name {:?} exceeds 32 bytes; using default",
            defmt::Debug2Format(&net_config.behavior.wake_word_model),
        );
    }
    let mut model_str = heapless::String::<32>::new();
    let _ = model_str.push_str(&net_config.behavior.wake_word_model);
    // Recovery mode gates off the most recently introduced, highest-
    // risk subsystem (WakeNet / ESP-SR) so a deterministic crash there
    // cannot pin the device in a reset loop. The operator can still
    // reach HTTP to diagnose and explicitly leave Recovery.
    let wake_word_enabled = net_config.behavior.wake_word_enabled && !recovery;
    if recovery && net_config.behavior.wake_word_enabled {
        defmt::warn!("recovery: WakeNet gated off (suspected crash source)");
    }
    // `wake_word_task` is spawned onto the second core's executor
    // alongside the camera task below — see the `start_second_core`
    // block after `camera_periph` is assembled.

    // Spoken locale for firmware-initiated speech (chime / reminders /
    // desktop-permission chirps). Empty `behavior.speech_locale` resolves
    // to the variant default (English) — same `from_wire_str` +
    // `unwrap_or_default` pattern the appearance config uses above.
    // Operator-driven `POST /speak` / BLE commands carry their own locale
    // and are unaffected. Captured at spawn; changes need a reboot.
    let speech_locale = stackchan_core::Locale::from_wire_str(&net_config.behavior.speech_locale)
        .unwrap_or_default();

    // Hourly chime — opt-in via `behavior.hourly_chime_enabled`. The
    // task exits early when disabled, so the spawn is unconditional.
    if let Err(e) = spawner.spawn(stackchan_firmware::chime::chime_task(
        board_io.i2c_bus,
        net_config.behavior.hourly_chime_enabled,
        speech_locale,
    )) {
        defmt::panic!("spawn(chime_task) failed: {}", defmt::Debug2Format(&e));
    }

    // Desktop time-sync writer — pushes desktop-supplied epoch
    // seconds into the BM8563 when `desktop_control` receives a
    // `{"time":[..]}` message. Coexists with the SNTP RTC writer
    // via the shared I²C bus mutex.
    if let Err(e) = spawner.spawn(stackchan_firmware::desktop_time::desktop_time_task(
        board_io.i2c_bus,
    )) {
        defmt::panic!(
            "spawn(desktop_time_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // Reminder dispatcher — drains due reminders at 1 Hz and routes
    // them through `REMOTE_COMMAND_QUEUE` for the speak path. The
    // queue is empty at boot so the task is a low-cost noop until an
    // operator schedules one via MCP `create_reminder`.
    if let Err(e) = spawner.spawn(stackchan_firmware::reminders::reminders_task(speech_locale)) {
        defmt::panic!("spawn(reminders_task) failed: {}", defmt::Debug2Format(&e));
    }

    // Sensor history sampler — snapshots the live sensors readings
    // at 1 Hz into a 60-entry ring. Read via MCP `get_sensor_history`
    // for LLM grounding ("what was the IMU doing 10 seconds ago?"); a
    // dormant buffer otherwise.
    if let Err(e) = spawner.spawn(stackchan_firmware::sensor_history::sensor_history_task()) {
        defmt::panic!(
            "spawn(sensor_history_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // BLE peripheral — brought up ONLY when no Wi-Fi SSID is configured.
    // BLE (Hardware Buddy bridge) and Wi-Fi (HTTP/MCP plane) are mutually
    // exclusive: running both needs radio coexistence, whose buffers plus
    // BLE's own exhaust the scarce internal-SRAM heap and make the Wi-Fi MAC
    // fail to start with `NoMem`. With an SSID present we skip BLE so the
    // Wi-Fi stack gets that internal RAM. Address + name derive from the
    // eFuse MAC for a stable cross-reboot identity.
    if net_config.wifi.ssid.trim().is_empty() {
        #[allow(clippy::items_after_statements)]
        static BLE_NAME: StaticCell<heapless::String<32>> = StaticCell::new();
        let ble_mac = esp_hal::efuse::Efuse::mac_address();
        // First, try the operator-supplied name from
        // `/sd/DEVICE.NAM` (set via the Hardware Buddy `cmd:name`
        // message). Fall back to the MAC-suffixed default. The name
        // must start with `Claude` so the Hardware Buddy picker filters
        // us in; the default does, and a desktop-set override is
        // assumed to as well — we don't enforce the prefix.
        let persisted_name = stackchan_firmware::storage::with_storage(
            stackchan_firmware::storage::FirmwareStorage::read_device_name,
        )
        .await
        .and_then(|r| match r {
            Ok(opt) => opt,
            Err(e) => {
                defmt::warn!(
                    "ble: device name read failed ({}); using MAC-suffixed default",
                    defmt::Debug2Format(&e)
                );
                None
            }
        });
        let ble_name: &'static str = {
            use core::fmt::Write as _;
            let mut s: heapless::String<32> = heapless::String::new();
            if let Some(name) = persisted_name.as_deref() {
                // Cap at heapless::String<32>'s capacity. Operator
                // names longer than the BLE GAP 22-byte limit will be
                // rejected by the advertise layer; here we just keep
                // the buffer write infallible.
                let n = name.len().min(32);
                if let Err(e) = s.push_str(&name[..n]) {
                    defmt::panic!("ble: name copy failed: {}", defmt::Debug2Format(&e));
                }
            } else if let Err(e) = write!(
                &mut s,
                "Claude stk-{:02x}{:02x}{:02x}",
                ble_mac[3], ble_mac[4], ble_mac[5]
            ) {
                defmt::panic!("ble: name format failed: {}", defmt::Debug2Format(&e));
            }
            BLE_NAME.init(s).as_str()
        };
        defmt::info!("ble: advertising as {=str}", ble_name);
        let ble_connector = match esp_radio::ble::controller::BleConnector::new(
            radio,
            peripherals.BT,
            esp_radio::ble::Config::default(),
        ) {
            Ok(c) => c,
            Err(e) => defmt::panic!(
                "ble: BleConnector::new failed ({})",
                defmt::Debug2Format(&e)
            ),
        };
        let ble_controller: trouble_host::prelude::ExternalController<_, 20> =
            trouble_host::prelude::ExternalController::new(ble_connector);
        if let Err(e) = spawner.spawn(ble::ble_task(ble::BleTaskConfig {
            controller: ble_controller,
            address_bytes: ble_mac,
            local_name: ble_name,
        })) {
            defmt::panic!("spawn(ble_task) failed: {}", defmt::Debug2Format(&e));
        }
    } else {
        defmt::info!(
            "ble: skipped — Wi-Fi SSID configured; BLE and Wi-Fi are mutually exclusive to fit internal SRAM"
        );
    }

    if let Err(e) = spawner
        .spawn(stackchan_firmware::desktop_permission::desktop_permission_task(speech_locale))
    {
        defmt::panic!(
            "spawn(desktop_permission_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    if let Err(e) = spawner.spawn(stackchan_firmware::desktop_render::desktop_render_task()) {
        defmt::panic!(
            "spawn(desktop_render_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    if let Err(e) = spawner.spawn(stackchan_firmware::desktop_control::desktop_control_task()) {
        defmt::panic!(
            "spawn(desktop_control_task) failed: {}",
            defmt::Debug2Format(&e)
        );
    }

    // Sample the chip's hardware RNG twice — once for IdleDrift
    // (eyes), once for IdleHeadDrift (head). Using independent seeds
    // keeps the two idle schedules from drifting in lockstep across a
    // multi-unit deployment AND from being correlated within a single
    // unit. xorshift32 forbids zero, so re-roll on the (1 in 2^32)
    // chance we hit it — the loop almost always exits first try.
    let rng = Rng::new();
    let sample_seed = || loop {
        if let Some(s) = NonZeroU32::new(rng.random()) {
            return s;
        }
    };
    let drift_seed = sample_seed();
    let head_drift_seed = sample_seed();
    let micro_expression_seed = sample_seed();
    defmt::info!(
        "idle seeds: eye={=u32:#010x} head={=u32:#010x} micro_expr={=u32:#010x}",
        drift_seed.get(),
        head_drift_seed.get(),
        micro_expression_seed.get()
    );

    if let Err(e) = spawner.spawn(render_task(
        display,
        drift_seed,
        head_drift_seed,
        micro_expression_seed,
    )) {
        defmt::panic!("spawn render_task failed: {}", defmt::Debug2Format(&e));
    }
    // Seed the per-unit head trim from the boot config before the head
    // task takes ownership of the driver. The boot-nod in `bringup` ran
    // with the compile-time defaults; from here the live trim overrides
    // them. No SD / no config block leaves the compile-time defaults in
    // place (offline-first).
    board_io
        .head
        .set_trims(net_config.head.pan_trim_deg, net_config.head.tilt_trim_deg);
    defmt::info!(
        "head trim: pan={=f32}° tilt={=f32}° (boot config)",
        net_config.head.pan_trim_deg,
        net_config.head.tilt_trim_deg,
    );
    if let Err(e) = spawner.spawn(head_task(board_io.head)) {
        defmt::panic!("spawn head_task failed: {}", defmt::Debug2Format(&e));
    }
    // One sensor-hub task replaces the seven per-device I²C0 polling
    // tasks (touch, body touch, IMU, ambient, button, LED ring, power).
    // It borrows the shared bus handle and constructs a per-device
    // `SharedI2c` inside its own loop; rare bus users (chime, camera
    // SCCB, SNTP RTC writes, desktop time) keep their handles.
    if let Err(e) = spawner.spawn(sensor_hub_task(board_io.i2c_bus)) {
        defmt::panic!("spawn sensor_hub_task failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = spawner.spawn(ir_task(peripherals.RMT, peripherals.GPIO21)) {
        defmt::panic!("spawn ir_task failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = spawner.spawn(watchdog_task()) {
        defmt::panic!("spawn watchdog_task failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = spawner.spawn(health_task()) {
        defmt::panic!("spawn health_task failed: {}", defmt::Debug2Format(&e));
    }

    // Recovery mode: park the head via the operator-sleep path. The
    // sleep task releases servo torque and stops issuing poses, which
    // removes the current spikes that made USB-Serial-JTAG drop during
    // calibration — the bus stays up so the device remains reachable.
    // Uses the existing, runtime-verified sleep gate rather than
    // skipping `head_task` (which owns the servo driver peripheral).
    if recovery {
        sleep::SLEEP_SIGNAL.signal(sleep::SleepState::Sleeping);
        defmt::warn!("recovery: head parked (sleep), WakeNet gated — HTTP remains up");
    }

    if boot_image == stackchan_firmware::ota::BootImage::Trial
        && let Err(e) = spawner.spawn(ota_trial_task())
    {
        defmt::warn!(
            "spawn ota_trial_task failed: {}; slot stays in trial",
            defmt::Debug2Format(&e)
        );
    }

    // Audio subsystem. The task owns I²S0 + DMA + audio pins and
    // runs the full bring-up sequence itself (I²S MCLK first, then
    // AW88298, then ES7210). Failures inside the task log-and-park —
    // audio degrades to "silent mic, muted speaker" rather than
    // halting the avatar.
    let audio_periph = audio::AudioPeripherals {
        i2s: peripherals.I2S0,
        dma: peripherals.DMA_CH0,
        mclk: peripherals.GPIO0,
        bclk: peripherals.GPIO34,
        ws: peripherals.GPIO33,
        din: peripherals.GPIO14,
        dout: peripherals.GPIO13,
        amp_bus: SharedI2c::new(board_io.i2c_bus),
        adc_bus: SharedI2c::new(board_io.i2c_bus),
    };
    if let Err(e) = spawner.spawn(audio_task(audio_periph)) {
        defmt::panic!("spawn audio_task failed: {}", defmt::Debug2Format(&e));
    }

    // Camera subsystem. The task owns LCD_CAM + DMA_CH1 + the 11 DVP
    // pins and shares the existing I²C0 bus for SCCB control. It
    // runs SCCB init + LCD_CAM construction once at boot, then
    // streams continuously: each frame is published on
    // `CAMERA_FRAME_SIGNAL` for preview AND fed through the block-
    // grid tracker, with the result landing on
    // `CAMERA_TRACKING_SIGNAL` for the engine. Failures inside the
    // task log-and-park — camera silently degrades to "no preview /
    // no tracking" while the rest of the avatar keeps running.
    let camera_periph = camera::CameraPeripherals {
        lcd_cam: peripherals.LCD_CAM,
        dma: peripherals.DMA_CH1,
        i2c: SharedI2c::new(board_io.i2c_bus),
        pclk: peripherals.GPIO45,
        href: peripherals.GPIO38,
        vsync: peripherals.GPIO46,
        d0: peripherals.GPIO39,
        d1: peripherals.GPIO40,
        d2: peripherals.GPIO41,
        d3: peripherals.GPIO42,
        d4: peripherals.GPIO15,
        d5: peripherals.GPIO16,
        d6: peripherals.GPIO48,
        d7: peripherals.GPIO47,
    };
    // Second-core executor: WakeNet `detect` blocks ~9.25 ms per
    // 32 ms chunk (~29 % CPU) and the camera tracker + face cascade
    // block ~9 ms per frame + ~230 ms per cascade frame (~22 % CPU).
    // Both are synchronous compute loops that cannot yield mid-call;
    // on the single core-0 executor they left 10–20 ms I²C / head /
    // audio polls starved for hundreds of ms. Running them on the
    // ESP32-S3's second core (its own thread-mode embassy executor)
    // keeps core 0 free for the real-time I/O and render loops.
    // `esp-radio` was initialised above on core 0 and records
    // `Cpu::current()` as its task core, so Wi-Fi stays on core 0.
    let sw_ints = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    #[allow(clippy::items_after_statements)]
    static CORE1_STACK: StaticCell<Stack<{ 24 * 1024 }>> = StaticCell::new();
    #[allow(clippy::items_after_statements)]
    static CORE1_EXECUTOR: StaticCell<esp_rtos::embassy::Executor> = StaticCell::new();
    esp_rtos::start_second_core(
        peripherals.CPU_CTRL,
        sw_ints.software_interrupt0,
        sw_ints.software_interrupt1,
        CORE1_STACK.init(Stack::new()),
        move || {
            let executor = CORE1_EXECUTOR.init(esp_rtos::embassy::Executor::new());
            executor.run(|spawner| {
                if let Err(e) = spawner.spawn(stackchan_firmware::wake_word::wake_word_task(
                    wake_word_enabled,
                    model_str,
                )) {
                    defmt::panic!(
                        "spawn(wake_word_task) on core1 failed: {}",
                        defmt::Debug2Format(&e)
                    );
                }
                if let Err(e) = spawner.spawn(camera_task(camera_periph)) {
                    defmt::panic!(
                        "spawn(camera_task) on core1 failed: {}",
                        defmt::Debug2Format(&e)
                    );
                }
            })
        },
    );

    // One-shot wall-clock read for the boot-log timestamp. RTC
    // failures are warn-only (logged inside `wallclock::read_datetime`);
    // we just skip the timestamped log line when no reading is
    // available. The boot greeting clips remain available for explicit
    // playback via `audio-bench`.
    let rtc_bus = SharedI2c::new(board_io.i2c_bus);
    if let Some(dt) = wallclock::read_datetime(rtc_bus).await {
        let mut rtc_buf = [0u8; 19];
        defmt::info!(
            "boot @ {=str} (RTC, UTC)",
            bm8563::format_datetime(dt, &mut rtc_buf),
        );
        // Emit a second line in local time when `time.tz` resolves to
        // a non-zero offset. Unknown labels degrade to UTC with a
        // warning so the boot log still reflects what the operator
        // sees in their config.
        let tz = stackchan_firmware::storage::CONFIG_SNAPSHOT
            .lock()
            .await
            .as_ref()
            .map(|c| c.time.tz.clone());
        if let Some(tz_label) = tz {
            match stackchan_net::tz_offset_minutes(&tz_label) {
                Some(0) => {} // UTC — first line already shows it.
                Some(offset_minutes) => {
                    let local = wallclock::apply_offset(dt, offset_minutes);
                    let mut local_buf = [0u8; 19];
                    defmt::info!(
                        "boot @ {=str} (RTC, {=str})",
                        bm8563::format_datetime(local, &mut local_buf),
                        tz_label.as_str(),
                    );
                }
                None => {
                    defmt::warn!(
                        "wallclock: unknown tz {=str} — boot local-time line skipped",
                        tz_label.as_str(),
                    );
                }
            }
        }
    }

    defmt::info!("boot complete — idle heartbeat");
    event_log::record(event_log::Kind::Lifecycle, "boot complete");
    loop {
        Timer::after(Duration::from_secs(5)).await;
        defmt::debug!("heartbeat");
    }
}
