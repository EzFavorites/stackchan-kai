//! GC0308 camera task — DVP capture into PSRAM-backed ping-pong buffers.
//!
//! Owns the ESP32-S3 `LCD_CAM` peripheral in slave mode (the camera
//! self-clocks from an on-board oscillator on the CoreS3 — XCLK is not
//! routed to a GPIO) plus the 11 DVP pins (D0..D7 + PCLK + HREF +
//! VSYNC). The camera's I²C / SCCB interface shares the existing
//! [`SharedI2c`] bus; the [`gc0308`] driver handles register-level
//! init, format selection, and stream gating.
//!
//! ## Always-on capture for tracking
//!
//! The task streams continuously from boot. The block-grid `tracker`
//! runs on every captured frame; the resulting [`TrackingObservation`]
//! is published on [`CAMERA_TRACKING_SIGNAL`] so the engine's
//! Perception/Cognition modifiers can drive head + eye motion toward
//! whatever moved.
//!
//! [`CAMERA_MODE_SIGNAL`] is **display-only** — it controls whether
//! the LCD shows the camera preview vs. the avatar; it does not gate
//! capture or tracking. Tracking observations flow regardless of
//! preview state.
//!
//! ## DMA strategy
//!
//! Two QVGA RGB565 frame buffers (320 × 240 × 2 = 150 KiB each) live in
//! PSRAM via `Box::leak`. DMA descriptors live in internal SRAM (via
//! `static mut`). The task alternates `receive(buf_a) → wait →
//! receive(buf_b) → wait`, publishing the most-recently completed
//! buffer index on [`CAMERA_FRAME_SIGNAL`] so the render task can blit
//! it to the LCD on the next render tick. There is a brief window
//! between `wait` returning and the next `receive` where incoming
//! frames are dropped — at 30 FPS the gap is small enough not to be
//! perceptible.
//!
//! ## Toggle UX
//!
//! The render task drives the visible mode change: when
//! [`CAMERA_MODE_SIGNAL`] is `true` it skips the avatar blit and instead
//! reads the latest camera buffer pointer; when `false` it resumes
//! avatar rendering. Modifiers keep ticking either way so the avatar's
//! emotion state evolves in the background.
//!
//! ## Unsafe usage
//!
//! Per the workspace policy, this module gates `unsafe` to a single
//! purpose: bridging the camera-task-owned scratch slot
//! (`&'static mut [u8]`) into the cross-task `&'static [u8]` view we
//! publish on [`CAMERA_FRAME_SIGNAL`]. The borrow checker can't
//! express "owner has mut access between frames; readers see immutable
//! access during a single frame" without a runtime mutex; we accept a
//! raw-pointer hand-off backed by `Box::leak`ed PSRAM. The two
//! ping-pong scratch slots strictly alternate, so the render task
//! never reads a slot the camera task is currently writing.

#![allow(
    unsafe_code,
    reason = "raw-pointer hand-off of leaked PSRAM scratch slots between \
              the camera and render tasks; see module docs"
)]

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::{
    dma::DmaRxBuf,
    lcd_cam::{
        ByteOrder, LcdCam,
        cam::{Camera, Config as CamConfig, EofMode},
    },
    peripherals::{
        DMA_CH1, GPIO15, GPIO16, GPIO38, GPIO39, GPIO40, GPIO41, GPIO42, GPIO45, GPIO46, GPIO47,
        GPIO48, LCD_CAM,
    },
    time::Rate,
};
use stackchan_core::{TargetCandidate, TrackingMotion, TrackingObservation};
use tracker::{
    FRONTAL_FACE, Motion, Tracker, TrackerConfig,
    cascade::{CascadeScratch, CentroidScan, FaceDetection, ScanStep},
};

use crate::board::SharedI2c;
use crate::sleep;

/// Camera frame width — QVGA (subsampled 1/2 from VGA).
pub const FRAME_WIDTH: u32 = 320;
/// Camera frame height — QVGA.
pub const FRAME_HEIGHT: u32 = 240;
/// Bytes per RGB565 pixel.
pub const BYTES_PER_PIXEL: usize = 2;
/// Total bytes in one captured QVGA RGB565 frame (= 153 600).
pub const FRAME_BYTES: usize = (FRAME_WIDTH as usize) * (FRAME_HEIGHT as usize) * BYTES_PER_PIXEL;

/// Number of ping-pong buffers. Two is enough: while DMA fills one,
/// the render task reads the other.
pub const BUFFER_COUNT: usize = 2;

/// Per-buffer descriptor count. Each ESP32-S3 DMA descriptor covers up
/// to 4095 bytes, so a 150 KiB buffer needs `ceil(153_600 / 4095) =
/// 38`. We round up to 40 to leave headroom for alignment.
const DESCRIPTORS_PER_BUFFER: usize = 40;

/// Pixel-clock frequency target.
///
/// Matches M5Stack's reference firmware (`xclk_freq_hz = 20_000_000`
/// in `M5CoreS3::GC0308`). The CoreS3 camera self-clocks at this
/// rate from an on-board oscillator; we configure the `LCD_CAM`
/// peripheral expecting that `PCLK` rate.
pub const PIXEL_CLOCK_HZ: u32 = 20_000_000;

/// LCD preview-mode toggle published by [`crate::button`].
///
/// `true` = LCD shows the camera preview. `false` = LCD shows the
/// avatar. The camera task itself ignores this signal — capture +
/// tracking are always-on. The render task is the sole consumer.
/// `Signal` semantics (latest-wins, no backlog) are correct here: a
/// rapid double-toggle just lands on whichever value the producer
/// signalled last, matching the user's intent.
pub static CAMERA_MODE_SIGNAL: Signal<CriticalSectionRawMutex, bool> = Signal::new();

