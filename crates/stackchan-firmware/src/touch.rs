//! FT6336U touch poller + rising-edge tap signal.
//!
//! Polls the capacitive touch controller over the shared I²C0 bus at
//! ~60 Hz (matching the FT6336U's native sample rate), detects the
//! 0→1 finger-count rising edge, and publishes a pulse on
//! [`TAP_SIGNAL`]. The render task consumes the signal on each tick
//! and feeds it into [`stackchan_core::modifiers::EmotionFromTouch`].
//!
//! Driven by the firmware's sensor hub ([`crate::sensor_hub`]): the hub
//! owns the single I²C0 polling loop and calls [`TouchPoller::poll`] at
//! [`POLL_PERIOD_MS`], so this module only owns the device state.
//!
//! ## Why signal and not a richer event?
//!
//! The MVP treats every tap as equivalent: the `EmotionFromTouch` modifier
//! only cares that *a* tap happened, not where on the screen. Sending
//! `Signal<_, ()>` keeps this decoupling explicit — if we ever want
//! zone-aware behaviour, growing the signal to `TouchEvent { x, y }`
//! is a local change and the render-side consumer is still a single
//! `try_take` on the signal.
//!
//! ## Boot probe
//!
//! On startup [`TouchPoller::probe`] reads the FT6336U vendor ID once
//! and logs the result. A miswired bus or missing part surfaces as a
//! warn-level line here, but the hub keeps polling — the rest of the
//! firmware (render, head) doesn't depend on touch, so silent
//! degradation is acceptable.

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embedded_hal_async::i2c::I2c as AsyncI2c;
use ft6336u::{Ft6336u, VENDOR_ID_FOCALTECH};

/// Rising-edge tap signal: touch poller → render task.
///
/// The touch poller calls [`Signal::signal`] once per detected
/// 0→1 finger-count transition. The render task consumes via
/// [`Signal::try_take`] on each render tick. Signal semantics (latest
/// wins, no backlog) mean multiple taps between render ticks collapse
/// into a single `tap()` call — fine for tap-to-cycle UX; a future
/// queue could replace the signal if buffering is needed.
pub static TAP_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Poll cadence for the touch controller: 16 ms (60 Hz).
///
/// Matches the controller's native sample rate; polling faster buys no
/// latency (reads would just return the same value twice) and wastes
/// bus time. Public so the sensor hub schedules this poller at the same
/// cadence.
pub const POLL_PERIOD_MS: u64 = 16;

/// FT6336U poller driven by the sensor hub.
///
/// Holds the driver plus the previous poll's finger count so one
/// [`TouchPoller::poll`] call is a complete edge-detection step.
pub struct TouchPoller<I> {
    /// Wrapped FT6336U driver (owns a shared-bus handle).
    touch: Ft6336u<I>,
    /// Finger count reported by the previous poll; `0` on boot or after
    /// a bus error so the next contact still reads as a rising edge.
    previous_fingers: u8,
}

impl<I: AsyncI2c> TouchPoller<I> {
    /// Wrap a bus handle with the FT6336U driver. Does not touch the bus.
    #[must_use]
    pub const fn new(bus: I) -> Self {
        Self {
            touch: Ft6336u::new(bus),
            previous_fingers: 0,
        }
    }

    /// Boot probe: read and log the vendor ID once.
    ///
    /// Non-fatal in every outcome — the hub keeps polling regardless.
    pub async fn probe(&mut self) {
        match self.touch.read_vendor_id().await {
            // Genuine FocalTech part.
            Ok(VENDOR_ID_FOCALTECH) => {
                defmt::info!(
                    "FT6336U: vendor ID 0x{=u8:02X} (FocalTech, expected)",
                    VENDOR_ID_FOCALTECH,
                );
            }
            // CoreS3 variants ship with register-compatible touch silicon
            // that reports a different vendor byte (0x01 has been observed
            // in the wild). The touch-coordinate registers are identical,
            // so taps work fine — no need to alarm the log.
            Ok(0x01) => {
                defmt::info!("FT6336U: vendor ID 0x01 (CoreS3 variant, register-compatible)");
            }
            Ok(id) => defmt::warn!(
                "FT6336U: unexpected vendor ID 0x{=u8:02X} (expected 0x{=u8:02X} or 0x01); taps may misbehave",
                id,
                VENDOR_ID_FOCALTECH,
            ),
            Err(e) => defmt::warn!(
                "FT6336U: vendor-ID read failed (is the chip present?): {}",
                defmt::Debug2Format(&e),
            ),
        }

        defmt::info!(
            "touch task: {=u64} ms tick, publishing rising-edge taps to TAP_SIGNAL",
            POLL_PERIOD_MS,
        );
    }

    /// Read one touch report and publish a rising-edge tap.
    ///
    /// Bus errors log at `warn` and skip the tick; the latched finger
    /// count resets so a transient failure is never mistaken for "still
    /// held" (which would swallow the next real release).
    pub async fn poll(&mut self) {
        match self.touch.read_touch().await {
            Ok(report) => {
                // Rising edge: previous tick had no finger down, this
                // tick has ≥1. Held fingers stay at `fingers >= 1` and
                // don't re-fire; release-and-retouch counts as a new
                // rising edge.
                if self.previous_fingers == 0 && report.fingers > 0 {
                    TAP_SIGNAL.signal(());
                    // Any tap also wakes from operator-commanded
                    // sleep — tapping the screen is the most natural
                    // wake gesture and matches every dormancy
                    // wake-trigger downstream.
                    crate::sleep::wake_if_sleeping();
                    if let Some((x, y)) = report.first {
                        defmt::debug!("touch: tap at ({=u16}, {=u16})", x, y);
                    } else {
                        defmt::debug!("touch: tap (no coord in report)");
                    }
                }
                self.previous_fingers = report.fingers;
            }
            Err(e) => {
                defmt::warn!("touch: read_touch failed: {}", defmt::Debug2Format(&e));
                self.previous_fingers = 0;
            }
        }
    }
}
