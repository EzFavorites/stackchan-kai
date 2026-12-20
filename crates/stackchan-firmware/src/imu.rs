//! BMI270 IMU poller.
//!
//! The sensor hub runs the initialization sequence through
//! [`bmi270::InitMachine`] (resumable so the ~1 s config-blob upload
//! does not block the shared I²C0 bus at boot), then hands the
//! initialised driver to [`ImuPoller`]. Each [`ImuPoller::poll`] reads
//! the 12-byte accel + gyro data block and publishes the decoded
//! [`Measurement`] on [`IMU_SIGNAL`]. The render task drains the
//! signal and writes `avatar.accel_g` / `avatar.gyro_dps` before
//! running the modifier stack, where
//! [`stackchan_core::skills::Handling`] consumes the values to derive
//! `mind.intent` (`PickedUp` / `Shaken` / `Tilted`), and
//! [`stackchan_core::modifiers::EmotionFromIntent`] picks up those intent
//! transitions to drive the visible reaction.
//!
//! ## Error handling
//!
//! - Boot: detection/init failure is logged and the hub disables this
//!   slot. Other firmware tasks (render, head, touch) keep running —
//!   motion reactions silently degrade without blanking the face.
//! - Runtime: transient bus errors log at `warn` and are skipped.
//!   The BMI270 is a polling-only consumer (no interrupts in this
//!   driver), so a missed sample is visible only as one frozen tick.

use bmi270::{Bmi270, Measurement};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::Instant;
use embedded_hal_async::i2c::I2c as AsyncI2c;

/// Latest IMU measurement: IMU poller → render task.
///
/// Every sample is published here; the render task drains with
/// [`Signal::try_take`] and writes the raw values to the `Avatar`
/// before running modifiers. Signal semantics (latest wins, no
/// backlog) mean the render task always sees the freshest reading.
pub static IMU_SIGNAL: Signal<CriticalSectionRawMutex, Measurement> = Signal::new();

/// Poll cadence for the IMU poller: 10 ms (100 Hz).
///
/// Matches BMI270's default accel ODR configured in `Bmi270::init`.
/// Polling faster than the chip's internal sampling just returns
/// duplicate values. Public so the sensor hub schedules this poller at
/// the same cadence.
pub const POLL_PERIOD_MS: u64 = 10;

/// Max number of init attempts before the hub disables the IMU slot.
/// See [`crate::sensor_hub`] for the rationale on why init can fail
/// mid-blob.
pub const INIT_MAX_ATTEMPTS: u32 = 3;

/// Cooldown between init attempts so the BMI270 finishes any partial
/// internal state-machine transition before the next soft-reset.
pub const INIT_RETRY_COOLDOWN_MS: u64 = 200;

/// Initialised BMI270 poller driven by the sensor hub.
pub struct ImuPoller<B> {
    /// Configured driver (init sequence already completed).
    imu: Bmi270<B>,
    /// Number of samples in the current temporary perf window.
    perf_n: u32,
    /// Total read time in the temporary perf window, microseconds.
    perf_us: u64,
    /// Longest single read in the temporary perf window, microseconds.
    perf_max_us: u64,
    /// Wall-clock start of the temporary perf window.
    perf_period_t0: Instant,
}

impl<B: AsyncI2c> ImuPoller<B> {
    /// Wrap an initialised BMI270 driver. Does not touch the bus.
    #[must_use]
    pub fn new(imu: Bmi270<B>) -> Self {
        Self {
            imu,
            perf_n: 0,
            perf_us: 0,
            perf_max_us: 0,
            perf_period_t0: Instant::now(),
        }
    }

    /// Read one 12-byte accel + gyro block and publish it.
    ///
    /// Temporary perf probe: every 50 polls logs the average period and
    /// read duration so the hub's scheduling jitter can be measured.
    pub async fn poll(&mut self) {
        crate::watchdog::IMU.beat();
        let t0 = Instant::now();
        match self.imu.read_measurement().await {
            Ok(m) => {
                crate::net::snapshot::update_imu(m.accel_g, m.gyro_dps);
                IMU_SIGNAL.signal(m);
            }
            Err(e) => defmt::warn!("BMI270: read failed: {}", defmt::Debug2Format(&e)),
        }
        let dt = t0.elapsed().as_micros();
        self.perf_n += 1;
        self.perf_us += dt;
        if dt > self.perf_max_us {
            self.perf_max_us = dt;
        }
        if self.perf_n >= 50 {
            defmt::info!(
                "imu: perf n={=u32} period_ms_avg={=u64} read_us_avg={=u64} read_max_us={=u64}",
                self.perf_n,
                self.perf_period_t0.elapsed().as_millis() / u64::from(self.perf_n),
                self.perf_us / u64::from(self.perf_n),
                self.perf_max_us,
            );
            self.perf_n = 0;
            self.perf_us = 0;
            self.perf_max_us = 0;
            self.perf_period_t0 = Instant::now();
        }
    }
}
