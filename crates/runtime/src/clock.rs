//! Injected wall clock and the store's `{unix_secs}.{nanos}Z` timestamp format.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Wall clock seam: production uses [`SystemClock`], tests drive a [`ManualClock`].
pub trait Clock: Send + Sync + std::fmt::Debug {
    fn now(&self) -> SystemTime;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Deterministic clock for hermetic tests.
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<SystemTime>,
}

impl ManualClock {
    pub fn at(now: SystemTime) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    /// Clock at `secs` after the Unix epoch.
    pub fn at_unix_secs(secs: u64) -> Self {
        Self::at(UNIX_EPOCH + Duration::from_secs(secs))
    }

    pub fn advance(&self, by: Duration) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Parsed store timestamp (`{unix_secs}.{nanos}Z`), ordered chronologically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StoreTimestamp {
    secs: u64,
    nanos: u32,
}

impl StoreTimestamp {
    pub fn parse(ts: &str) -> Option<Self> {
        let body = ts.trim().strip_suffix('Z')?;
        let (secs, nanos) = body.split_once('.')?;
        let secs = secs.parse().ok()?;
        let nanos: u32 = nanos.parse().ok()?;
        (nanos < 1_000_000_000).then_some(Self { secs, nanos })
    }

    pub fn from_system_time(time: SystemTime) -> Self {
        let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        Self {
            secs: since_epoch.as_secs(),
            nanos: since_epoch.subsec_nanos(),
        }
    }

    pub fn format(&self) -> String {
        format!("{}.{:09}Z", self.secs, self.nanos)
    }

    pub fn secs(&self) -> u64 {
        self.secs
    }

    pub fn to_system_time(self) -> SystemTime {
        UNIX_EPOCH + Duration::new(self.secs, self.nanos)
    }
}

/// Milliseconds since the Unix epoch (saturating), for integer-ordered schedule columns.
pub fn unix_millis(time: SystemTime) -> i64 {
    let millis = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}

/// UTC calendar date as `Wednesday, October 14, 2026`.
pub fn current_date_label(time: SystemTime) -> String {
    const WEEKDAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let days = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400;
    let (year, month, day) = civil_from_days(days);
    // The epoch (day 0) was a Thursday.
    let weekday = WEEKDAYS[(days % 7) as usize];
    let month_name = MONTHS[(month - 1) as usize];
    format!("{weekday}, {month_name} {day}, {year}")
}

/// System hint giving the agent today's date (see [`current_date_label`]).
pub fn current_date_system_content(time: SystemTime) -> String {
    format!("Current Date: {}", current_date_label(time))
}

/// Days since the Unix epoch → proleptic Gregorian `(year, month 1..=12, day 1..=31)`
/// (Howard Hinnant's `civil_from_days`, restricted to non-negative days).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_timestamp_round_trips() {
        let ts = StoreTimestamp::parse("1700000000.000000042Z").expect("parse");
        assert_eq!(ts.secs(), 1_700_000_000);
        assert_eq!(ts.format(), "1700000000.000000042Z");
        #[cfg(unix)]
        assert_eq!(StoreTimestamp::from_system_time(ts.to_system_time()), ts);

        let aligned = StoreTimestamp::parse("1700000000.000004200Z").expect("parse aligned");
        assert_eq!(
            StoreTimestamp::from_system_time(aligned.to_system_time()),
            aligned
        );
    }

    #[test]
    fn store_timestamp_rejects_malformed_input() {
        for bad in [
            "",
            "1700000000Z",
            "1700000000.5",
            "abc.1Z",
            "1.1000000000Z",
            "1.xZ",
        ] {
            assert!(StoreTimestamp::parse(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn store_timestamps_order_chronologically() {
        let a = StoreTimestamp::parse("10.999999999Z").expect("a");
        let b = StoreTimestamp::parse("11.000000000Z").expect("b");
        assert!(a < b);
    }

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::at_unix_secs(100);
        clock.advance(Duration::from_secs(5));
        assert_eq!(StoreTimestamp::from_system_time(clock.now()).secs(), 105);
    }

    #[test]
    fn current_date_label_formats_utc_weekday_and_long_month() {
        // 2026-10-14T23:59:59Z, a Wednesday.
        let time = UNIX_EPOCH + Duration::from_secs(1_792_022_399);
        assert_eq!(current_date_label(time), "Wednesday, October 14, 2026");
        assert_eq!(
            current_date_label(time + Duration::from_secs(1)),
            "Thursday, October 15, 2026"
        );
        assert_eq!(current_date_label(UNIX_EPOCH), "Thursday, January 1, 1970");
        // Leap day.
        assert_eq!(
            current_date_label(UNIX_EPOCH + Duration::from_secs(1_709_164_800)),
            "Thursday, February 29, 2024"
        );
    }

    #[test]
    fn current_date_system_content_prefixes_label() {
        let time = UNIX_EPOCH + Duration::from_secs(1_792_022_399);
        assert_eq!(
            current_date_system_content(time),
            "Current Date: Wednesday, October 14, 2026"
        );
    }

    #[test]
    fn unix_millis_counts_from_epoch() {
        assert_eq!(
            unix_millis(UNIX_EPOCH + Duration::from_millis(1_234)),
            1_234
        );
    }
}
