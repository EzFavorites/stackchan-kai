//! Fair arbitration for the internal I²C0 bus shared by every sensor task.
//!
//! Replaces the generic `I2cDevice` + `embassy_sync::Mutex` combination
//! with a FIFO ticket lock. That mutex stores a *single* waiter waker:
//! with six tasks contending for the bus every registration wakes the
//! previous waiter (wake ping-pong), and a task whose `Ticker` is due
//! can re-lock synchronously right after releasing — before any woken
//! waiter is polled — monopolising the bus until its ticker drains.
//! On hardware that showed up as `ambient`/`power` watchdog channels at
//! `0 beats` for tens of seconds and `imu` bursting back-to-back reads.
//!
//! Here every `lock()` takes a ticket and is served strictly in order:
//! the guard's `Drop` advances `now_serving` and wakes all waiters, so
//! a release hands the next turn to the oldest waiter even if the
//! releasing task immediately tries to lock again. Cancellation is
//! handled by [`LockTicket`]: a dropped pending waiter marks its ticket
//! cancelled so `now_serving` can skip it. The arbiter state uses a
//! critical-section mutex (not `NoopRawMutex`) because callers can live on
//! either core now that camera + wake-word run on core 1.

#![allow(
    unsafe_code,
    reason = "`SharedI2cBus` exposes `&mut I2c` only through the FIFO ticket guard; \
              the executor is single-threaded"
)]

use core::cell::{RefCell, UnsafeCell};
use core::future::poll_fn;
use core::task::Poll;

use embassy_embedded_hal::shared_bus::I2cDeviceError;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::waitqueue::MultiWakerRegistration;
use embedded_hal_async::i2c::{ErrorType, I2c as AsyncI2c, Operation};
use esp_hal::i2c::master::I2c;

/// Upper bound on simultaneous waiters. Six sensor tasks plus the boot
/// scan / OTA / RTC callers stay well under this.
const MAX_WAITERS: usize = 16;

/// Bus arbiter state guarded by a short blocking mutex.
struct LockState {
    /// Ticket handed to the next caller of `lock()`.
    next_ticket: u32,
    /// Ticket currently allowed to use the bus.
    now_serving: u32,
    /// Wakers of tasks waiting for their ticket. All are woken on every
    /// unlock; only the task whose ticket == `now_serving` proceeds.
    waiters: MultiWakerRegistration<MAX_WAITERS>,
    /// Tickets whose pending `lock()` future was dropped before being
    /// served; skipped as `now_serving` advances.
    cancelled: heapless::Vec<u32, MAX_WAITERS>,
}

impl LockState {
    /// Skip over consecutive cancelled tickets at `now_serving`.
    fn advance_past_cancelled(&mut self) {
        while let Some(pos) = self
            .cancelled
            .iter()
            .position(|&t| t == self.now_serving)
        {
            self.cancelled.swap_remove(pos);
            self.now_serving = self.now_serving.wrapping_add(1);
        }
    }
}

/// Shared handle onto the internal I²C0 bus (created once in `board::bringup`).
pub struct SharedI2cBus {
    /// The wrapped async I²C0 peripheral; only touched via a ticket guard.
    bus: UnsafeCell<I2c<'static, esp_hal::Async>>,
    /// Short-lived arbiter state (tickets + waiter wakers).
    state: BlockingMutex<CriticalSectionRawMutex, RefCell<LockState>>,
}

// SAFETY: the bus is only reachable through `&mut` obtained from a
// `SharedI2cGuard`, which owns the exclusive ticket. The ticket state
// itself is guarded by a critical-section mutex because camera / wake-word
// callers may run on the second core while the sensor tasks run on core 0.
unsafe impl Sync for SharedI2cBus {}

impl SharedI2cBus {
    /// Wrap a configured async `I2c` instance for multi-task sharing.
    #[must_use]
    pub const fn new(bus: I2c<'static, esp_hal::Async>) -> Self {
        Self {
            bus: UnsafeCell::new(bus),
            state: BlockingMutex::new(RefCell::new(LockState {
                next_ticket: 0,
                now_serving: 0,
                waiters: MultiWakerRegistration::new(),
                cancelled: heapless::Vec::new(),
            })),
        }
    }

    /// Create a device handle usable with any `embedded-hal-async` I²C
    /// driver. Mirrors the old `I2cDevice::new(bus)` call shape.
    #[must_use]
    pub const fn device(&'static self) -> SharedI2c {
        SharedI2c { bus: self }
    }