/// Mirror of the render task's LCD mode: `true` while the operator has
/// the camera preview on screen.
///
/// The camera task only snapshots the completed DMA frame into the
/// scratch slot and publishes [`CAMERA_FRAME_SIGNAL`] while this is
/// set. In avatar mode (the steady state) the 153 KiB PSRAM→PSRAM copy
/// is skipped entirely: tracker and cascade already read the completed
/// DMA buffer directly before the next `receive` reuses it, and the
/// render task ignores camera frames. Measured on-device (2026-12-20)
/// the copy alone cost 33–38 ms per frame (~40 % of core 1) and its
/// PSRAM bandwidth contention stretched core-0 LCD blits from ~51 ms to
/// ~71 ms. Render stores this each tick before blitting.
pub static PREVIEW_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Capture-still trigger.
///
/// Three producers: a tap in camera-mode (render task), HTTP `POST
/// /camera/capture`, and the BLE view-service capture characteristic.
/// On each request the camera task snapshots the most recently
/// completed buffer and (a) emits a stats + thumbnail-strip log over
/// RTT, and (b) writes the raw RGB565 frame to `/sd/CAPTURE.565`.
pub static CAMERA_CAPTURE_REQUEST: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Listening-attention hint, render task → camera task.
///
/// Republished after every director tick: `true` while
/// `entity.mind.attention` is `Listening`. The camera task widens face
/// detection on the strength of this hint — when no motion candidate
/// is present and listening is active, it scans the cascade around the
/// frame centre instead of skipping. Without this widening a still
/// speaker (voice fires but they're not moving) leaves engagement at
/// `Idle`, so the head only does the cocked-up listening tilt and
/// never turns toward them.
///
/// `Signal` semantics (latest-wins) match the use, but `try_take`
/// *consumes* the value — and the camera task ticks independently of
/// the render task, so a fresh `try_take` between two render publishes
/// would read `None`. The camera task therefore shadows the hint in a
/// local boolean and only updates it when `try_take` returns `Some`,
/// preserving the last-known state across frames.
pub static LISTENING_HINT_SIGNAL: Signal<CriticalSectionRawMutex, bool> = Signal::new();

/// Most-recently completed camera frame snapshot as a static slice.
///
/// While the LCD is in camera preview mode ([`PREVIEW_ACTIVE`]) the
/// camera task copies each just-filled DMA buffer into one of two
/// scratch slots (alternating per ping-pong index) and publishes the
/// resulting `&'static [u8]` here. The render task drains this every
/// tick and blits the latest received slice directly to the LCD. In
/// avatar mode no copy happens and this signal stays idle.
///
/// Slices are `153_600` bytes each (QVGA RGB565). The scratch slots are
/// PSRAM-backed; the copy takes ~33–38 ms, which is why it only runs
/// while the preview is actually displayed.
pub static CAMERA_FRAME_SIGNAL: Signal<CriticalSectionRawMutex, &'static [u8]> = Signal::new();

/// Latest tracker observation, camera task → engine.
///
/// The camera task runs `tracker::Tracker::step` on every captured
/// frame and publishes the [`TrackingObservation`] result here.
/// Latest-wins: the engine drains this once per render tick into
/// `entity.perception.tracking`. Always-on regardless of
/// [`CAMERA_MODE_SIGNAL`] — preview gating (display) is independent
/// from tracker analysis (always running).
pub static CAMERA_TRACKING_SIGNAL: Signal<CriticalSectionRawMutex, TrackingObservation> =
    Signal::new();

/// Translate the firmware-side `tracker::Motion` into the
/// engine-side `TrackingMotion` mirror enum. Pure mapping; no logic.
const fn motion_to_engine(m: Motion) -> TrackingMotion {
    match m {
        Motion::Warmup => TrackingMotion::Warmup,
        Motion::Tracking => TrackingMotion::Tracking,
        Motion::Holding => TrackingMotion::Holding,
        Motion::Returning => TrackingMotion::Returning,
        Motion::GlobalEvent => TrackingMotion::GlobalEvent,
    }
}

/// Camera task peripherals, grouped so `main.rs` spawns the task with
/// a single `Spawner::spawn` call rather than a 14-argument function.
///
/// Mirrors [`crate::audio::AudioPeripherals`].
pub struct CameraPeripherals {
    /// `LCD_CAM` peripheral (camera half).
    pub lcd_cam: LCD_CAM<'static>,
    /// DMA channel reserved for the camera RX path. Audio claimed
    /// `DMA_CH0`; we take `DMA_CH1` — the ESP32-S3 has 5 GDMA channels.
    pub dma: DMA_CH1<'static>,
    /// I²C handle to talk to the GC0308 over SCCB. Shares the internal
    /// I²C0 bus (address `0x21`).
    pub i2c: SharedI2c,
    /// PCLK input. CoreS3 schematic: `GPIO45`.
    pub pclk: GPIO45<'static>,
    /// HREF (DE) input. CoreS3 schematic: `GPIO38`.
    pub href: GPIO38<'static>,
    /// VSYNC input. CoreS3 schematic: `GPIO46`.
    pub vsync: GPIO46<'static>,
    /// DVP D0. CoreS3 schematic: `GPIO39`.
    pub d0: GPIO39<'static>,
    /// DVP D1. CoreS3 schematic: `GPIO40`.
    pub d1: GPIO40<'static>,
    /// DVP D2. CoreS3 schematic: `GPIO41`.
    pub d2: GPIO41<'static>,
    /// DVP D3. CoreS3 schematic: `GPIO42`.
    pub d3: GPIO42<'static>,
    /// DVP D4. CoreS3 schematic: `GPIO15`.
    pub d4: GPIO15<'static>,
    /// DVP D5. CoreS3 schematic: `GPIO16`.
    pub d5: GPIO16<'static>,
    /// DVP D6. CoreS3 schematic: `GPIO48`.
    pub d6: GPIO48<'static>,
    /// DVP D7. CoreS3 schematic: `GPIO47`.
    pub d7: GPIO47<'static>,
}

