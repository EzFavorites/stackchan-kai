//! Persistent boot state in RTC fast RAM.
//!
//! Complements [`crate::crash`]: the crash latch captures *what* broke,
//! this module captures *how often* and *what to do about it*. Both live
//! in `rtc_fast, persistent` so they survive `software_reset` — which is
//! the whole point: the panic handler increments [`note_panic`] and
//! resets, and the next boot reads the streak to decide whether to come
//! up in Normal or Recovery mode.
//!
//! ## Layout
//!
//! ```text
//! offset  size  field
//! 0       4     magic          `u32` LE, [`MAGIC`]
//! 4       4     crash_streak   consecutive panics before a healthy window
//! 8       1     requested_mode 0=none, 1=recovery, 2=normal
//! 9       1     ssid_len
//! 10      1     psk_len
//! 11      1     reserved
//! 12      4     checksum       sum of all u32 words except this slot
//! 16      32    ssid
//! 48      64    psk           total 112 bytes
//! ```
//!
//! The buffer is a plain `[u8; N]` because `#[ram(persistent)]` only
//! accepts `Persistable` primitives and arrays, not structs. `persistent`
//! skips zero-init at boot, so magic + checksum are mandatory: a cold
//! boot's RTC RAM holds stale bytes and must read as "no state".

// Reaches the `static mut` buffer directly. The panic handler calls
// `note_panic` while every other CPU activity is suspended, and boot
// code is single-threaded before any task spawns. No async path touches
// it, so there is no observable aliasing.
#![allow(unsafe_code)]

/// Magic header marking a valid (initialized) boot-state buffer.
const MAGIC: u32 = 0x5A17_B007;

/// Byte offset of the magic header.
const OFF_MAGIC: usize = 0;
/// Byte offset of the consecutive-crash counter.
const OFF_STREAK: usize = 4;
/// Byte offset of the requested-mode byte.
const OFF_MODE: usize = 8;
/// Byte offset of the SSID length byte.
const OFF_SSID_LEN: usize = 9;
/// Byte offset of the PSK length byte.
const OFF_PSK_LEN: usize = 10;
/// Byte offset of the trailing checksum word.
const OFF_CHECKSUM: usize = 12;
/// Byte offset of the SSID bytes.
const OFF_SSID: usize = 16;
/// Byte offset of the PSK bytes.
const OFF_PSK: usize = 48;
/// Maximum SSID length stored (802.11 limit).
const SSID_CAP: usize = 32;
/// Maximum PSK length stored (WPA2 limit).
const PSK_CAP: usize = 64;
/// Total boot-state buffer size.
const STATE_SIZE: usize = OFF_PSK + PSK_CAP;

/// Requested boot mode for the *next* boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestedMode {
    /// Boot the full task set (default).
    Normal,
    /// Boot the minimal control plane only.
    Recovery,
}

/// RTC-backed state buffer, preserved across `software_reset`.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut BOOT_STATE: [u8; STATE_SIZE] = [0; STATE_SIZE];

/// Current boot mode for this run. Plain RAM (not persistent) — it is
/// decided once at boot and read by `GET /boot/mode`. `AtomicU8` avoids
/// any aliasing concerns with the HTTP task.
static CURRENT_MODE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Record the mode chosen at boot so the HTTP control plane can report it.
pub fn set_current_mode(recovery: bool) {
    CURRENT_MODE.store(u8::from(recovery), core::sync::atomic::Ordering::Relaxed);
}

/// True if the current boot came up in Recovery mode.
#[must_use]
pub fn is_recovery() -> bool {
    CURRENT_MODE.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// Read a little-endian u32 at `off`. Panics only on an out-of-range
/// offset, which is impossible with the module's fixed offsets.
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Write a little-endian u32 at `off`.
fn write_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Sum of every u32 word except the checksum slot. Wraparound is
/// intentional and infallible in a panic context.
fn checksum_of(buf: &[u8]) -> u32 {
    let mut sum = 0u32;
    for off in (0..STATE_SIZE).step_by(4) {
        if off == OFF_CHECKSUM {
            continue;
        }
        sum = sum.wrapping_add(read_u32(buf, off));
    }
    sum
}

/// True when magic + checksum both match, i.e. the buffer holds state
/// written by a prior boot rather than cold/stale RTC RAM.
fn valid(buf: &[u8]) -> bool {
    read_u32(buf, OFF_MAGIC) == MAGIC && read_u32(buf, OFF_CHECKSUM) == checksum_of(buf)
}

/// Seal a buffer: write magic + checksum. Called by every mutator.
fn seal(buf: &mut [u8]) {
    write_u32(buf, OFF_MAGIC, MAGIC);
    write_u32(buf, OFF_CHECKSUM, checksum_of(buf));
}

/// Number of consecutive panics without an intervening healthy window.
#[must_use]
pub fn crash_streak() -> u32 {
    unsafe {
        let buf = &*core::ptr::addr_of!(BOOT_STATE);
        if valid(buf) { read_u32(buf, OFF_STREAK) } else { 0 }
    }
}

/// Called from the panic handler *before* `software_reset`. Increments
/// the streak and seals the state. Allocation-free and infallible — a
/// panic handler must never panic again.
pub fn note_panic() {
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(BOOT_STATE);
        let streak = if valid(buf) {
            read_u32(buf, OFF_STREAK).saturating_add(1).min(255)
        } else {
            buf.fill(0);
            1
        };
        write_u32(buf, OFF_STREAK, streak);
        seal(buf);
    }
}