    /// Take the next FIFO ticket and wait until it is our turn.
    async fn lock(&self) -> SharedI2cGuard<'_> {
        let ticket = self.state.lock(|s| {
            let mut s = s.borrow_mut();
            let t = s.next_ticket;
            s.next_ticket = s.next_ticket.wrapping_add(1);
            t
        });
        let mut pending = LockTicket {
            bus: self,
            ticket,
            pending: true,
        };
        poll_fn(|cx| {
            self.state.lock(|s| {
                let mut s = s.borrow_mut();
                if s.now_serving == ticket {
                    Poll::Ready(())
                } else {
                    s.waiters.register(cx.waker());
                    Poll::Pending
                }
            })
        })
        .await;
        pending.pending = false;
        SharedI2cGuard { bus: self }
    }
}

/// Cancellation guard for a not-yet-acquired ticket.
struct LockTicket<'a> {
    /// Bus whose ticket we hold.
    bus: &'a SharedI2cBus,
    /// The ticket this future acquired.
    ticket: u32,
    /// True until `lock()` reaches the point of no return (turn granted).
    pending: bool,
}

impl Drop for LockTicket<'_> {
    fn drop(&mut self) {
        if !self.pending {
            return;
        }
        self.bus.state.lock(|s| {
            let mut st = s.borrow_mut();
            if st.now_serving == self.ticket {
                // Turn already passed to us; release it to the next waiter.
                st.now_serving = st.now_serving.wrapping_add(1);
                st.advance_past_cancelled();
                st.waiters.wake();
            } else {
                // `cancelled` holds at most `next_ticket - now_serving`
                // entries, which is bounded by the number of tasks that
                // can be parked in `lock()` — always < MAX_WAITERS.
                let _ = st.cancelled.push(self.ticket);
            }
        });
    }
}

/// Exclusive-access token over [`SharedI2cBus`]; releasing it passes the turn
/// to the oldest waiter.
pub struct SharedI2cGuard<'a> {
    /// Bus whose turn this guard owns.
    bus: &'a SharedI2cBus,
}

impl SharedI2cGuard<'_> {
    /// Exclusive access to the underlying peripheral while the turn is held.
    fn bus_mut(&mut self) -> &mut I2c<'static, esp_hal::Async> {
        // SAFETY: the guard's ticket equals `now_serving`, so no other task
        // holds a live guard; the borrow ends before `Drop` releases the turn.
        unsafe { &mut *self.bus.bus.get() }
    }
}

impl Drop for SharedI2cGuard<'_> {
    fn drop(&mut self) {
        self.bus.state.lock(|s| {
            let mut st = s.borrow_mut();
            st.now_serving = st.now_serving.wrapping_add(1);
            st.advance_past_cancelled();
            st.waiters.wake();
        });
    }
}

/// Cloneable-by-construction device handle onto [`SharedI2cBus`].
///
/// Implements `embedded_hal_async::i2c::I2c` with the same error type the
/// previous `I2cDevice` wrapper used, so existing drivers and call sites
/// keep their signatures.
pub struct SharedI2c {
    /// Shared bus this device handle locks per transaction.
    bus: &'static SharedI2cBus,
}

impl SharedI2c {
    /// Construct a handle from the `'static` bus reference.
    pub const fn new(bus: &'static SharedI2cBus) -> Self {
        Self { bus }
    }
}

impl ErrorType for SharedI2c {
    type Error = I2cDeviceError<esp_hal::i2c::master::Error>;
}

impl AsyncI2c for SharedI2c {
    async fn read(&mut self, address: u8, read: &mut [u8]) -> Result<(), Self::Error> {
        let mut guard = self.bus.lock().await;
        AsyncI2c::read(guard.bus_mut(), address, read)
            .await
            .map_err(I2cDeviceError::I2c)
    }

    async fn write(&mut self, address: u8, write: &[u8]) -> Result<(), Self::Error> {
        let mut guard = self.bus.lock().await;
        AsyncI2c::write(guard.bus_mut(), address, write)
            .await
            .map_err(I2cDeviceError::I2c)
    }

    async fn write_read(
        &mut self,
        address: u8,
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Self::Error> {
        let mut guard = self.bus.lock().await;
        AsyncI2c::write_read(guard.bus_mut(), address, write, read)
            .await
            .map_err(I2cDeviceError::I2c)
    }

    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        let mut guard = self.bus.lock().await;
        AsyncI2c::transaction(guard.bus_mut(), address, operations)
            .await
            .map_err(I2cDeviceError::I2c)
    }
}