/// Camera task entry point.
///
/// Runs the GC0308 SCCB init + `LCD_CAM` peripheral construction once
/// at boot, lifts the SCCB stream gate, then enters the always-on
/// capture loop. Each completed frame is copied to a scratch slot,
/// published on [`CAMERA_FRAME_SIGNAL`] for the render task's preview
/// blit, and fed through `tracker::Tracker::step` — the resulting
/// [`TrackingObservation`] lands on [`CAMERA_TRACKING_SIGNAL`] for the
/// engine's Perception/Cognition modifiers.
///
/// [`CAMERA_MODE_SIGNAL`] is read by the render task only and decides
/// whether the LCD shows the camera preview vs. the avatar; it does
/// not gate capture or tracking.
///
/// Init failures (chip-id mismatch, peripheral construction error)
/// log at `error` and park the task — the avatar continues running
/// without the camera, matching the existing `audio` / `imu` failure
/// patterns. Runtime DMA errors log at `warn` and resync after a
/// brief backoff.
#[allow(
    clippy::too_many_lines,
    clippy::items_after_statements,
    reason = "single bring-up sequence — splitting into helpers fragments \
              the SCCB init → peripheral construction → capture loop ordering. \
              The CASCADE_ROI_DIM const sits next to the cascade scratch it \
              configures, after the tracker is constructed; lifting it to \
              module scope hides the wiring."
)]
pub async fn run_camera_task(p: CameraPeripherals) -> ! {
    use embassy_time::Delay;
    use gc0308::{Format, Gc0308};

    defmt::info!(
        "camera: GC0308 bring-up — QVGA {=u32}x{=u32} RGB565 @ ~30 FPS, PCLK {=u32} Hz",
        FRAME_WIDTH,
        FRAME_HEIGHT,
        PIXEL_CLOCK_HZ,
    );

    let mut sensor = Gc0308::new(p.i2c);
    if let Err(e) = sensor.init(&mut Delay).await {
        defmt::error!(
            "camera: GC0308 init failed ({:?}); camera disabled",
            defmt::Debug2Format(&e),
        );
        park_forever().await;
    }
    if let Err(e) = sensor.set_format(Format::Rgb565).await {
        defmt::error!(
            "camera: set_format(RGB565) failed ({:?}); camera disabled",
            defmt::Debug2Format(&e),
        );
        park_forever().await;
    }
    if let Err(e) = sensor.set_framesize_qvga().await {
        defmt::error!(
            "camera: set_framesize_qvga failed ({:?}); camera disabled",
            defmt::Debug2Format(&e),
        );
        park_forever().await;
    }
    // Streaming is always-on for tracking. CAMERA_MODE_SIGNAL no
    // longer gates capture (it now controls only whether the LCD
    // shows the camera preview vs the avatar — see render_task).
    if let Err(e) = sensor.set_streaming(true).await {
        defmt::error!(
            "camera: set_streaming(true) failed ({:?}); camera disabled",
            defmt::Debug2Format(&e),
        );
        park_forever().await;
    }
    defmt::info!(
        "camera: GC0308 SCCB init complete (chip ID 0x{=u8:02x}) — streaming ON for tracking",
        gc0308::CHIP_ID
    );

    // Build the LCD_CAM camera in slave mode. CoreS3 does not route
    // XCLK to a GPIO — the sensor has its own oscillator — so we omit
    // `with_master_clock(...)`. PCLK / HREF / VSYNC + 8 data lines are
    // configured exhaustively below.
    let cam_config = CamConfig::default()
        .with_frequency(Rate::from_hz(PIXEL_CLOCK_HZ))
        .with_byte_order(ByteOrder::default())
        .with_eof_mode(EofMode::VsyncSignal);

    let lcd_cam = LcdCam::new(p.lcd_cam);
    let camera = match Camera::new(lcd_cam.cam, p.dma, cam_config) {
        Ok(cam) => cam
            .with_pixel_clock(p.pclk)
            .with_h_enable(p.href)
            .with_vsync(p.vsync)
            .with_data0(p.d0)
            .with_data1(p.d1)
            .with_data2(p.d2)
            .with_data3(p.d3)
            .with_data4(p.d4)
            .with_data5(p.d5)
            .with_data6(p.d6)
            .with_data7(p.d7),
        Err(e) => {
            defmt::error!(
                "camera: LCD_CAM config rejected ({:?}); camera disabled",
                defmt::Debug2Format(&e),
            );
            park_forever().await;
        }
    };

    // Ping-pong DMA frame buffers: data lives in PSRAM via `Box::leak`,
    // descriptors live in internal SRAM via `StaticCell` so the GDMA
    // engine can chase them at full speed (PSRAM access is too slow
    // for the descriptor walk).
    let (buf_a, buf_b) = match alloc_ping_pong() {
        Ok(bufs) => bufs,
        Err(e) => {
            defmt::error!(
                "camera: PSRAM allocation for DMA ping-pong buffers failed ({:?}); camera disabled",
                defmt::Debug2Format(&e),
            );
            park_forever().await;
        }
    };
    // Two scratch slots for cross-task hand-off. The camera task copies
    // each just-filled DMA buffer here (alternating slot per ping-pong
    // index); the render task reads via the `&'static [u8]` slice
    // published on `CAMERA_FRAME_SIGNAL`.
    //
    // Held as raw `*mut u8` pointers because Rust's borrow checker
    // can't express the alternating-mut-access pattern across two
    // tasks without a runtime mutex. The underlying memory is leaked
    // PSRAM (always valid for `'static`) and the ping-pong invariant
    // (camera writes slot N while render reads slot N-1) is enforced
    // by `active_idx`, not the borrow checker.
    let (scratch_ptrs, scratch_len) = alloc_scratch_slots();
    defmt::info!(
        "camera: PSRAM buffers allocated — DMA: {} KiB × {}, scratch: {} KiB × {}",
        FRAME_BYTES / 1024,
        BUFFER_COUNT,
        FRAME_BYTES / 1024,
        BUFFER_COUNT,
    );

    let mut camera = camera;
    let mut buf_slot_a: Option<DmaRxBuf> = Some(buf_a);
    let mut buf_slot_b: Option<DmaRxBuf> = Some(buf_b);
    let mut active_idx: usize = 0;

    /// ROI side length in pixels for cascade scoring. Sized for a
    /// face occupying ~⅓ of the QVGA frame at the typical ~70 cm
    /// interaction distance — generous enough that the head doesn't
    /// drag the ROI off the actual face when the candidate centroid
    /// drifts a few cells.
    const CASCADE_ROI_DIM: u16 = 96;

    /// Run the cascade only every Nth frame (trigger cadence).
    ///
    /// One ROI sweep costs ~243-258 ms of core-1 time on device and
    /// is driven as a [`CentroidScan`] in bounded slices from the
    /// camera wait loop (see [`CASCADE_SLICE_WINDOWS`]) so it never
    /// monopolises the executor and starves `WakeNet` detection. With
    /// `N = 16` the duty cycle is ~14 % at the measured ~8.7 fps
    /// capture rate; the trade is engagement lock latency
    /// (3 hits × 16 frames).
    const CASCADE_PERIOD: u8 = 16;

    /// Candidate windows evaluated per cooperative slice while the
    /// camera waits for the next DMA frame. A full 96-px ROI sweep is
    /// ~3k windows; 32 windows ≈ 2–3 ms per slice, keeping `WakeNet`
    /// detect latency bounded while the sweep still completes inside
    /// a handful of camera frames.
    const CASCADE_SLICE_WINDOWS: u32 = 32;

    // Tracker: block-grid motion analysis on each captured frame.
    // Algorithm tuning (P-gain, block thresholds, dead zones, ...)
    // stays compile-time in `TrackerConfig::DEFAULT`. The
    // operator-tunable subset (lens FOV, EMA smoothing, orientation
    // flips) is overlaid from the persisted `STACKCHAN.RON` so a
    // calibration change doesn't need a re-flash. Falls back to the
    // tracker crate defaults when no SD config is loaded yet.
    let tracker_config = build_tracker_config().await;
    let mut tracker = Tracker::new(tracker_config);
    let mut last_step_at = Instant::now();
    // Cascade scratch lives in PSRAM (~120 KiB) and is reused for
    // every frame. `Box::leak` hands us a `&'static mut` view that
    // matches the camera task's lifetime — the rest of the firmware
    // never touches this buffer.
    // Scratch slot alternates between idle (`Some`) and owned by an
    // in-flight resumable scan (`pending_cascade`, slot `None`). The
    // scan hands the `'static mut` back through `into_parts` when it
    // finishes, so no allocation happens per sweep and no unsafe is
    // needed to keep the borrow across camera frames.
    let mut cascade_scratch: Option<&'static mut CascadeScratch> = Some(alloc::boxed::Box::leak(
        alloc::boxed::Box::new(CascadeScratch::new()),
    ));
    let mut pending_cascade: Option<CentroidScan<'static>> = None;
    // Frame counter mod `CASCADE_PERIOD` — the cascade runs only on
    // ticks where this == 0.
    let mut cascade_phase: u8 = 0;
    // Most recent face detection — replayed on intervening frames
    // so the engagement state machine sees a stable signal across
    // the full 30 FPS cadence (otherwise face_present would flicker
    // at the cascade period and never accumulate hits).
    let mut last_face: Option<FaceDetection> = None;
    // Last observed value of `LISTENING_HINT_SIGNAL`. Updated only
    // when `try_take` returns `Some` — the camera task and render
    // task tick independently, so a `try_take` between two render
    // publishes would otherwise read `None` and silently drop the
    // hint to `false` mid-listening-session.
    let mut is_listening: bool = false;
    let mut perf_tracker_us: u64 = 0;
    let mut perf_copy_us: u64 = 0;
    let mut perf_cascade_us: u64 = 0;
    let mut perf_cascade_n: u32 = 0;
    let mut perf_cascade_slices: u32 = 0;
    let mut perf_cascade_slice_max_us: u64 = 0;
    let mut perf_frames: u32 = 0;
    let mut perf_frame_t0 = Instant::now();

    loop {
        // Sleep mode parks the capture loop before the next DMA re-arm:
        // no capture, no tracker step, no cascade slices and no preview
        // snapshots while the device is asleep. An in-flight cascade is
        // cancelled so its scratch slot returns to `cascade_scratch`, and
        // `last_face` is cleared so no pre-sleep detection leaks into the
        // wake transition. Sleep is exited by touch / body-touch / button
        // / HTTP; the render task mirrors that into `STATE_CACHE` within
        // one 33 ms tick, and this loop polls it every 50 ms.
        if sleep::is_sleeping() {
            if let Some(scan) = pending_cascade.take() {
                let (scratch, _) = scan.into_parts();
                cascade_scratch = Some(scratch);
            }
            last_face = None;
            cascade_phase = 0;
            defmt::info!("camera: sleep — capture parked");
            while sleep::is_sleeping() {
                Timer::after(Duration::from_millis(50)).await;
            }
            // Fresh timing window: never charge the sleep gap to the
            // tracker's `dt_ms` or to the 32-frame `frame_ms` average.
            last_step_at = Instant::now();
            perf_frames = 0;
            perf_tracker_us = 0;
            perf_copy_us = 0;
            perf_cascade_us = 0;
            perf_cascade_n = 0;
            perf_cascade_slices = 0;
            perf_cascade_slice_max_us = 0;
            perf_frame_t0 = Instant::now();
            defmt::info!("camera: wake — resuming capture");
        }

        // Pick the buffer to fill on this iteration; the OTHER one
        // holds the most-recently-completed frame the render task is
        // (probably) reading. We use `Option::take()` so the slot
        // briefly holds `None` while the buffer lives inside the
        // `CameraTransfer` — the next iteration finds it `Some` again
        // either via `transfer.wait()` returning the buffer (success
        // path) or via the early-return error branch.
        let next_buf = if active_idx == 0 {
            buf_slot_a.take()
        } else {
            buf_slot_b.take()
        };
        let Some(next_buf) = next_buf else {
            defmt::error!("camera: ping-pong slot was unexpectedly empty; resyncing");
            Timer::after(Duration::from_millis(20)).await;
            continue;
        };

        let transfer = match camera.receive(next_buf) {
            Ok(t) => t,
            Err((e, cam, returned)) => {
                defmt::warn!(
                    "camera: DMA receive setup failed ({:?}); resyncing",
                    defmt::Debug2Format(&e),
                );
                camera = cam;
                if active_idx == 0 {
                    buf_slot_a = Some(returned);
                } else {
                    buf_slot_b = Some(returned);
                }
                Timer::after(Duration::from_millis(20)).await;
                continue;
            }
        };

        // Wait for the DMA to fill the buffer. CAM_STOP_EN + EofMode::
        // VsyncSignal makes the peripheral stop after one frame, so
        // is_done() flips true at the VSYNC edge that ends this frame.
        // The wait loop yields to embassy so other tasks (audio,
        // touch, sensors) keep running.
        loop {
            if transfer.is_done() {
                break;
            }
            // Drive one bounded slice of any in-flight face cascade
            // while the next frame's DMA fills, then sleep 1 ms so the
            // co-located WakeNet task gets a real scheduling quantum.
            // Before slicing, the synchronous 180–300 ms sweep starved
            // WakeNet for its whole duration and back-pressured the
            // audio task.
            if let Some(mut scan) = pending_cascade.take() {
                let ps0 = Instant::now();
                let step = scan.step(CASCADE_SLICE_WINDOWS);
                let slice_us = ps0.elapsed().as_micros();
                perf_cascade_us += slice_us;
                perf_cascade_slices += 1;
                if slice_us > perf_cascade_slice_max_us {
                    perf_cascade_slice_max_us = slice_us;
                }
                match step {
                    ScanStep::Pending { .. } => pending_cascade = Some(scan),
                    ScanStep::Done(_) => {
                        let (scratch, det) = scan.into_parts();
                        cascade_scratch = Some(scratch);
                        last_face = det;
                        perf_cascade_n += 1;
                    }
                }
            }
            // 1 ms granularity is well below the ~33 ms inter-frame
            // period and well above the embassy timer tick — accurate
            // enough to catch the EOF without burning CPU.
            Timer::after(Duration::from_millis(1)).await;
        }

        let (result, returned_camera, completed_buf) = transfer.wait();
        camera = returned_camera;
        if let Err(e) = result {
            defmt::warn!(
                "camera: DMA wait error ({:?}) — discarding frame",
                defmt::Debug2Format(&e),
            );
        } else {
            // Tracker / cascade / capture all read the completed DMA
            // buffer directly. It stays untouched until the next
            // iteration's `receive` targets the *other* ping-pong
            // slot, so the synchronous work below is race-free and
            // saves the previous 153 KiB PSRAM→PSRAM copy (~34 ms).
            let view: &[u8] = completed_buf.as_slice();

            // Only snapshot for the render preview when the LCD is
            // actually showing camera frames; the render task ignores
            // camera frames in avatar mode. The copied slice is
            // published as `&'static [u8]` from the leaked scratch
            // slot; the render task only reads the most recently
            // signalled slot and never the DMA buffer currently being
            // refilled.
            if PREVIEW_ACTIVE.load(Ordering::Relaxed) {
                let dst_ptr = scratch_ptrs[active_idx];
                let copy_len = view.len().min(scratch_len);
                let pcopy0 = Instant::now();
                // SAFETY: `dst_ptr` is a leaked-PSRAM scratch slot valid
                // for `scratch_len` bytes for the whole program. The
                // render task may still hold the previously-signalled
                // slice in the *other* slot; this slot is only
                // signalled after the copy completes.
                unsafe {
                    core::ptr::copy_nonoverlapping(view.as_ptr(), dst_ptr, copy_len);
                }
                perf_copy_us += pcopy0.elapsed().as_micros();
                // SAFETY: leaked PSRAM memory, valid for `'static`.
                let published: &'static [u8] =
                    unsafe { core::slice::from_raw_parts(dst_ptr, copy_len) };
                CAMERA_FRAME_SIGNAL.signal(published);
            }

            // Run the block-grid tracker on this frame and publish
            // the observation. `dt_ms` is the wall-clock interval
            // since the previous step — feeds the tracker's idle /
            // return-to-centre logic.
            let now = Instant::now();
            let dt_ms =
                u32::try_from(now.duration_since(last_step_at).as_millis()).unwrap_or(u32::MAX);
            last_step_at = now;
            let pt0 = Instant::now();
            let outcome = tracker.step(view, dt_ms);
            perf_tracker_us += pt0.elapsed().as_micros();

            // Face cascade gating. Three layers:
            //
            // 1. Pick a scan ROI centroid:
            //    - Motion candidate present → scan around the largest
            //      blob (the moving thing is the most likely face).
            //    - No motion but `listening` → scan the frame centre
            //      so a still speaker is detected during voice
            //      attention (otherwise engagement stays Idle and the
            //      head only does the cocked-up listening tilt).
            //    - Otherwise → skip; let `last_face` go stale via the
            //      cascade-period miss path.
            // 2. Run only every `CASCADE_PERIOD`-th camera frame
            //    (cooperative time-share so the cascade's ~80–120 ms
            //    cost amortises across multiple 33 ms frames).
            // 3. On intervening frames replay `last_face` so the
            //    engagement state machine sees a stable face signal
            //    across the full capture cadence.
            //
            // FRAME_WIDTH/HEIGHT are u32 const QVGA dims; they're
            // statically less than u16::MAX (320, 240), so the cast is
            // safe — `u16::try_from` would panic-or-error on values
            // that the binary's compile-time constants make impossible.
            if let Some(hint) = LISTENING_HINT_SIGNAL.try_take() {
                is_listening = hint;
            }
            let listening = is_listening;
            let scoring_frame = cascade_phase == 0;
            cascade_phase = (cascade_phase + 1) % CASCADE_PERIOD;
            let scan_centroid = outcome
                .candidates
                .first()
                .map(|c| c.centroid)
                .or_else(|| listening.then_some((0.0, 0.0)));
            match (scan_centroid, scoring_frame) {
                (Some(centroid), true) => {
                    // Start a resumable sweep; the wait-loop slices
                    // drive it to completion over the following camera
                    // frames and publish `last_face` once Done. Skip
                    // if an earlier sweep is somehow still outstanding.
                    if pending_cascade.is_none()
                        && let Some(scratch) = cascade_scratch.take()
                    {
                        #[allow(
                            clippy::cast_possible_truncation,
                            reason = "FRAME_WIDTH=320, FRAME_HEIGHT=240; both fit u16 trivially"
                        )]
                        let (fw, fh) = (FRAME_WIDTH as u16, FRAME_HEIGHT as u16);
                        match FRONTAL_FACE.scan_around_centroid_begin(
                            view,
                            fw,
                            fh,
                            centroid,
                            CASCADE_ROI_DIM,
                            scratch,
                        ) {
                            Ok(scan) => pending_cascade = Some(scan),
                            Err(scratch) => {
                                cascade_scratch = Some(scratch);
                                last_face = None;
                            }
                        }
                    }
                }
                (Some(_), false) => {
                    // Mid-cascade-period: keep `last_face` from the
                    // previous scoring frame so engagement hysteresis
                    // sees a stable signal.
                }
                (None, _) => {
                    // No motion and not listening → cancel any
                    // in-flight sweep (recovering the scratch) and
                    // forget the last face; engagement releases
                    // through the natural miss path.
                    if let Some(scan) = pending_cascade.take() {
                        let (scratch, _) = scan.into_parts();
                        cascade_scratch = Some(scratch);
                    }
                    last_face = None;
                }
            }

            // Translate the firmware-side per-blob list into the
            // engine-side mirror type. Both are heapless::Vec with
            // the same cap so this can never overflow.
            let mut candidates = heapless::Vec::new();
            for c in &outcome.candidates {
                let _ = candidates.push(TargetCandidate {
                    centroid: c.centroid,
                    cell_count: c.cell_count,
                });
            }
            let (face_present, face_centroid) = match last_face {
                Some(FaceDetection { centroid, .. }) => (true, Some(centroid)),
                None => (false, None),
            };
            CAMERA_TRACKING_SIGNAL.signal(TrackingObservation {
                target_pose: outcome.target,
                fired_cells: outcome.fired_cells,
                motion: motion_to_engine(outcome.motion),
                candidates,
                face_present,
                face_centroid,
            });

            perf_frames += 1;
            if perf_frames >= 32 {
                defmt::info!(
                    "camera: perf frames={=u32} frame_ms={=u64} copy_us_avg={=u64} tracker_us_avg={=u64} cascade_n={=u32} cascade_us_avg={=u64} cascade_slices={=u32} cascade_slice_max_us={=u64}",
                    perf_frames,
                    perf_frame_t0.elapsed().as_millis() / u64::from(perf_frames),
                    perf_copy_us / u64::from(perf_frames),
                    perf_tracker_us / u64::from(perf_frames),
                    perf_cascade_n,
                    if perf_cascade_n == 0 {
                        0
                    } else {
                        perf_cascade_us / u64::from(perf_cascade_n)
                    },
                    perf_cascade_slices,
                    perf_cascade_slice_max_us,
                );
                perf_frames = 0;
                perf_tracker_us = 0;
                perf_copy_us = 0;
                perf_cascade_us = 0;
                perf_cascade_n = 0;
                perf_cascade_slices = 0;
                perf_cascade_slice_max_us = 0;
                perf_frame_t0 = Instant::now();
            }

            // Honour any pending capture request — log frame stats +
            // a 32×24 RGB565 thumbnail strip over RTT, then persist
            // the raw frame to `/sd/CAPTURE.565`. The SD write blocks
            // the executor for ~200 ms; render will skip a few frames
            // during the write, which is acceptable for an
            // operator-triggered debug action.
            if CAMERA_CAPTURE_REQUEST.try_take().is_some() {
                log_capture_stats(active_idx, view);
                save_capture_to_sd(view).await;
            }
        }

        // Park the just-filled buffer back in the slot we took it from
        // and flip to the other slot for the next iteration.
        if active_idx == 0 {
            buf_slot_a = Some(completed_buf);
        } else {
            buf_slot_b = Some(completed_buf);
        }
        active_idx = (active_idx + 1) % BUFFER_COUNT;
    }
}

