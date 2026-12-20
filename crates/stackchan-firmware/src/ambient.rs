//! LTR-553 ambient-light poller.
//!
//! Polls the chip at 2 Hz (plenty for ambient — the human eye doesn't
//! adapt fast enough to care about higher rates) and publishes the
//! latest lux estimate on [`AMBIENT_LUX_SIGNAL`]. The render task
//! drains the signal, writes `avatar.ambient_lux`, and runs
//! [`stackchan_core::modifiers::EmotionFromAmbient`].
//!
//! Driven by the firmware's sensor hub ([`crate::sensor_hub`]), which
//! calls [`AmbientPoller::init`] once at boot and then schedules
//! [`AmbientPoller::poll`] every [`POLL_PERIOD_MS`].
//!
//! ## Boot probe
//!
//! [`AmbientPoller::init`] runs the init sequence and logs the outcome.
//! An init failure logs at `error` and returns `false`; the hub then
//! disables this poller's slot. The rest of the firmware keeps running
//! — ambient-driven behavior silently degrades into "never sleepy"
//! without affecting touch, pickup, or the render stack.

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embedded_hal_async::i2c::I2c as AsyncI2c;
use ltr553::Ltr553;

/// Latest ambient-light reading: ambient poller → render task. Lux only
/// — the render-side consumer doesn't care about raw channels (those
/// are available via `examples/ambient_bench.rs` for calibration).
pub static AMBIENT_LUX_SIGNAL: Signal<CriticalSectionRawMutex, f32> = Signal::new();

/// Poll cadence: 500 ms.
///
/// Matches the LTR-553's default measurement rate (the chip updates
/// its internal channels every 500 ms), so reading faster just returns
/// duplicates. Public so the sensor hub schedules this poller at the
/// same cadence.
pub const POLL_PERIOD_MS: u64 = 500;

/// LTR-553 poller driven by the sensor hub.
pub struct AmbientPoller<I> {
    /// Wrapped LTR-553 driver (owns a shared-bus handle).
    als: Ltr553<I>,
}

impl<I: AsyncI2c> AmbientPoller<I> {
    /// Wrap a bus handle with the LTR-553 driver. Does not touch the bus.
    #[must_use]
    pub const fn new(bus: I) -> Self {
        Self {
            als: Ltr553::new(bus),
        }
    }

    /// Run the init sequence. Returns `true` on success; the hub
    /// disables the ambient slot on `false`.
    pub async fn init(&mut self) -> bool {
        match self.als.init().await {
            Ok(()) => {
                defmt::info!(
                    "LTR-553: init complete — polling @ {=u64} ms tick",
                    POLL_PERIOD_MS,
                );
                true
            }
            Err(e) => {
                defmt::error!(
                    "LTR-553: init failed ({}); ambient-driven behaviors disabled",
                    defmt::Debug2Format(&e),
                );
                false
            }
        }
    }

    /// Read one ambient-light sample and publish the lux estimate.
    pub async fn poll(&mut self) {
        crate::watchdog::AMBIENT.beat();
        match self.als.read_ambient().await {
            Ok(reading) => {
                crate::net::snapshot::update_ambient_lux(reading.lux);
                AMBIENT_LUX_SIGNAL.signal(reading.lux);
                defmt::debug!(
                    "LTR-553: ch0={=u16} ch1={=u16} lux={=f32}",
                    reading.ch0,
                    reading.ch1,
                    reading.lux,
                );
            }
            Err(e) => defmt::warn!("LTR-553: read failed: {}", defmt::Debug2Format(&e),),
        }
    }
}
