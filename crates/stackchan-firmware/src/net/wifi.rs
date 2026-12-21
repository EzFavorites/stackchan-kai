//! Wi-Fi station-mode task with offline-first retry + soft reconfig.
//!
//! Owns the [`WifiController`] for the duration of the firmware run.
//! On boot, checks the SSID from [`stackchan_net::WifiConfig`] — an
//! empty value means "no Wi-Fi configured", and the task parks on
//! [`WIFI_RECONFIG`] so a later BLE provisioning write or HTTP `PUT
//! /settings` can hand it credentials without a reboot. With a
//! non-empty SSID it configures station mode, attempts to connect,
//! and on disconnection retries with exponential backoff.
//!
//! Soft reconfig: when [`WIFI_RECONFIG`] fires (from the BLE
//! provisioning service or `PUT /settings`), the task drops the
//! current link, swaps creds, and re-enters the connect loop. The
//! HTTP server's settings handler used to return
//! `{"reboot_required": true}` for a Wi-Fi change; with this signal
//! wired up the user-visible recovery is just a brief link blip.

use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Timer};
use esp_radio::wifi::{ClientConfig, ModeConfig, WifiController, WifiEvent};

/// Number of independent receivers the [`WIFI_LINK_WATCH`] supports.
///
/// Active consumers today: SNTP, mDNS, `agent_sidecar`,
/// `audio_debug`, `BluFi` GATT — five. The pool carries three slots
/// of headroom so the next consumer wired in doesn't silently fall
/// through the `WIFI_LINK_WATCH.receiver()` `None` branch and
/// disable itself with no diagnostic. Each slot is one generation
/// counter, so the cost of over-provisioning is bytes, not
/// behaviour. Bump again if the active count ever crosses eight.
pub const WIFI_LINK_WATCH_RECEIVERS: usize = 8;

/// Public link-state watch — downstream tasks (SNTP, mDNS, …) take a
/// receiver each and loop on `.changed()` to gate their own work.
///
/// Was a `Signal<…, WifiLinkState>` until 2026-05; embassy's `Signal`
/// stores only one waker, so two tasks awaiting the same `Signal`
/// race — whichever registers second overwrites the first task's
/// waker, and the first task starves until something else wakes it.
/// In practice that meant either SNTP never time-synced or mDNS never
/// advertised, depending on spawn order. `Watch` is the multi-consumer
/// equivalent: each receiver tracks its own last-seen generation, so
/// every consumer wakes on every transition.
pub static WIFI_LINK_WATCH: Watch<
    CriticalSectionRawMutex,
    WifiLinkState,
    WIFI_LINK_WATCH_RECEIVERS,
> = Watch::new();

/// Latched "link has been up at least once" flag.
///
/// Set the first time [`wifi_task`] observes a [`WifiLinkState::Connected`]
/// transition; never cleared. Used by the HTTP worker pool to gate
/// each worker's first accept call without consuming a
/// [`WIFI_LINK_WATCH`] receiver slot per worker.
pub static LINK_READY: AtomicBool = AtomicBool::new(false);

/// Soft-reconfig signal — replace the active Wi-Fi credentials.
///
/// Producers: HTTP `PUT /settings` (after a successful SD writeback)
/// and the BLE provisioning service (after a writable SSID/PSK
/// characteristic write). The wifi task is the single consumer; new
/// values overwrite older pending ones (latest-wins) before the task
/// actually picks them up, which is the right semantics if a user
/// retries provisioning rapidly.
pub static WIFI_RECONFIG: Signal<CriticalSectionRawMutex, WifiCreds> = Signal::new();

/// Credentials handed to [`WIFI_RECONFIG`].
#[derive(Clone, Debug)]
pub struct WifiCreds {
    /// SSID. Empty string means "park; wait for a non-empty value".
    pub ssid: String,
    /// Pre-shared key. Empty for an open AP.
    pub psk: String,
}

/// Coarse-grained Wi-Fi link state. Published on every transition.
#[derive(Clone, Copy, Debug, defmt::Format)]
pub enum WifiLinkState {
    /// No SSID configured, or the controller is currently between
    /// connect attempts.
    Disconnected,
    /// Connect attempt in progress.
    Connecting,
    /// Joined the AP. The DHCP lease + IP assignment happen in the
    /// embassy-net runner task once the link is up.
    Connected,
}

/// Backoff schedule for connect retries. Saturates at the last entry.
const RETRY_BACKOFF_MS: [u64; 5] = [1_000, 2_000, 5_000, 10_000, 30_000];