/// Alignment required for the PSRAM-backed DMA receive buffers.
///
/// esp-hal requires PSRAM IN-transfer buffers to be aligned to the
/// external burst size (16 bytes with `ExternalBurstConfig::Size16`,
/// the default) and the length to be a multiple of it. We over-align
/// to 64 bytes so any future burst-size bump stays valid; `FRAME_BYTES`
/// (153 600 = 2400 × 64) satisfies the size requirement.
///
/// This must be requested explicitly: `Vec<u8>` has alignment 1, and
/// once ESP-SR has carved its `WakeNet` allocations out of the PSRAM
/// heap the next `Vec` lands on a non-16-byte boundary, making
/// `DmaRxBuf::new` fail with `InvalidAlignment(Address)`.
const DMA_BUF_ALIGN: usize = 64;

/// Compile-time proof that one frame buffer satisfies the PSRAM DMA
/// size-alignment requirement (`FRAME_BYTES % DMA_BUF_ALIGN == 0`).
const _: () = assert!(FRAME_BYTES.is_multiple_of(DMA_BUF_ALIGN));

/// Allocation layout for one DMA frame buffer: [`FRAME_BYTES`] bytes at
/// [`DMA_BUF_ALIGN`] alignment. Infallible — the const assert above
/// validates the size/alignment pair at compile time.
#[allow(
    clippy::panic,
    reason = "const-evaluated layout of compile-time constants; \
              the const assert above proves it cannot panic"
)]
const DMA_BUF_LAYOUT: core::alloc::Layout =
    match core::alloc::Layout::from_size_align(FRAME_BYTES, DMA_BUF_ALIGN) {
        Ok(layout) => layout,
        Err(_) => panic!("FRAME_BYTES / DMA_BUF_ALIGN must form a valid layout"),
    };

