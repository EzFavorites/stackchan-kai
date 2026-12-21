//! On-device wake-word detector — Espressif ESP-SR `WakeNet`.
//!
//! Opt-in via `behavior.wake_word_enabled`. When `false`, the task
//! parks immediately — no audio subscriber slot, no model registry
//! allocated, no `WakeNet` instance constructed.
//!
//! ## Pipeline
//!
//! ```text
//! AUDIO_FRAME_PUBSUB  ─►  AlignedFramer   ─►  WakeNet  ─►  REMOTE_COMMAND_QUEUE
//!   (320 i16 samples        (512-sample        (esp_wn_     (StartListen, drained
//!    every 20 ms)            32 ms chunks)      detect)      by the render loop)
//! ```
//!
//! Each 20 ms `AudioFrame` (320 samples @ 16 kHz) is accumulated by
//! [`AlignedFramer`] until a full WakeNet chunk (512 samples = 32 ms for
//! the wn9 family) is ready, then handed to `esp_wn_iface::detect`.
//! The framer's output buffer is 16-byte aligned ([`AlignedChunk`]) because
//! the vendored ESP-SR FFT library (`dl_fft`) reads it with SIMD assembly
//! that requires 16-byte alignment; a plain `[i16; N]` only guarantees 2.
//! ESP-SR owns its own feature extraction and recurrent state, so
//! there is no host-side mel frontend and no tensor arena to size.
//!
//! On [`WakeNetState::Detected`] the task signals
//! [`crate::net::http::REMOTE_COMMAND_QUEUE`] with
//! [`RemoteCommand::StartListen`] for `POST_WAKE_CAPTURE_MS`. The
//! render loop drains the signal and applies the same effects as an
//! operator-initiated `POST /listen`: trigger the sidecar PCM capture
//! *and* hand the variant to the modifier graph so the avatar visibly
//! reacts — [`stackchan_core::Attention::Listening`] hold, ear
//! decorator overlay, acknowledgement chirp. Both the local and
//! operator paths converge on this one signal.
//!
//! Detection is gated ("listen only while silent") while
//! [`crate::sleep::is_sleeping`] holds or while
//! [`crate::audio::AUDIO_TX_PLAYING`] is set plus
//! [`crate::audio::TX_GATE_TAIL_MS`] (our own speech must not be
//! recognised as a wake word; barge-in is not supported). Gated
//! frames are still drained from the pubsub so the backpressured
//! publisher never stalls, and the framer is reset so audio from
//! opposite sides of a gate is never combined into one chunk.
//!
//! The models ship inside the firmware: `esp_sr_sys` links the
//! official packed `srmodels.bin` registry (`wn9_hiesp` and
//! `wn9_xiaotexiaote_tts2` — the two wake-word models), and
//! `behavior.wake_word_model` picks which packed directory name
//! the registry filter resolves.

// WakeNet, ESP-SR, esp_wn_iface, srmodels appear throughout the
// prose; per-occurrence backticking buries the explanation. Same
// pattern as `crate::ble`.

#![allow(clippy::doc_markdown)]
// The single `unsafe impl Send` below is this module's only escape
// hatch from the crate-root `#![deny(unsafe_code)]`.
#![allow(unsafe_code)]

use alloc::ffi::CString;

use embassy_sync::pubsub::WaitResult;
use embassy_time::{Duration, Instant};
use ember_esp_sr::{ModelList, WakeNet, WakeNetMode, WakeNetState};
use stackchan_core::RemoteCommand;
use static_cell::StaticCell;

use crate::audio::{AUDIO_FRAME_PUBSUB, AUDIO_TX_PLAYING, TX_GATE_TAIL_MS};
use crate::net::http::enqueue_remote_command;
use crate::sleep;

/// Listen-window duration emitted on each wake fire. Matches the
/// operator-initiated `POST /listen` default so the two paths
/// converge on the same sidecar request shape and the same
/// `Attention::Listening` hold.
const POST_WAKE_CAPTURE_MS: u32 = 4_000;

/// Minimum gap between consecutive `enqueue_remote_command()` calls.
/// Without this, a real wake utterance — which spans several 30 ms
/// chunks above the detector's internal threshold — would call
/// `enqueue_remote_command()` repeatedly, and the downstream
/// consumers (sidecar capture, `Attention::Listening` modifier)
/// would re-fire as soon as the first listen window finished,
/// cascading into a second / third capture. The cooldown is set to
/// `POST_WAKE_CAPTURE_MS + 1 000 ms` so a new fire is only possible
/// after the previous window has fully elapsed.
const POST_WAKE_COOLDOWN_MS: u64 = POST_WAKE_CAPTURE_MS as u64 + 1_000;

