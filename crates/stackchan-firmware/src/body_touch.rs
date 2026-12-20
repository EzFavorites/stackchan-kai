//! `Si12T` body-touch poller.
//!
//! Polls the back-of-head 3-zone capacitive controller over the shared
//! I²C0 bus at the same 50 ms cadence the M5Stack reference firmware
//! uses, and publishes the per-zone state on [`BODY_TOUCH_SIGNAL`].
//! The render task drains the signal each tick into
//! `entity.perception.body_touch`.
//!
//! Continuous state, not edges — modifiers / skills do their own
//! tap / hold / swipe detection on top.
//!
//! Driven by the firmware's sensor hub ([`crate::sensor_hub`]), which
//! calls [`BodyTouchPoller::init`] once at boot, waits
//! [`POST_INIT_SETTLE_MS`], then calls [`BodyTouchPoller::poll`] every
//! [`POLL_PERIOD_MS`].

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::Delay;
use embedded_hal_async::i2c::I2c as AsyncI2c;
use si12t::{Intensity, Si12t};
use stackchan_core::BodyTouch;

/// Latest body-touch reading: body-touch poller → render task.
///
/// The poller replaces the value once per poll. Render-side `try_take`
/// drops misses (latest wins) — same Signal pattern as the other
/// sensor tasks.
pub static BODY_TOUCH_SIGNAL: Signal<CriticalSectionRawMutex, BodyTouch> = Signal::new();

/// Poll cadence — matches the M5Stack reference body-touch task. Public
/// so the sensor hub schedules this poller at the same cadence.
pub const POLL_PERIOD_MS: u64 = 50;

/// `Si12T` post-init settle: 200 ms.
///
/// The reference task waits this long after `si12t_setup` before the
/// first read; the chip is in an undefined state until then and reports
/// `0xFF` / `0x3F`. Public so the sensor hub delays this poller's first
/// slot by the same amount.
pub const POST_INIT_SETTLE_MS: u64 = 200;

/// `Si12T` poller driven by the sensor hub.
pub struct BodyTouchPoller<I> {
    /// Wrapped `Si12T` driver (owns a shared-bus handle).
    chip: Si12t<I>,
}

impl<I: AsyncI2c> BodyTouchPoller<I> {
    /// Wrap a bus handle with the `Si12T` driver. Does not touch the bus.
    #[must_use]
    pub const fn new(bus: I) -> Self {
        Self {
            chip: Si12t::new(bus),
        }
    }

    /// Run the chip's init sequence. Returns `true` on success.
    ///
    /// A failure logs at `warn` and returns `false`; the hub still
    /// polls afterwards because the old loop kept going on the stale
    /// default registers — a stuck init must never blank the face.
    pub async fn init(&mut self) -> bool {
        let mut delay = Delay;
        if let Err(e) = self.chip.init(&mut delay).await {
            defmt::warn!(
                "Si12T: init failed — body-touch will publish stale defaults: {}",
                defmt::Debug2Format(&e),
            );
            false
        } else {
            defmt::info!(
                "Si12T: body-touch task ready (poll {=u64} ms)",
                POLL_PERIOD_MS
            );
            true
        }
    }

    /// Read the current touch state and publish it.
    ///
    /// Any contact also wakes the avatar — pressing the back-of-head
    /// pads is the most natural way to rouse a sleeping desk-toy.
    pub async fn poll(&mut self) {
        match self.chip.read_touch().await {
            Ok(touch) => {
                let left = intensity_u8(touch.intensity.0);
                let centre = intensity_u8(touch.intensity.1);
                let right = intensity_u8(touch.intensity.2);
                crate::net::snapshot::update_body_touch(left, centre, right);
                if left + centre + right > 0 {
                    crate::sleep::wake_if_sleeping();
                }
                BODY_TOUCH_SIGNAL.signal(BodyTouch {
                    left,
                    centre,
                    right,
                });
            }
            Err(e) => defmt::warn!("Si12T: read_touch failed: {}", defmt::Debug2Format(&e),),
        }
    }
}

/// Convert the driver's `Intensity` enum to the engine's `0..=3`
/// numeric encoding.
const fn intensity_u8(i: Intensity) -> u8 {
    match i {
        Intensity::None => 0,
        Intensity::Low => 1,
        Intensity::Mid => 2,
        Intensity::High => 3,
    }
}