/// Wi-Fi station task entry point. Owns the [`WifiController`] for
/// the firmware lifetime. Empty SSID parks on [`WIFI_RECONFIG`] —
/// the avatar runs offline-first; a later BLE provisioning write or
/// `PUT /settings` wakes the task without a reboot.
///
/// The task never returns: the embassy-net runner shares a
/// `WifiDevice` borrowed from the same controller, and dropping the
/// controller would null its backing radio state. On any setup
/// error we log and park rather than `return`.
#[embassy_executor::task]
pub async fn wifi_task(
    mut controller: WifiController<'static>,
    stack: embassy_net::Stack<'static>,
    initial_ssid: String,
    initial_psk: String,
) -> ! {
    let mut creds = WifiCreds {
        ssid: initial_ssid,
        psk: initial_psk,
    };
    // `controller.start_async()` is one-shot per radio lifetime. Track
    // whether we've called it so a fresh boot with an empty SSID
    // doesn't start the radio until the first valid creds arrive
    // (saving idle airtime), and a re-provisioning doesn't try to
    // start it twice.
    let mut started = false;

    loop {
        if creds.ssid.trim().is_empty() {
            defmt::info!("wifi: no SSID configured, idle");
            WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);
            creds = WIFI_RECONFIG.wait().await;
            continue;
        }

        let client_cfg = ClientConfig::default()
            .with_ssid(creds.ssid.clone())
            .with_password(creds.psk.clone());
        if let Err(e) = controller.set_config(&ModeConfig::Client(client_cfg)) {
            defmt::error!(
                "wifi: set_config rejected ({}); waiting for next provisioning",
                defmt::Debug2Format(&e)
            );
            WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);
            creds = WIFI_RECONFIG.wait().await;
            continue;
        }
        if !started {
            let heap_free_before =
                esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into());
            if let Err(e) = controller.start_async().await {
                defmt::error!(
                    "wifi: start_async failed ({}); parking",
                    defmt::Debug2Format(&e)
                );
                park_forever().await;
            }
            let heap_free_after =
                esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into());
            defmt::info!(
                "wifi: heap internal free before/after start_async={=usize}/{=usize}",
                heap_free_before,
                heap_free_after,
            );
            started = true;
        }

        let next_creds = run_connect_loop(&mut controller, stack, creds.ssid.as_str()).await;
        creds = next_creds;
    }
}

/// Outcome of one lease-probe tick in the live loop.
enum LeaseProbe {
    /// The STA dropped association between event waits — treat as the
    /// disconnect event.
    Dropped,
    /// A lease is present (logged once on the first sighting).
    Acquired,
    /// Still leaseless; an RSSI-stamped heartbeat was logged.
    Waiting,
}

/// One heartbeat tick. The disconnect event can race the 5 s timer:
/// `is_connected()` guards against logging a phantom heartbeat for a
/// link that just died. A transient radio error on the poll keeps
/// the tick neutral (the disconnect event still owns detection).
fn lease_probe(
    controller: &WifiController<'static>,
    stack: embassy_net::Stack<'static>,
    had_lease: bool,
) -> LeaseProbe {
    if matches!(controller.is_connected(), Ok(false)) {
        return LeaseProbe::Dropped;
    }
    stack.config_v4().map_or_else(
        || {
            match controller.rssi() {
                Ok(rssi) => defmt::warn!(
                    "wifi: associated, awaiting DHCP lease (rssi={=i32} dBm)",
                    rssi
                ),
                Err(_) => {
                    defmt::warn!("wifi: associated, awaiting DHCP lease (rssi unavailable)");
                }
            }
            LeaseProbe::Waiting
        },
        |cfg| {
            let addr = cfg.address.address();
            if !had_lease {
                defmt::info!(
                    "wifi: DHCP lease acquired {}.{}.{}.{}",
                    addr.octets()[0],
                    addr.octets()[1],
                    addr.octets()[2],
                    addr.octets()[3],
                );
            }
            LeaseProbe::Acquired
        },
    )
}

/// Sleeps forever without dropping the caller's stack — used by
/// `wifi_task`'s unrecoverable error paths (where `start_async`
/// itself failed). The embassy-net runner borrows the `WifiDevice`
/// from the controller this task owns, so returning would null the
/// runner's backing state and trip a `LoadProhibited` exception.
async fn park_forever() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// Heartbeat cadence while associated but leaseless. 5 s — enough
/// resolution to correlate with a DHCP client's retry schedule
/// (smoltcp retries at ~5 s intervals) without flooding the log.
const LEASE_HEARTBEAT_PERIOD_S: u64 = 5;