/// Samples per `WakeNet` chunk: 512 samples = 32 ms at 16 kHz, the
/// wn9 family's contract (confirmed by Espressif's WakeNet benchmark).
/// `WakeNet::new` reports the model's actual chunk size at runtime; the
/// task compares against this constant and parks on mismatch rather than
/// silently mis-framing.
const WAKE_CHUNK_SAMPLES: usize = 512;

/// A full WakeNet chunk with 16-byte alignment.
///
/// The vendored ESP-SR `dl_fft` FFT tables and AES3 SIMD paths require the
/// sample buffer to be 16-byte aligned (`dl_fft/README.md`, `esp_aec.h`).
/// `ember_esp_sr::PcmFramer` hands out a plain `[i16; N]` — only 2-byte
/// aligned — so on the wake-word path we frame into this type instead and
/// pass the aligned slice straight to `WakeNet::detect`.
#[repr(C, align(16))]
struct AlignedChunk([i16; WAKE_CHUNK_SAMPLES]);

// Compile-time proof that the buffer handed to `WakeNet::detect` meets the
// vendor FFT alignment contract. If `repr(align(16))` is ever dropped, this
// fails the build instead of silently reintroducing a misaligned SIMD read.
const _: () = assert!(core::mem::align_of::<AlignedChunk>() >= 16);

/// Fixed-memory framing adapter producing [`AlignedChunk`] buffers.
///
/// Semantically identical to `ember_esp_sr::PcmFramer` (accumulate 320-sample
/// audio frames into 512-sample chunks) but stores the samples in an aligned
/// backing array so the buffer handed to native code meets the FFT contract.
struct AlignedFramer {
    /// The aligned chunk currently being filled.
    chunk: AlignedChunk,
    /// Number of samples already written into `chunk`.
    filled: usize,
}

impl AlignedFramer {
    /// Creates an empty framer with a zeroed aligned chunk.
    const fn new() -> Self {
        Self {
            chunk: AlignedChunk([0; WAKE_CHUNK_SAMPLES]),
            filled: 0,
        }
    }

    /// Discards any partially accumulated chunk so the next detection
    /// starts on a fresh chunk boundary (audio before/after a gate must
    /// never be stitched into one 32 ms chunk).
    const fn reset(&mut self) {
        self.filled = 0;
    }

    /// Feeds samples, invoking `on_chunk` once per completed aligned chunk.
    fn push(
        &mut self,
        mut input: &[i16],
        mut on_chunk: impl FnMut(&mut [i16; WAKE_CHUNK_SAMPLES]),
    ) {
        while !input.is_empty() {
            let count = (WAKE_CHUNK_SAMPLES - self.filled).min(input.len());
            self.chunk.0[self.filled..self.filled + count].copy_from_slice(&input[..count]);
            self.filled += count;
            input = &input[count..];
            if self.filled == WAKE_CHUNK_SAMPLES {
                on_chunk(&mut self.chunk.0);
                self.filled = 0;
            }
        }
    }
}

/// Packed model directory used when `behavior.wake_word_model` is
/// empty: the wn9 English "Hi, ESP" detector vendored by `esp_sr_sys`.
const DEFAULT_WAKE_MODEL: &str = "wn9_hiesp";

/// Program-lifetime home for the packed model registry. `WakeNet`
/// borrows it and ESP-SR keeps pointers into it for the handle's
/// whole life, so it lives in a `StaticCell` rather than on the
/// task stack.
static MODEL_LIST: StaticCell<ModelList> = StaticCell::new();

