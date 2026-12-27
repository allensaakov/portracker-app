use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc, Weekday};
use chrono_tz::America::New_York;

pub fn is_weekend(date: NaiveDate) -> bool {
    return matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

/// US equity hours: Monday to Friday, 9:30 to 16:00 New York time (DST handled by the tz
/// database). Exchange holidays are not modelled: on a holiday the quotes just come back
/// unchanged, which is harmless.
pub fn is_market_open(now: DateTime<Utc>) -> bool {
    let et = now.with_timezone(&New_York);
    if is_weekend(et.date_naive()) {
        return false;
    }
    let open = NaiveTime::from_hms_opt(9, 30, 0).expect("valid time");
    let close = NaiveTime::from_hms_opt(16, 0, 0).expect("valid time");
    return et.time() >= open && et.time() < close;
}

/// The New York date to run an end-of-day job for, once it is 16:15 or later and the job
/// has not run for that date yet.
pub fn daily_due(now: DateTime<Utc>, last_done: Option<NaiveDate>) -> Option<NaiveDate> {
    let et = now.with_timezone(&New_York);
    let after_close = et.time() >= NaiveTime::from_hms_opt(16, 15, 0).expect("valid time");
    let today = et.date_naive();
    (after_close && last_done != Some(today)).then_some(today)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn open_and_close_in_winter() {
        // Monday 2026-12-21, EST (UTC-5): 9:30 ET is 14:30 UTC.
        assert!(!is_market_open(utc(2026, 12, 21, 14, 29)));
        assert!(is_market_open(utc(2026, 12, 21, 14, 30)));
        assert!(is_market_open(utc(2026, 12, 21, 20, 59)));
        assert!(!is_market_open(utc(2026, 12, 21, 21, 0)));
    }

    #[test]
    fn open_and_close_in_summer() {
        // Monday 2026-07-20, EDT (UTC-4): 9:30 ET is 13:30 UTC.
        assert!(!is_market_open(utc(2026, 7, 20, 13, 29)));
        assert!(is_market_open(utc(2026, 7, 20, 13, 30)));
        assert!(!is_market_open(utc(2026, 7, 20, 20, 0)));
    }

    #[test]
    fn closed_on_weekends() {
        assert!(!is_market_open(utc(2026, 12, 19, 16, 0))); // Saturday
        assert!(!is_market_open(utc(2026, 12, 20, 16, 0))); // Sunday
    }

    #[test]
    fn daily_job_runs_once_after_the_close() {
        let monday = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        // 16:14 ET = 21:14 UTC: not yet. 16:15 ET = 21:15 UTC: due.
        assert_eq!(daily_due(utc(2026, 12, 21, 21, 14), None), None);
        assert_eq!(daily_due(utc(2026, 12, 21, 21, 15), None), Some(monday));
        // Already done today: not due again.
        assert_eq!(daily_due(utc(2026, 12, 21, 23, 0), Some(monday)), None);
        // The next day after the close it is due again.
        assert_eq!(
            daily_due(utc(2026, 12, 22, 21, 30), Some(monday)),
            Some(monday.succ_opt().unwrap())
        );
    }
}

