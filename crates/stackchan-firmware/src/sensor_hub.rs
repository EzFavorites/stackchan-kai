//! Single-task sensor hub for the internal I²C0 bus.
//!
//! Before this module the firmware spawned seven embassy tasks that
//! each owned a [`SharedI2c`] handle and polled one device on its own
//! `Timer::after` cadence: touch (16 ms), BMI270 IMU (10 ms), LED ring
//! (33 ms), body touch (50 ms), power button (50 ms), ambient light
//! (500 ms) and battery/PMIC (1 s). They competed for the bus through
//! the FIFO ticket lock in [`crate::shared_i2c`] and for the core-0
//! executor through independent timer wakeups.
//!
//! The hub runs the same devices from one deadline-driven loop:
//!
//! - one task, one bus handle per device (all on the same task so the
//!   bus lock is effectively uncontended), one wake per due deadline;
//! - every device keeps its own period and phase — see the
//!   `POLL_PERIOD_MS` constants exported by the device modules;
//! - the BMI270 config-blob upload is advanced by
//!   [`bmi270::InitMachine`] steps rather than a blocking `init()`
//!   await, so the ~1 s boot upload no longer delays the other
//!   sensors' first polls;
//! - a late slot advances on its fixed grid (skipping missed slots)
//!   instead of bursting back-to-back to catch up.
//!
//! Rare shared-bus users (RTC writes from SNTP/desktop time, audio
//! codec init, camera SCCB init on core 1) still go through the ticket
//! lock; only the periodic polling moved here.

use bmi270::{Bmi270, InitMachine, InitProgress};
use embassy_time::{Delay, Duration, Instant, Timer};

use crate::ambient::{self, AmbientPoller};
use crate::body_touch::{self, BodyTouchPoller};
use crate::button::{self, ButtonPoller};
use crate::imu::{self, ImuPoller};
use crate::leds::{self, LedPoller};
use crate::power::{self, PowerPoller};
use crate::shared_i2c::{SharedI2c, SharedI2cBus};
use crate::touch::{self, TouchPoller};

/// State of the BMI270 slot: resumable init machine, live poller, or
/// disabled after detection/init exhausted its retry budget.
enum ImuSlot {
    /// Running the init sequence; `machine` owns the driver and
    /// `due_ms` is the next step time on the hub clock.
    Init {
        /// Resumable init state machine owning the undetected-state
        /// driver.
        machine: InitMachine<SharedI2c>,
        /// Next step time, ms since hub start.
        due_ms: u64,
        /// Current attempt number (`1..=INIT_MAX_ATTEMPTS`).
        attempt: u32,
    },
    /// Initialised and polling.
    Ready {
        /// Configured IMU poller.
        poller: ImuPoller<SharedI2c>,
        /// Next poll time, ms since hub start.
        due_ms: u64,
    },
    /// Detection or initialisation failed — no IMU-driven behaviour.
    Disabled,
}

/// All hub-owned devices plus their fixed-grid deadlines (ms since
/// [`Hub::start`]).
struct Hub {
    /// Clock origin used by every deadline in this struct.
    start: Instant,
    /// FT6336U touch poller (always polled).
    touch: TouchPoller<SharedI2c>,
    /// Touch slot deadline.
    touch_due: u64,
    /// `Si12T` body-touch poller (polled even after a failed init).
    body_touch: BodyTouchPoller<SharedI2c>,
    /// Body-touch slot deadline.
    body_touch_due: u64,
    /// LTR-553 ambient poller; `None` after a failed init.
    ambient: Option<AmbientPoller<SharedI2c>>,
    /// Ambient slot deadline.
    ambient_due: u64,
    /// AXP2101 power-button poller; `None` after failed IRQ enable.
    button: Option<ButtonPoller<SharedI2c>>,
    /// Button slot deadline.
    button_due: u64,
    /// PY32 LED-ring poller.
    led: LedPoller<SharedI2c>,
    /// LED slot deadline.
    led_due: u64,
    /// AXP2101 battery / USB poller.
    power: PowerPoller<SharedI2c>,
    /// Power slot deadline.
    power_due: u64,
    /// BMI270 state slot.
    imu: ImuSlot,
}