/// Allocate one zeroed, [`DMA_BUF_ALIGN`]-aligned PSRAM frame buffer.
///
/// Leaks the allocation (`'static`) so it can be handed to `DmaRxBuf`.
/// Panics via the global alloc error hook if PSRAM is genuinely exhausted.
fn alloc_dma_frame_buf() -> &'static mut [u8] {
    let layout = DMA_BUF_LAYOUT;
    // SAFETY: layout has non-zero size; alloc_zeroed returns null on OOM,
    // which handle_alloc_error turns into the standard allocation panic.
    let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        alloc::alloc::handle_alloc_error(layout);
    }
    // SAFETY: ptr points at FRAME_BYTES valid, zeroed bytes with
    // 'static lifetime (never deallocated), and is uniquely owned.
    unsafe { core::slice::from_raw_parts_mut(ptr, FRAME_BYTES) }
}

/// Allocate the two ping-pong DMA buffers + their descriptor tables.
///
/// Buffers go in PSRAM via the global allocator (300 KiB total — fits
/// comfortably alongside the 150 KiB avatar framebuffer in 8 MiB
/// PSRAM), with explicit [`DMA_BUF_ALIGN`] alignment so the GDMA
/// engine accepts them regardless of what else has already allocated
/// from the PSRAM heap. Descriptors live in `StaticCell`-backed arrays
/// in internal SRAM so the GDMA engine can walk them without paying
/// PSRAM read latency on every chunk.
fn alloc_ping_pong() -> Result<(DmaRxBuf, DmaRxBuf), esp_hal::dma::DmaBufError> {
    use esp_hal::dma::DmaDescriptor;
    use static_cell::StaticCell;

    static DESCS_A: StaticCell<[DmaDescriptor; DESCRIPTORS_PER_BUFFER]> = StaticCell::new();
    static DESCS_B: StaticCell<[DmaDescriptor; DESCRIPTORS_PER_BUFFER]> = StaticCell::new();

    let descs_a = DESCS_A.init([DmaDescriptor::EMPTY; DESCRIPTORS_PER_BUFFER]);
    let descs_b = DESCS_B.init([DmaDescriptor::EMPTY; DESCRIPTORS_PER_BUFFER]);

    let pingpong_a = alloc_dma_frame_buf();
    let pingpong_b = alloc_dma_frame_buf();

    let buf_a = DmaRxBuf::new(descs_a, pingpong_a)?;
    let buf_b = DmaRxBuf::new(descs_b, pingpong_b)?;
    Ok((buf_a, buf_b))
}

