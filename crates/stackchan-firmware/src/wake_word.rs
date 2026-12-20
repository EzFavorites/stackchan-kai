//! On-device wake-word detector — Espressif ESP-SR `WakeNet`.
//!
//! Opt-in via `behavior.wake_word_enabled`. When `false`, the task
//! parks immediately — no audio subscriber slot, no model registry
//! allocated, no `WakeNet` instance constructed.
//!
//! ## Pipeline
//!
//! ```text
//! AUDIO_FRAME_PUBSUB  ─►  PcmFramer<480>  ─►  WakeNet  ─►  REMOTE_COMMAND_QUEUE
//!   (320 i16 samples        (30 ms chunks      (esp_wn_          (StartListen, drained
//!    every 20 ms)            @ 16 kHz)          detect)          by the render loop)
//! ```
//!
//! Each 20 ms `AudioFrame` (320 samples @ 16 kHz) is accumulated by
//! [`PcmFramer`] until a full WakeNet chunk (480 samples = 30 ms for
//! the wn9 family) is ready, then handed to `esp_wn_iface::detect`.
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
use ember_esp_sr::{ModelList, PcmFramer, WakeNet, WakeNetMode, WakeNetState};
use stackchan_core::RemoteCommand;
use static_cell::StaticCell;

use crate::audio::AUDIO_FRAME_PUBSUB;
use crate::net::http::enqueue_remote_command;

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

/// Samples per `WakeNet` chunk: 480 samples = 30 ms at 16 kHz, the
/// wn9 family's contract. `WakeNet::new` reports the model's actual
/// chunk size at runtime; the task compares against this constant
/// and parks on mismatch rather than silently mis-framing.
const WAKE_CHUNK_SAMPLES: usize = 480;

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
pub async fn wake_word_task(enabled: bool, model: heapless::String<32>) -> ! {
    if !enabled {
        defmt::info!("wake-word: disabled (enabled=false); idle");
        park_forever().await;
    }

    let Ok(mut subscriber) = AUDIO_FRAME_PUBSUB.subscriber() else {
        defmt::error!("wake-word: subscriber slot exhausted; idle");
        park_forever().await;
    };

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

    let mut wakenet = SendWakeNet(wakenet);
    let mut framer: PcmFramer<WAKE_CHUNK_SAMPLES> = PcmFramer::new();
    // Earliest wall-clock instant at which the next wake fire is
    // allowed. `None` (the initial state) means "any detection is
    // eligible to fire"; updated to `now + cooldown` on each fire.
    let mut next_fire_after: Option<Instant> = None;

    loop {
        match subscriber.next_message().await {
            WaitResult::Message(frame) => {
                // Detections are collected inside the framing closure
                // (it owns the `&mut` on the detector) and acted on
                // after it returns.
                let mut detected = false;
                framer.push(&frame.samples, |chunk| match wakenet.0.detect(chunk) {
                    Ok(WakeNetState::Detected) => detected = true,
                    Ok(_) => {}
                    Err(e) => {
                        defmt::warn!("wake-word: detect failed ({:?})", defmt::Debug2Format(&e));
                    }
                });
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

/// Spin forever, parking the task when it can't proceed (disabled,
/// no subscriber slot, registry failure, model not found, chunk-size
/// mismatch, …).
async fn park_forever() -> ! {
    loop {
        embassy_time::Timer::after(embassy_time::Duration::from_secs(3600)).await;
    }
}