impl Hub {
    /// Run every boot probe / init once, then return the hub with its
    /// initial deadlines. First touch / ambient / button / LED / power
    /// slots are due immediately; body touch waits for its post-init
    /// settle; the IMU slot starts on the first init-machine step.
    async fn boot(bus: &'static SharedI2cBus) -> Self {
        let start = Instant::now();
        let now_ms = || start.elapsed().as_millis();

        // Probes and inits run in a fixed order so the boot log is
        // deterministic. Each logs its own outcome; failures disable
        // only the affected slot, mirroring the old per-task parking.
        let mut touch = TouchPoller::new(SharedI2c::new(bus));
        touch.probe().await;

        let mut body_touch = BodyTouchPoller::new(SharedI2c::new(bus));
        body_touch.init().await;
        let body_touch_due = now_ms() + body_touch::POST_INIT_SETTLE_MS;

        let mut ambient = AmbientPoller::new(SharedI2c::new(bus));
        let ambient_ok = ambient.init().await;
        let ambient = ambient_ok.then_some(ambient);

        let mut button = ButtonPoller::new(SharedI2c::new(bus));
        let button_ok = button.init().await;
        let button = button_ok.then_some(button);

        let mut led = LedPoller::new(SharedI2c::new(bus));
        led.init().await;

        let power = PowerPoller::new(SharedI2c::new(bus));
        power.announce();

        // BMI270 detection is a single chip-id read on each candidate
        // address; the resumable init machine then advances one bus
        // step per hub slot so the other devices keep being polled
        // during the ~1 s blob upload.
        let mut delay = Delay;
        let imu = Bmi270::detect(SharedI2c::new(bus), &mut delay)
            .await
            .map_or_else(
                |_| {
                    defmt::error!("BMI270: detection failed; IMU-driven behaviors disabled");
                    ImuSlot::Disabled
                },
                |imu| {
                    defmt::info!("BMI270: detected at 0x{=u8:02X}", imu.address());
                    ImuSlot::Init {
                        machine: InitMachine::new(imu),
                        due_ms: now_ms(),
                        attempt: 1,
                    }
                },
            );

        Self {
            start,
            touch,
            touch_due: 0,
            body_touch,
            body_touch_due,
            ambient,
            ambient_due: 0,
            button,
            button_due: 0,
            led,
            led_due: 0,
            power,
            power_due: 0,
            imu,
        }
    }

    /// Milliseconds elapsed since hub start.
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis()
    }

    /// Service every slot due at `now_ms`.
    ///
    /// Priority order: IMU (tightest period, ~1.4 ms bus time) first,
    /// then touch, then the light 50 ms devices before the ~3 ms LED
    /// write, with ambient/power last. A slot that becomes due during
    /// an earlier slot's await is serviced on the next loop turn
    /// (the sleep below never blocks when the earliest deadline has
    /// already passed).
    async fn service_due(&mut self, now_ms: u64) {
        service_imu(&mut self.imu, now_ms).await;

        if now_ms >= self.touch_due {
            self.touch.poll().await;
            self.touch_due =
                next_grid_deadline(self.touch_due, touch::POLL_PERIOD_MS, self.now_ms());
        }
        if now_ms >= self.button_due {
            if let Some(poller) = self.button.as_mut() {
                poller.poll().await;
            }
            self.button_due =
                next_grid_deadline(self.button_due, button::POLL_PERIOD_MS, self.now_ms());
        }
        if now_ms >= self.body_touch_due {
            self.body_touch.poll().await;
            self.body_touch_due = next_grid_deadline(
                self.body_touch_due,
                body_touch::POLL_PERIOD_MS,
                self.now_ms(),
            );
        }
        if now_ms >= self.led_due {
            self.led.poll().await;
            self.led_due = next_grid_deadline(self.led_due, leds::POLL_PERIOD_MS, self.now_ms());
        }
        if now_ms >= self.ambient_due {
            if let Some(poller) = self.ambient.as_mut() {
                poller.poll().await;
            }
            self.ambient_due =
                next_grid_deadline(self.ambient_due, ambient::POLL_PERIOD_MS, self.now_ms());
        }
        if now_ms >= self.power_due {
            self.power.poll().await;
            self.power_due =
                next_grid_deadline(self.power_due, power::POLL_PERIOD_MS, self.now_ms());
        }
    }

    /// Earliest deadline among all active slots, ms since hub start.
    fn next_deadline_ms(&self) -> u64 {
        let mut next = self
            .touch_due
            .min(self.button_due)
            .min(self.body_touch_due)
            .min(self.led_due)
            .min(self.ambient_due)
            .min(self.power_due);
        match &self.imu {
            ImuSlot::Init { due_ms, .. } | ImuSlot::Ready { due_ms, .. } => {
                next = next.min(*due_ms);
            }
            ImuSlot::Disabled => {}
        }
        next
    }
}

