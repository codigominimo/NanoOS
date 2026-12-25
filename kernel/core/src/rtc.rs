//! CMOS real-time clock (RTC) on ports 0x70/0x71.
//!
//! The MC146818-compatible RTC stores seconds, minutes, hours, day of month,
//! month, year and (on QEMU and most modern PCs) a century byte at register
//! `0x32`.  Firmware may leave the chip in BCD or binary mode and in 12-hour
//! or 24-hour mode; register B tells us which.  We read the full set twice
//! around the update-in-progress flag so a rollover between individual
//! register reads cannot yield a torn timestamp.
//!
//! The wall clock is latched at boot and then advanced by the 64-bit monotonic
//! timer tick count.  Every second the timer attempts a non-blocking RTC
//! re-synchronisation: the difference between the RTC and the predicted clock
//! is folded into a monotonic offset that only ever increases, so a resync can
//! advance the wall clock but never move it backwards.  The subsecond part is
//! derived from the elapsed tick remainder and exposed in milliseconds.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::port::{inb, outb};
use crate::sync::SpinLock;

const CMOS_ADDRESS: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REG_SECONDS: u8 = 0x00;
const REG_MINUTES: u8 = 0x02;
const REG_HOURS: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_STATUS_A: u8 = 0x0A;
const REG_STATUS_B: u8 = 0x0B;
const REG_CENTURY: u8 = 0x32;

const STATUS_A_UIP: u8 = 0x80;
const STATUS_B_24_HOUR: u8 = 0x02;
const STATUS_B_BINARY: u8 = 0x04;

/// Seconds from 1970-01-01 to 2000-01-01 (the epoch used by the clock calls).
const EPOCH_2000_SECONDS: i64 = 946_684_800;
/// Attempt an RTC resynchronisation once per second at the 100 Hz tick rate.
const RESYNC_PERIOD_TICKS: u64 = 100;

/// Serialises access to the CMOS index/data ports between task context and
/// the timer's periodic resync.  Holding it disables interrupts.
static CMOS_LOCK: SpinLock<()> = SpinLock::new(());

/// Wall-clock timestamp as reported by the CMOS RTC (local/firmware time).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    pub fn is_valid(&self) -> bool {
        (2000..=2199).contains(&self.year)
            && (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }
}

unsafe fn read_register(register: u8) -> u8 {
    // Bit 7 of the index port masks NMI; set it so the index is unambiguous.
    outb(CMOS_ADDRESS, 0x80 | register);
    inb(CMOS_DATA)
}

fn bcd_to_binary(value: u8) -> u8 {
    (value & 0x0F) + ((value >> 4) * 10)
}