/// Called by the health task after the firmware has run stably for a
/// full window. Resets the streak so an isolated crash self-heals.
pub fn note_healthy() {
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(BOOT_STATE);
        if valid(buf) && read_u32(buf, OFF_STREAK) != 0 {
            write_u32(buf, OFF_STREAK, 0);
            seal(buf);
        }
    }
}

/// Set the mode override for the next boot. Persisted across the
/// `software_reset` that `POST /restart` triggers.
pub fn request(mode: RequestedMode) {
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(BOOT_STATE);
        if !valid(buf) {
            buf.fill(0);
        }
        buf[OFF_MODE] = match mode {
            RequestedMode::Normal => 2,
            RequestedMode::Recovery => 1,
        };
        seal(buf);
    }
}

/// Consume the pending mode override. Returns `None` after the first
/// read so a single request applies to exactly one boot.
#[must_use]
pub fn take_request() -> Option<RequestedMode> {
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(BOOT_STATE);
        if !valid(buf) {
            return None;
        }
        let mode = match buf[OFF_MODE] {
            1 => Some(RequestedMode::Recovery),
            2 => Some(RequestedMode::Normal),
            _ => None,
        };
        if mode.is_some() {
            buf[OFF_MODE] = 0;
            seal(buf);
        }
        mode
    }
}

/// Mirror Wi-Fi credentials from a successful SD config read into RTC RAM.
///
/// Recovery mode falls back to this when the SD card is unreadable —
/// without it, an SD fault means no SSID, hence no HTTP, hence a device
/// that cannot be reached to recover.
pub fn cache_wifi(ssid: &str, psk: &str) {
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(BOOT_STATE);
        if !valid(buf) {
            buf.fill(0);
        }
        buf[OFF_SSID..OFF_PSK].fill(0);
        buf[OFF_PSK..STATE_SIZE].fill(0);
        let ssid_bytes = ssid.as_bytes();
        let psk_bytes = psk.as_bytes();
        let ssid_n = ssid_bytes.len().min(SSID_CAP);
        let psk_n = psk_bytes.len().min(PSK_CAP);
        buf[OFF_SSID..OFF_SSID + ssid_n].copy_from_slice(&ssid_bytes[..ssid_n]);
        buf[OFF_PSK..OFF_PSK + psk_n].copy_from_slice(&psk_bytes[..psk_n]);
        // `ssid_n`/`psk_n` were clamped to the CAP constants above, both
        // of which fit in u8 — the `unwrap_or` is unreachable in practice.
        buf[OFF_SSID_LEN] = u8::try_from(ssid_n).unwrap_or(32);
        buf[OFF_PSK_LEN] = u8::try_from(psk_n).unwrap_or(64);
        seal(buf);
    }
}

/// Cached credentials, if a prior boot mirrored a non-empty SSID.
#[must_use]
pub fn cached_wifi() -> Option<(alloc::string::String, alloc::string::String)> {
    unsafe {
        let buf = &*core::ptr::addr_of!(BOOT_STATE);
        if !valid(buf) || buf[OFF_SSID_LEN] == 0 {
            return None;
        }
        let ssid_n = buf[OFF_SSID_LEN] as usize;
        let psk_n = buf[OFF_PSK_LEN] as usize;
        let ssid = core::str::from_utf8(&buf[OFF_SSID..OFF_SSID + ssid_n]).ok()?;
        let psk = core::str::from_utf8(&buf[OFF_PSK..OFF_PSK + psk_n]).ok()?;
        Some((
            alloc::string::String::from(ssid),
            alloc::string::String::from(psk),
        ))
    }
}

/// Clear every persisted field. Called when leaving Recovery mode for
/// Normal so a stale streak or override cannot re-trigger next boot.
pub fn clear_all() {
    unsafe {
        (*core::ptr::addr_of_mut!(BOOT_STATE)).fill(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> [u8; STATE_SIZE] {
        [0; STATE_SIZE]
    }

    #[test]
    fn empty_state_is_invalid() {
        assert!(!valid(&fresh()));
    }

    #[test]
    fn sealed_state_is_valid() {
        let mut buf = fresh();
        write_u32(&mut buf, OFF_STREAK, 3);
        seal(&mut buf);
        assert!(valid(&buf));
        assert_eq!(read_u32(&buf, OFF_STREAK), 3);
    }

    #[test]
    fn checksum_detects_bit_flip() {
        let mut buf = fresh();
        write_u32(&mut buf, OFF_STREAK, 7);
        seal(&mut buf);
        buf[OFF_SSID] = 0x41;
        assert!(!valid(&buf));
    }

    #[test]
    fn checksum_slot_itself_is_excluded() {
        let mut buf = fresh();
        seal(&mut buf);
        let expected = read_u32(&buf, OFF_CHECKSUM);
        write_u32(&mut buf, OFF_CHECKSUM, 0);
        assert_ne!(checksum_of(&buf), expected);
        write_u32(&mut buf, OFF_CHECKSUM, expected);
        assert!(valid(&buf));
    }

    #[test]
    fn request_round_trip() {
        let mut buf = fresh();
        buf[OFF_MODE] = 1;
        seal(&mut buf);
        assert_eq!(buf[OFF_MODE], 1);
        assert!(valid(&buf));
    }
}