/// Allocate the two cross-task scratch slots and return raw pointers
/// + length.
///
/// Each slot is a leaked PSRAM-backed `Box<[u8]>` of [`FRAME_BYTES`].
/// We return `*mut u8` pointers so the camera task can hand-off
/// immutable views (`&'static [u8]`) to the render task without
/// running into the borrow checker's "can't have `&mut` and `&` at
/// the same time" rule. The hand-off is sound because of the
/// ping-pong alternation invariant — see the camera-task SAFETY
/// comment at the publish site.
///
/// Infallible — `alloc::vec!` panics on OOM, so by reaching the
/// return statement we know the allocation succeeded.
fn alloc_scratch_slots() -> ([*mut u8; BUFFER_COUNT], usize) {
    use alloc::vec;

    let v0: alloc::vec::Vec<u8> = vec![0u8; FRAME_BYTES];
    let v1: alloc::vec::Vec<u8> = vec![0u8; FRAME_BYTES];
    let s0: &'static mut [u8] = alloc::boxed::Box::leak(v0.into_boxed_slice());
    let s1: &'static mut [u8] = alloc::boxed::Box::leak(v1.into_boxed_slice());
    let len = s0.len();
    debug_assert_eq!(len, s1.len());
    ([s0.as_mut_ptr(), s1.as_mut_ptr()], len)
}