unsafe fn wait_not_updating() -> bool {
    for _ in 0..1_000_000 {
        if read_register(REG_STATUS_A) & STATUS_A_UIP == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn read_raw() -> [u8; 7] {
    [
        read_register(REG_SECONDS),
        read_register(REG_MINUTES),
        read_register(REG_HOURS),
        read_register(REG_DAY),
        read_register(REG_MONTH),
        read_register(REG_YEAR),
        read_register(REG_CENTURY),
    ]
}

fn decode(raw: [u8; 7], status_b: u8) -> Option<DateTime> {
    let binary = status_b & STATUS_B_BINARY != 0;
    let convert = |value: u8| {
        if binary {
            value
        } else {
            bcd_to_binary(value)
        }
    };

    let second = convert(raw[0] & 0x7F);
    let minute = convert(raw[1] & 0x7F);
    let hours_byte = raw[2];
    let hours_low = hours_byte & 0x7F;
    let mut hour = if status_b & STATUS_B_24_HOUR != 0 {
        convert(hours_low)
    } else {
        let pm = hours_byte & 0x80 != 0;
        let base = convert(hours_low & 0x1F) % 12;
        if pm {
            base + 12
        } else {
            base
        }
    };
    if hour == 24 {
        hour = 0;
    }
    let day = convert(raw[3] & 0x3F);
    let month = convert(raw[4] & 0x1F);
    let year2 = convert(raw[5]);
    let century_raw = raw[6];
    let century: u32 = if century_raw == 0 || century_raw == 0xFF {
        // No century byte: modern machines are in the 2000s.
        20
    } else {
        convert(century_raw) as u32
    };
    let year = century * 100 + year2 as u32;

    let value = DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    };
    if value.is_valid() {
        Some(value)
    } else {
        None
    }
}

/// Read the current RTC wall-clock time, retrying if an update starts between
/// the two passes.
pub fn now() -> Option<DateTime> {
    let _guard = CMOS_LOCK.lock();
    for _ in 0..4 {
        let status_b = unsafe { read_register(REG_STATUS_B) };
        if !unsafe { wait_not_updating() } {
            continue;
        }
        let first = unsafe { read_raw() };
        if !unsafe { wait_not_updating() } {
            continue;
        }
        let second = unsafe { read_raw() };
        if first == second {
            if let Some(value) = decode(second, status_b) {
                return Some(value);
            }
        }
    }
    None
}

/// One bounded, non-blocking RTC read for the timer resync.  Returns `None`
/// during the update-in-progress window or when the two reads disagree instead
/// of spinning inside interrupt context.
pub fn try_now() -> Option<DateTime> {
    let _guard = CMOS_LOCK.lock();
    unsafe {
        let status_b = read_register(REG_STATUS_B);
        if read_register(REG_STATUS_A) & STATUS_A_UIP != 0 {
            return None;
        }
        let first = read_raw();
        if read_register(REG_STATUS_A) & STATUS_A_UIP != 0 {
            return None;
        }
        let second = read_raw();
        if first == second {
            decode(second, status_b)
        } else {
            None
        }
    }
}

/// Wall clock latched once during boot, plus the timer tick at that instant.
static BOOT_TIME: SpinLock<Option<DateTime>> = SpinLock::new(None);
static BOOT_TICKS: AtomicU32 = AtomicU32::new(0);
static BOOT_LATCHED: AtomicBool = AtomicBool::new(false);

/// Monotonic wall-clock correlation state.
struct WallState {
    latched: bool,
    /// RTC seconds since 2000-01-01 at boot.
    boot_seconds: i64,
    /// 64-bit monotonic tick count at boot.
    boot_ticks: u64,
    /// Non-negative offset accumulated by periodic RTC resyncs; never shrinks,
    /// so the wall clock never jumps backwards.
    offset_seconds: i64,
    /// Tick of the last successful resync (or boot).
    last_resync_tick: u64,
    /// RTC epoch seconds observed by the last resync.
    last_rtc_seconds: i64,
    resyncs: u32,
    offset_increases: u32,
    behind_reads: u32,
    busy_skips: u32,
}

impl WallState {
    const fn empty() -> Self {
        Self {
            latched: false,
            boot_seconds: 0,
            boot_ticks: 0,
            offset_seconds: 0,
            last_resync_tick: 0,
            last_rtc_seconds: 0,
            resyncs: 0,
            offset_increases: 0,
            behind_reads: 0,
            busy_skips: 0,
        }
    }
}

static WALL: SpinLock<WallState> = SpinLock::new(WallState::empty());

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 {
        (month - 3) as i64
    } else {
        (month + 9) as i64
    };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u32, day as u32)
}

fn to_seconds(time: DateTime) -> i64 {
    days_from_civil(time.year as i64, time.month as u32, time.day as u32) * 86_400
        + time.hour as i64 * 3_600
        + time.minute as i64 * 60
        + time.second as i64
}

fn to_epoch_seconds(time: DateTime) -> i64 {
    to_seconds(time) - EPOCH_2000_SECONDS
}