/// `WakeNet` wrapper that satisfies `embassy_executor::Spawner::spawn`'s
/// `Send` bound.
struct SendWakeNet(WakeNet<'static>);

// SAFETY: `WakeNet` is `!Send` because its ESP-SR handle owns C-side
// state that is not thread-safe. This firmware spawns `wake_word_task`
// exactly once on the single-threaded thread-mode executor (esp-rtos
// runs embassy on core 0, one task at a time), so the handle never
// crosses a thread or an interrupt boundary — it is created and
// dropped inside one task body. `Send` is required only by the
// spawner's signature; nothing else observes this type.
// Clippy can't see through the raw-pointer `!Send` in `WakeNet`; the
// safety argument is in the comment above.
#[allow(clippy::non_send_fields_in_send_ty)]
unsafe impl Send for SendWakeNet {}

/// Wake-word task entry point.
///
/// `enabled` mirrors `behavior.wake_word_enabled`.
/// `model` mirrors `behavior.wake_word_model` — the packed model
/// directory name inside `srmodels.bin` (e.g. `"wn9_hiesp"`); empty
/// selects [`DEFAULT_WAKE_MODEL`]. The registry lookup is a substring
/// match, so `"wn9"` also resolves.
#[embassy_executor::task]
#[allow(
    clippy::too_many_lines,
    reason = "temporary perf/heap probes added for the core-1 scheduling investigation"
)]
pub async fn wake_word_task(enabled: bool, model: heapless::String<32>) -> ! {
    if !enabled {
        defmt::info!("wake-word: disabled (enabled=false); idle");
        park_forever().await;
    }

    let heap_free_before = esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into());
    let mut wakenet = setup_wakenet(&model).await;
    let heap_free_after = esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into());
    defmt::info!(
        "wake-word: heap internal free before/after setup={=usize}/{=usize}",
        heap_free_before,
        heap_free_after,
    );
    // Subscribe only after setup succeeds: the producer now uses
    // backpressured `publish().await`, so a registered subscriber
    // that never drains (e.g. if `setup_wakenet` had parked us)
    // would stall the entire audio task once the queue filled.
    let Ok(mut subscriber) = AUDIO_FRAME_PUBSUB.subscriber() else {
        defmt::error!("wake-word: subscriber slot exhausted; idle");
        park_forever().await;
    };
    let mut framer = AlignedFramer::new();
    // Earliest wall-clock instant at which the next wake fire is
    // allowed. `None` (the initial state) means "any detection is
    // eligible to fire"; updated to `now + cooldown` on each fire.
    let mut next_fire_after: Option<Instant> = None;
    // ESP-SR reports `-1` (ChannelVerified) once the detector has entered
    // the recognition state. Counted across frames (not reset per frame)
    // so the throttled probe proves the detector is actually consuming mic
    // data rather than silently idling.
    let mut channel_verified: u32 = 0;
    let mut perf_detect_us: u64 = 0;
    let mut perf_detect_max_us: u64 = 0;
    let mut perf_chunks: u32 = 0;
    let mut perf_msgs: u32 = 0;
    let mut perf_wait_us: u64 = 0;
    let mut perf_wait_max_us: u64 = 0;
    let mut perf_gated_frames: u32 = 0;
    // Speaker tail deadline: set while `AUDIO_TX_PLAYING` is observed and
    // kept for `TX_GATE_TAIL_MS` after the last playing frame.
    let mut tx_gate_until: Option<Instant> = None;

    defmt::info!("wake-word: loop start");
    loop {
        let mut detected = false;
        let wait_t0 = Instant::now();
        let wait_res = subscriber.next_message().await;
        let wait_us = wait_t0.elapsed().as_micros();
        perf_wait_us += wait_us;
        if wait_us > perf_wait_max_us {
            perf_wait_max_us = wait_us;
        }
        match wait_res {
            WaitResult::Message(frame) => {
                perf_msgs += 1;
                let now = Instant::now();
                if AUDIO_TX_PLAYING.load(core::sync::atomic::Ordering::Relaxed) {
                    tx_gate_until = Some(now + Duration::from_millis(TX_GATE_TAIL_MS));
                }
                let tx_tail = tx_gate_until.is_some_and(|t| now < t);
                // Listen-only-while-silent policy: skip detection while our
                // own clip plays through the speaker (plus the tail window
                // the mic picks up) and while sleep mode is active (sleep is
                // exited by touch / button / HTTP, never by the wake word).
                // Every frame is still drained from the pubsub so the
                // backpressured publisher never stalls; `framer.reset()`
                // drops any partial chunk so pre/post-gate audio is never
                // stitched together.
                if tx_tail || sleep::is_sleeping() {
                    perf_gated_frames += 1;
                    framer.reset();
                } else {
                    framer.push(&frame.samples, |chunk| {
                        let t0 = Instant::now();
                        let r = wakenet.0.detect(chunk);
                        let dt = t0.elapsed().as_micros();
                        perf_detect_us += dt;
                        if dt > perf_detect_max_us {
                            perf_detect_max_us = dt;
                        }
                        perf_chunks += 1;
                        match r {
                            Ok(WakeNetState::Detected) => {
                                detected = true;
                                defmt::info!(
                                    "wake-word: DETECTED (frame sequence={=u32})",
                                    frame.sequence
                                );
                            }
                            Ok(WakeNetState::ChannelVerified) => {
                                channel_verified += 1;
                            }
                            Ok(WakeNetState::NotDetected) => {}
                            Err(e) => {
                                defmt::warn!(
                                    "wake-word: detect failed ({:?})",
                                    defmt::Debug2Format(&e)
                                );
                            }
                        }
                    });
                }
                // Throttled progress probe: one line per 100 frames (~2 s @
                // 50 frames/s). Reports the cumulative ChannelVerified count
                // so a stalled detector is distinguishable from a live one.
                if frame.sequence % 100 == 0 {
                    let avg_us = if perf_chunks == 0 {
                        0
                    } else {
                        perf_detect_us / u64::from(perf_chunks)
                    };
                    let msg_n = perf_msgs.max(1);
                    defmt::info!(
                        "wake-word: consuming audio seq={=u32} channel_verified={=u32} detect_us_avg={=u64} detect_max_us={=u64} chunks={=u32} detect_total_us={=u64} msgs={=u32} wait_us_avg={=u64} wait_max_us={=u64} gated={=u32}",
                        frame.sequence,
                        channel_verified,
                        avg_us,
                        perf_detect_max_us,
                        perf_chunks,
                        perf_detect_us,
                        perf_msgs,
                        perf_wait_us / u64::from(msg_n),
                        perf_wait_max_us,
                        perf_gated_frames,
                    );
                    perf_detect_us = 0;
                    perf_detect_max_us = 0;
                    perf_chunks = 0;
                    perf_msgs = 0;
                    perf_wait_us = 0;
                    perf_wait_max_us = 0;
                    perf_gated_frames = 0;
                }
                if !detected || next_fire_after.is_some_and(|t| Instant::now() < t) {
                    continue;
                }
                next_fire_after =
                    Some(Instant::now() + Duration::from_millis(POST_WAKE_COOLDOWN_MS));
                defmt::info!(
                    "wake-word: fired; requesting {=u32} ms listen window",
                    POST_WAKE_CAPTURE_MS,
                );
                enqueue_remote_command(RemoteCommand::StartListen {
                    duration_ms: POST_WAKE_CAPTURE_MS,
                });
            }
            WaitResult::Lagged(n) => {
                defmt::warn!("wake-word: lagged {=u64} frames", n);
            }
        }
    }
}