/// Run the internal-I²C0 sensor hub forever. Spawned once from `main`
/// as an embassy task; never returns.
pub async fn run_sensor_hub(bus: &'static SharedI2cBus) -> ! {
    let mut hub = Hub::boot(bus).await;
    loop {
        hub.service_due(hub.now_ms()).await;
        let now_ms = hub.now_ms();
        let next = hub.next_deadline_ms();
        if next > now_ms {
            Timer::after(Duration::from_millis(next - now_ms)).await;
        }
    }
}

/// Advance a fixed-grid periodic deadline past `now_ms`.
///
/// The next deadline is the slot's previous deadline plus one period;
/// if the hub was late enough that this is already in the past, whole
/// periods are skipped to land on the first grid point strictly after
/// `now_ms` — a late slot never bursts to catch up.
fn next_grid_deadline(previous_due_ms: u64, period_ms: u64, now_ms: u64) -> u64 {
    let period_ms = period_ms.max(1);
    let next = previous_due_ms.saturating_add(period_ms);
    if next > now_ms {
        return next;
    }
    let missed_periods = (now_ms - next) / period_ms + 1;
    next.saturating_add(missed_periods.saturating_mul(period_ms))
}

/// Advance the BMI270 slot if it is due at `now_ms`.
///
/// Moves the slot state out before awaiting so the init machine (which
/// owns the driver) or the poller can be held across the await and
/// written straight back into the slot.
async fn service_imu(slot: &mut ImuSlot, now_ms: u64) {
    let due_ms = match slot {
        ImuSlot::Init { due_ms, .. } | ImuSlot::Ready { due_ms, .. } => *due_ms,
        ImuSlot::Disabled => return,
    };
    if now_ms < due_ms {
        return;
    }

    let current = core::mem::replace(slot, ImuSlot::Disabled);
    *slot = match current {
        ImuSlot::Init {
            mut machine,
            due_ms: _,
            attempt,
        } => match machine.step().await {
            Ok(InitProgress::Complete) => {
                defmt::info!(
                    "BMI270: init complete — polling @ {=u64} ms tick, publishing to IMU_SIGNAL",
                    imu::POLL_PERIOD_MS,
                );
                ImuSlot::Ready {
                    poller: ImuPoller::new(machine.into_bmi270()),
                    due_ms: now_ms,
                }
            }
            Ok(InitProgress::WaitMicros(us)) => ImuSlot::Init {
                machine,
                due_ms: now_ms + u64::from(us).div_ceil(1_000),
                attempt,
            },
            Ok(InitProgress::Continue) => ImuSlot::Init {
                machine,
                due_ms: now_ms,
                attempt,
            },
            Err(e) if attempt < imu::INIT_MAX_ATTEMPTS => {
                defmt::warn!(
                    "BMI270: init attempt {=u32}/{=u32} failed ({}); retrying in {=u64} ms",
                    attempt,
                    imu::INIT_MAX_ATTEMPTS,
                    defmt::Debug2Format(&e),
                    imu::INIT_RETRY_COOLDOWN_MS,
                );
                ImuSlot::Init {
                    machine: InitMachine::new(machine.into_bmi270()),
                    due_ms: now_ms + imu::INIT_RETRY_COOLDOWN_MS,
                    attempt: attempt + 1,
                }
            }
            Err(e) => {
                defmt::warn!(
                    "BMI270: init failed after {=u32} attempts ({}); IMU-driven behaviors disabled",
                    imu::INIT_MAX_ATTEMPTS,
                    defmt::Debug2Format(&e),
                );
                ImuSlot::Disabled
            }
        },
        ImuSlot::Ready { mut poller, due_ms } => {
            poller.poll().await;
            ImuSlot::Ready {
                poller,
                due_ms: next_grid_deadline(due_ms, imu::POLL_PERIOD_MS, now_ms),
            }
        }
        ImuSlot::Disabled => ImuSlot::Disabled,
    };
}