fn from_epoch_seconds(seconds: i64) -> Option<DateTime> {
    let days = (seconds + EPOCH_2000_SECONDS).div_euclid(86_400);
    let rest = (seconds + EPOCH_2000_SECONDS).rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if year < 0 || year > u32::MAX as i64 {
        return None;
    }
    let value = DateTime {
        year: year as u32,
        month: month as u8,
        day: day as u8,
        hour: (rest / 3_600) as u8,
        minute: ((rest % 3_600) / 60) as u8,
        second: (rest % 60) as u8,
    };
    if value.is_valid() {
        Some(value)
    } else {
        None
    }
}

/// Wall seconds + subsecond milliseconds at `ticks` for a latched state.
fn wall_parts_locked(state: &WallState, ticks: u64) -> (i64, u32) {
    let hz = crate::interrupts::frequency_hz().max(1) as u64;
    let elapsed = ticks.wrapping_sub(state.boot_ticks);
    let seconds = state.boot_seconds + (elapsed / hz) as i64 + state.offset_seconds;
    let remainder = elapsed % hz;
    let millis = ((remainder * 1000) / hz) as u32;
    (seconds, millis)
}

/// Latch the CMOS wall clock at boot together with the monotonic tick count.
///
/// Called once by each kernel after the interrupt controller is initialised.
/// The latched timestamp plus elapsed PIT/APIC ticks gives a monotonic wall
/// clock for the rest of the session; [`now`] remains available for a direct
/// RTC read and periodic resyncs refine the offset.
pub fn init() {
    match now() {
        Some(time) => {
            let ticks = crate::interrupts::ticks64();
            let seconds = to_epoch_seconds(time);
            *BOOT_TIME.lock() = Some(time);
            BOOT_TICKS.store(crate::interrupts::ticks(), Ordering::Relaxed);
            BOOT_LATCHED.store(true, Ordering::Release);
            let mut wall = WALL.lock();
            *wall = WallState {
                latched: true,
                boot_seconds: seconds,
                boot_ticks: ticks,
                offset_seconds: 0,
                last_resync_tick: ticks,
                last_rtc_seconds: seconds,
                resyncs: 0,
                offset_increases: 0,
                behind_reads: 0,
                busy_skips: 0,
            };
        }
        None => {
            *BOOT_TIME.lock() = None;
            BOOT_LATCHED.store(false, Ordering::Release);
            *WALL.lock() = WallState::empty();
        }
    }
}

/// Wall clock latched at boot, or `None` when `init` could not read the RTC.
pub fn boot_time() -> Option<DateTime> {
    *BOOT_TIME.lock()
}

pub fn boot_ticks() -> u32 {
    BOOT_TICKS.load(Ordering::Relaxed)
}

pub fn is_latched() -> bool {
    BOOT_LATCHED.load(Ordering::Acquire)
}

fn apply_resync(time: DateTime, ticks: u64) -> bool {
    let rtc_seconds = to_epoch_seconds(time);
    let hz = crate::interrupts::frequency_hz().max(1) as u64;
    let mut wall = WALL.lock();
    if !wall.latched {
        return false;
    }
    let elapsed = ticks.wrapping_sub(wall.boot_ticks);
    let elapsed_seconds = (elapsed / hz) as i64;
    let needed_offset = rtc_seconds - wall.boot_seconds - elapsed_seconds;
    wall.resyncs = wall.resyncs.wrapping_add(1);
    wall.last_rtc_seconds = rtc_seconds;
    wall.last_resync_tick = ticks;
    if needed_offset > wall.offset_seconds {
        wall.offset_seconds = needed_offset;
        wall.offset_increases = wall.offset_increases.wrapping_add(1);
    } else if needed_offset < wall.offset_seconds {
        wall.behind_reads = wall.behind_reads.wrapping_add(1);
    }
    true
}

/// Perform a blocking RTC resync immediately (used by the self-test).
pub fn resync_now() -> bool {
    match now() {
        Some(time) => {
            let ticks = crate::interrupts::ticks64();
            apply_resync(time, ticks)
        }
        None => {
            let mut wall = WALL.lock();
            wall.busy_skips = wall.busy_skips.wrapping_add(1);
            false
        }
    }
}