/// Loads the packed model registry, resolves `model`, and constructs a
/// chunk-size-verified `WakeNet`. On any failure it logs and parks forever —
/// the caller never receives a handle it could mis-frame.
///
/// Kept separate from the steady-state loop so initialization (which owns
/// C-side state and may fail at several distinct steps) has one readable
/// home, and the hot loop only ever deals with audio frames.
async fn setup_wakenet(model: &heapless::String<32>) -> SendWakeNet {
    // The registry owns C-side state and is loaded exactly once per
    // boot (`MODEL_LIST_LOADED` rejects a second load).
    let model_list: &'static ModelList = match ModelList::load_default() {
        Ok(list) => MODEL_LIST.init(list),
        Err(e) => {
            defmt::error!(
                "wake-word: srmodels registry load failed ({:?}); idle",
                defmt::Debug2Format(&e),
            );
            park_forever().await;
        }
    };

    let requested = if model.is_empty() {
        DEFAULT_WAKE_MODEL
    } else {
        model.as_str()
    };
    let Ok(filter) = CString::new(requested) else {
        defmt::error!(
            "wake-word: model name {=str} contains a NUL byte; idle",
            requested,
        );
        park_forever().await;
    };
    let Some(resolved) = model_list.find(&filter, None) else {
        defmt::error!(
            "wake-word: no packed model matching {=str} in srmodels.bin; idle",
            requested,
        );
        park_forever().await;
    };

    let wakenet = match WakeNet::new(model_list, resolved, WakeNetMode::Normal) {
        Ok(w) => w,
        Err(e) => {
            defmt::error!(
                "wake-word: WakeNet::new failed for {:?} ({:?}); idle",
                defmt::Debug2Format(resolved),
                defmt::Debug2Format(&e),
            );
            park_forever().await;
        }
    };

    if wakenet.chunk_size() != WAKE_CHUNK_SAMPLES {
        defmt::error!(
            "wake-word: model chunk size {=usize} != framer {=usize}; idle",
            wakenet.chunk_size(),
            WAKE_CHUNK_SAMPLES,
        );
        park_forever().await;
    }

    defmt::info!(
        "wake-word: wakenet ready (model={:?}, words={=usize}, chunk={=usize} samples)",
        defmt::Debug2Format(resolved),
        wakenet.word_count(),
        WAKE_CHUNK_SAMPLES,
    );
    if let Some(word) = wakenet.word_name(1) {
        defmt::info!("wake-word: phrase={:?}", defmt::Debug2Format(word));
    }

    SendWakeNet(wakenet)
}

/// Spin forever, parking the task when it can't proceed (disabled,
/// no subscriber slot, registry failure, model not found, chunk-size
/// mismatch, …).
async fn park_forever() -> ! {
    loop {
        embassy_time::Timer::after(embassy_time::Duration::from_secs(3600)).await;
    }
}