/// Connect / reconnect loop with exponential backoff *and* reconfig
/// handling. Returns the new credentials when [`WIFI_RECONFIG`] fires;
/// the caller (`wifi_task`) re-applies them via `set_config` and
/// re-enters this loop.
async fn run_connect_loop(
    controller: &mut WifiController<'static>,
    stack: embassy_net::Stack<'static>,
    ssid: &str,
) -> WifiCreds {
    let mut backoff_idx: usize = 0;
    loop {
        defmt::info!("wifi: connecting to ssid={=str}", ssid);
        WIFI_LINK_WATCH.sender().send(WifiLinkState::Connecting);

        let connect_outcome = select(controller.connect_async(), WIFI_RECONFIG.wait()).await;
        match connect_outcome {
            Either::First(Ok(())) => {
                defmt::info!("wifi: connected");
                crate::event_log::record(crate::event_log::Kind::Lifecycle, "wifi: connected");
                WIFI_LINK_WATCH.sender().send(WifiLinkState::Connected);
                LINK_READY.store(true, Ordering::Release);
                backoff_idx = 0;

                // Live loop: stay here while associated. A periodic
                // timer races the disconnect/reconfig events; on each
                // timer tick we check the DHCP lease and, while none
                // has landed, log an RSSI-stamped heartbeat so a
                // silent DHCP server shows up in the log instead of
                // total silence.
                let mut had_lease = false;
                'live: loop {
                    let live_outcome = select3(
                        controller.wait_for_event(WifiEvent::StaDisconnected),
                        WIFI_RECONFIG.wait(),
                        Timer::after(Duration::from_secs(LEASE_HEARTBEAT_PERIOD_S)),
                    )
                    .await;
                    match live_outcome {
                        Either3::First(()) => {
                            defmt::warn!("wifi: link dropped; reconnecting");
                            crate::event_log::record(
                                crate::event_log::Kind::Warn,
                                "wifi: link dropped",
                            );
                            WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);
                            break 'live;
                        }
                        Either3::Second(new_creds) => {
                            defmt::info!(
                                "wifi: reconfig while connected (new ssid={=str})",
                                new_creds.ssid.as_str()
                            );
                            // Best-effort disconnect before returning the
                            // new creds: connect_async at the top of the
                            // outer loop will reset the controller state
                            // even if this fails, so a stuck disconnect
                            // shouldn't strand the reconfig request.
                            let _ = controller.disconnect_async().await;
                            WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);
                            return new_creds;
                        }
                        Either3::Third(()) => match lease_probe(controller, stack, had_lease) {
                            LeaseProbe::Dropped => {
                                defmt::warn!("wifi: link dropped (poll); reconnecting");
                                crate::event_log::record(
                                    crate::event_log::Kind::Warn,
                                    "wifi: link dropped",
                                );
                                WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);
                                break 'live;
                            }
                            LeaseProbe::Acquired => had_lease = true,
                            LeaseProbe::Waiting => had_lease = false,
                        },
                    }
                }
            }
            Either::First(Err(e)) => {
                let backoff_ms = RETRY_BACKOFF_MS[backoff_idx];
                defmt::warn!(
                    "wifi: connect failed ({}); retry in {=u64} ms",
                    defmt::Debug2Format(&e),
                    backoff_ms
                );
                WIFI_LINK_WATCH.sender().send(WifiLinkState::Disconnected);

                let wait_outcome = select(
                    Timer::after(Duration::from_millis(backoff_ms)),
                    WIFI_RECONFIG.wait(),
                )
                .await;
                match wait_outcome {
                    Either::First(()) => {
                        if backoff_idx + 1 < RETRY_BACKOFF_MS.len() {
                            backoff_idx += 1;
                        }
                    }
                    Either::Second(new_creds) => {
                        defmt::info!(
                            "wifi: reconfig during backoff (new ssid={=str})",
                            new_creds.ssid.as_str()
                        );
                        return new_creds;
                    }
                }
            }
            Either::Second(new_creds) => {
                defmt::info!(
                    "wifi: reconfig during connect attempt (new ssid={=str})",
                    new_creds.ssid.as_str()
                );
                // The connect attempt may still be in flight in the
                // radio; the outer loop's `set_config` + `connect_async`
                // supersede it. A speculative `disconnect_async` here
                // would block on a `StaDisconnected` event the radio
                // may never emit (we never reached `Connected`).
                return new_creds;
            }
        }
    }
}