/// Called from the timer interrupt every tick.  Once per second it attempts a
/// bounded non-blocking RTC read and folds the difference into the monotonic
/// wall-clock offset.  A read during the RTC update window is retried on the
/// next tick and counted as a busy skip.
pub fn on_tick() {
    let ticks = crate::interrupts::ticks64();
    let due = {
        let wall = WALL.lock();
        wall.latched && ticks.wrapping_sub(wall.last_resync_tick) >= RESYNC_PERIOD_TICKS
    };
    if !due {
        return;
    }
    match try_now() {
        Some(time) => {
            let _ = apply_resync(time, ticks);
        }
        None => {
            let mut wall = WALL.lock();
            wall.busy_skips = wall.busy_skips.wrapping_add(1);
        }
    }
}

/// Current wall clock as (seconds since 2000-01-01, subsecond milliseconds).
pub fn wall_parts() -> Option<(i64, u32)> {
    let wall = WALL.lock();
    if !wall.latched {
        return None;
    }
    let ticks = crate::interrupts::ticks64();
    Some(wall_parts_locked(&wall, ticks))
}

/// Boot wall clock advanced by the elapsed timer ticks, monotonic resync
/// offset and current tick remainder, independent of direct RTC reads.
pub fn correlated_now() -> Option<DateTime> {
    let (seconds, _) = wall_parts()?;
    from_epoch_seconds(seconds)
}

/// Correlated wall clock as whole seconds since 2000-01-01 00:00:00.
///
/// This is the value returned by system call 11 (`clock`); it stays monotonic
/// during a boot because it is derived from the boot latch plus timer ticks
/// and the non-decreasing resync offset.
pub fn correlated_seconds() -> Option<i64> {
    wall_parts().map(|(seconds, _)| seconds)
}

/// Correlated wall clock as milliseconds since 2000-01-01 00:00:00.
///
/// This is the value returned by system call 12 (`clock_ms`); the subsecond
/// part has the timer tick resolution (10 ms at 100 Hz).
pub fn correlated_millis() -> Option<i64> {
    wall_parts().map(|(seconds, millis)| seconds * 1000 + millis as i64)
}

/// Snapshot of resync and wall-clock counters for diagnostics.
#[derive(Clone, Copy)]
pub struct WallStats {
    pub resyncs: u32,
    pub offset_increases: u32,
    pub behind_reads: u32,
    pub busy_skips: u32,
    pub offset_seconds: i64,
    pub seconds: i64,
    pub millis: u32,
    pub monotonic_ticks: u64,
}

pub fn wall_stats() -> WallStats {
    let wall = WALL.lock();
    let ticks = crate::interrupts::ticks64();
    let (seconds, millis) = wall_parts_locked(&wall, ticks);
    WallStats {
        resyncs: wall.resyncs,
        offset_increases: wall.offset_increases,
        behind_reads: wall.behind_reads,
        busy_skips: wall.busy_skips,
        offset_seconds: wall.offset_seconds,
        seconds,
        millis,
        monotonic_ticks: ticks,
    }
}