/// Log capture-frame stats + a 32×24 RGB565 thumbnail over RTT.
///
/// Stats: mean luminance (rough proxy from RGB565 channels), min/max
/// pixel values, frame index. Thumbnail: nearest-neighbour decimation
/// of 320×240 → 32×24. Total RTT cost ~1.5 KiB hex-dumped — fits
/// comfortably in a defmt frame.
#[allow(
    clippy::cast_possible_truncation,
    reason = "luminance bytes are bounded to 0..=255 by construction (Rec. 601 \
              weights sum to 100 and per-channel maxima are 255), so the u32→u8 \
              casts cannot truncate"
)]
fn log_capture_stats(buffer_idx: usize, frame: &[u8]) {
    /// Thumbnail width — 32 columns × 24 rows = 768 pixels = 1.5 KiB.
    const THUMB_W: usize = 32;
    /// Thumbnail height — paired with [`THUMB_W`].
    const THUMB_H: usize = 24;

    if frame.len() < FRAME_BYTES {
        defmt::warn!(
            "camera: capture frame undersized ({} < {})",
            frame.len(),
            FRAME_BYTES,
        );
        return;
    }

    // Stats: parse RGB565 (big-endian on this peripheral) and compute
    // a coarse luminance estimate. We sample every 4th pixel to keep
    // the math cheap while still reflecting real frame content.
    let mut sum_lum: u32 = 0;
    let mut min_lum: u8 = u8::MAX;
    let mut max_lum: u8 = 0;
    let mut samples: u32 = 0;
    for chunk in frame.chunks_exact(8) {
        // Parse one RGB565 pixel (big-endian). The peripheral's
        // ByteOrder default emits high byte first.
        let pixel = (u16::from(chunk[0]) << 8) | u16::from(chunk[1]);
        let r = u32::from((pixel >> 11) & 0x1F) * 255 / 31;
        let g = u32::from((pixel >> 5) & 0x3F) * 255 / 63;
        let b = u32::from(pixel & 0x1F) * 255 / 31;
        // Rec. 601 luma approx: 0.30 R + 0.59 G + 0.11 B
        let lum = ((30 * r + 59 * g + 11 * b) / 100) as u8;
        sum_lum += u32::from(lum);
        if lum < min_lum {
            min_lum = lum;
        }
        if lum > max_lum {
            max_lum = lum;
        }
        samples += 1;
    }
    let mean_lum = sum_lum.checked_div(samples).unwrap_or(0) as u8;

    defmt::info!(
        "camera: capture[{}] mean_lum={=u8} min={=u8} max={=u8} samples={=u32}",
        buffer_idx,
        mean_lum,
        min_lum,
        max_lum,
        samples,
    );

    // Step: width / 32 = 10 pixels horizontally; height / 24 = 10 rows.
    let stride_x = (FRAME_WIDTH as usize) / THUMB_W;
    let stride_y = (FRAME_HEIGHT as usize) / THUMB_H;
    let mut thumb = [0u16; THUMB_W * THUMB_H];
    for ty in 0..THUMB_H {
        for tx in 0..THUMB_W {
            let src_x = tx * stride_x;
            let src_y = ty * stride_y;
            let byte_idx = (src_y * (FRAME_WIDTH as usize) + src_x) * BYTES_PER_PIXEL;
            let pixel = (u16::from(frame[byte_idx]) << 8) | u16::from(frame[byte_idx + 1]);
            thumb[ty * THUMB_W + tx] = pixel;
        }
    }
    defmt::info!("camera: thumbnail (RGB565, 32x24): {=[?]}", thumb);
}