pub fn print_status() {
    match boot_time() {
        Some(time) => crate::println!(
            "  Boot wall   : {:04}-{:02}-{:02} {:02}:{:02}:{:02} (latched in CMOS RTC at tick {})",
            time.year,
            time.month,
            time.day,
            time.hour,
            time.minute,
            time.second,
            boot_ticks()
        ),
        None => crate::println!("  Boot wall   : unavailable (RTC not latched at boot)"),
    }
    match correlated_now() {
        Some(time) => crate::println!(
            "  Correlated  : {:04}-{:02}-{:02} {:02}:{:02}:{:02} (boot latch + elapsed timer ticks + monotonic offset)",
            time.year,
            time.month,
            time.day,
            time.hour,
            time.minute,
            time.second
        ),
        None => crate::println!("  Correlated  : unavailable"),
    }
    match now() {
        Some(time) => crate::println!(
            "  Wall clock  : {:04}-{:02}-{:02} {:02}:{:02}:{:02} (CMOS RTC, ports 0x70/0x71)",
            time.year,
            time.month,
            time.day,
            time.hour,
            time.minute,
            time.second
        ),
        None => crate::println!("  Wall clock  : unavailable (CMOS RTC returned invalid fields)"),
    }
    let stats = wall_stats();
    if let Some(seconds) = correlated_seconds() {
        crate::println!(
            "  Epoch       : {} s since 2000-01-01 (clock syscall 11)",
            seconds
        );
    } else {
        crate::println!("  Epoch       : unavailable");
    }
    if let Some(millis) = correlated_millis() {
        crate::println!(
            "  Wall time   : {:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} (monotonic offset +{} s, 64-bit ticks {})",
            correlated_now().map_or(0, |t| t.year),
            correlated_now().map_or(0, |t| t.month),
            correlated_now().map_or(0, |t| t.day),
            correlated_now().map_or(0, |t| t.hour),
            correlated_now().map_or(0, |t| t.minute),
            correlated_now().map_or(0, |t| t.second),
            stats.millis,
            stats.offset_seconds,
            stats.monotonic_ticks
        );
        crate::println!(
            "  Subsecond   : {} ms since 2000-01-01 (clock_ms syscall 12)",
            millis
        );
    } else {
        crate::println!("  Wall time   : unavailable");
        crate::println!("  Subsecond   : unavailable");
    }
    crate::println!(
        "  Resync      : {} RTC reads, {} offset increases, {} lagging reads, {} busy skips",
        stats.resyncs,
        stats.offset_increases,
        stats.behind_reads,
        stats.busy_skips
    );
    crate::println!(
        "  Monotonic   : {} ticks, 64-bit counter at {} Hz",
        stats.monotonic_ticks,
        crate::interrupts::frequency_hz()
    );
}

/// Self-test: the RTC must decode to a valid calendar timestamp, the boot
/// latch must have been taken, the correlated clock must be monotonic, a
/// synchronous RTC resync must be recorded, and the subsecond/64-bit clocks
/// must stay consistent.
pub fn run_selftest() -> bool {
    let reading = now();
    let valid = reading.map_or(false, |time| time.is_valid());
    let boot = boot_time();
    let correlated = correlated_now();
    let latched = is_latched() && boot.is_some() && correlated.is_some();
    let monotonic = match (boot, correlated) {
        (Some(start), Some(current)) => to_seconds(current) >= to_seconds(start),
        _ => false,
    };
    let resyncs_before = wall_stats().resyncs;
    let resynced = resync_now();
    let stats = wall_stats();
    let resync_ok = resynced && stats.resyncs > resyncs_before;
    let total_millis = stats.seconds * 1000 + stats.millis as i64;
    let subsecond_ok = total_millis >= 0 && stats.millis < 1000 && correlated_millis().is_some();
    let monotonic64_ok = stats.monotonic_ticks > 0;
    let passed =
        valid && latched && monotonic && resync_ok && subsecond_ok && monotonic64_ok;
    match reading {
        Some(time) => crate::println!(
            "  [14/27] wall clock          : {} ({:04}-{:02}-{:02} {:02}:{:02}:{:02} CMOS RTC, boot latch {}, resync {}, subsecond {} ms, 64-bit tick {})",
            if passed { "PASS" } else { "FAIL" },
            time.year,
            time.month,
            time.day,
            time.hour,
            time.minute,
            time.second,
            if latched && monotonic { "correlated" } else { "missing" },
            if resync_ok { "ok" } else { "error" },
            stats.millis,
            stats.monotonic_ticks
        ),
        None => crate::println!("  [14/27] wall clock          : FAIL (no stable RTC reading)"),
    }
    passed
}