/// Compose a runtime [`TrackerConfig`] from
/// [`TrackerConfig::DEFAULT`] plus the operator-tunable overlay
/// from `STACKCHAN.RON` (lens FOV, EMA smoothing, orientation
/// flips). Returns the bare default if no config snapshot is
/// available yet (e.g. no SD card mounted).
async fn build_tracker_config() -> TrackerConfig {
    let mut cfg = TrackerConfig::DEFAULT;
    if let Some(snap) = crate::storage::CONFIG_SNAPSHOT.lock().await.as_ref() {
        cfg.fov_h_deg = snap.tracker.fov_h_deg;
        cfg.fov_v_deg = snap.tracker.fov_v_deg;
        cfg.target_smoothing_alpha = snap.tracker.target_smoothing_alpha;
        cfg.flip_x = snap.tracker.flip_x;
        cfg.flip_y = snap.tracker.flip_y;
        defmt::info!(
            "camera: tracker overlay applied (fov_h={=f32} fov_v={=f32} alpha={=f32} flip_x={=bool} flip_y={=bool})",
            cfg.fov_h_deg,
            cfg.fov_v_deg,
            cfg.target_smoothing_alpha,
            cfg.flip_x,
            cfg.flip_y,
        );
    } else {
        defmt::info!("camera: tracker overlay skipped — no SD config snapshot");
    }
    cfg
}

/// Persist a captured frame to `/sd/CAPTURE.565`. Logs success
/// (with byte count + filename) or the failure mode the operator
/// needs to act on (no SD mounted, SPI/FAT error). Never panics.
async fn save_capture_to_sd(frame: &[u8]) {
    let result = crate::storage::with_storage(|s| s.write_capture(frame)).await;
    match result {
        Some(Ok(())) => defmt::info!(
            "camera: capture saved to /sd/CAPTURE.565 ({=usize} bytes raw RGB565 BE)",
            frame.len()
        ),
        Some(Err(e)) => defmt::warn!("camera: capture write failed ({})", e),
        None => defmt::warn!("camera: capture skipped — no SD mounted"),
    }
}

/// Park the task forever. Used when init fails irrecoverably so the
/// rest of the firmware (avatar, audio, etc.) keeps running without
/// the camera. The `60 s` interval is arbitrary — the task is parked,
/// not polling.
async fn park_forever() -> ! {
    loop {
        Timer::after(Duration::from_secs(60)).await;
    }
}
