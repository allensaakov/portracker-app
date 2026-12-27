//! Step 4. Pure functions, no database: flow-adjusted daily returns and the withdrawal
//! lag matching, ported from the Python debugging session and tested against its numbers.
//!
//! Terms: a *flow* is cash that crossed the account boundary (+ in, - out), dated by when
//! it posted. A *day value* is the account's last snapshot of a market (New York) day.

use std::{collections::BTreeMap, str::FromStr};

use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use rust_decimal::Decimal;

/// A withdrawal can leave the balance up to this many days before Plaid reports it
/// (observed: a $16,500 transfer vanished on 10-19 and posted on 10-21).
pub const LAG_DAYS: i64 = 5;

/// Only outflows at least this fraction of the portfolio get the lag search. Smaller
/// flows are within normal market noise, so matching them to a day would be guesswork.
fn lag_min_flow() -> Decimal {
    Decimal::new(3, 2) // 0.03
}

/// A lag-matched day must be within this fraction of the flow amount, otherwise we keep
/// the posted date (the balance probably has not moved yet).
fn match_tolerance() -> Decimal {
    Decimal::new(5, 1) // 0.5
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Daily,
    Monthly,
    Ytd,
}

impl FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "daily" => Ok(Mode::Daily),
            "monthly" => Ok(Mode::Monthly),
            "ytd" => Ok(Mode::Ytd),
            other => Err(format!("unknown mode '{other}', expected daily, monthly or ytd")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayValue {
    pub date: NaiveDate,
    pub ts: DateTime<Utc>,
    pub value: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Flow {
    pub date: NaiveDate,
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnPoint {
    pub ts: DateTime<Utc>,
    pub date: NaiveDate,
    /// Cumulative time-weighted return since the first day, in percent.
    pub cum_pct: Decimal,
    /// Portfolio value with all external flows stripped out.
    pub adjusted_value: Decimal,
}

/// The market (New York) calendar day a timestamp belongs to.
pub fn market_day(ts: DateTime<Utc>) -> NaiveDate {
    ts.with_timezone(&New_York).date_naive()
}

fn et_midnight_utc(d: NaiveDate) -> DateTime<Utc> {
    let midnight = d.and_hms_opt(0, 0, 0).expect("valid time");
    New_York
        .from_local_datetime(&midnight)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&midnight))
}

/// Start of the chart window, as a UTC instant.
pub fn window_start(mode: Mode, now: DateTime<Utc>) -> DateTime<Utc> {
    let today = market_day(now);
    let start = match mode {
        Mode::Daily => today,
        Mode::Monthly => today - Duration::days(30),
        Mode::Ytd => NaiveDate::from_ymd_opt(today.year(), 1, 1).expect("valid date"),
    };
    et_midnight_utc(start)
}

/// Keeps the last snapshot of each market day, oldest first.
pub fn downsample_daily(snaps: &[(DateTime<Utc>, Decimal)]) -> Vec<DayValue> {
    let mut by_day: BTreeMap<NaiveDate, (DateTime<Utc>, Decimal)> = BTreeMap::new();
    for &(ts, value) in snaps {
        by_day
            .entry(market_day(ts))
            .and_modify(|e| {
                if ts > e.0 {
                    *e = (ts, value);
                }
            })
            .or_insert((ts, value));
    }
    by_day
        .into_iter()
        .map(|(date, (ts, value))| DayValue { date, ts, value })
        .collect()
}

/// Places each flow on the trading day where it moved the balance.
///
/// - Flows dated on or before the first day belong to the opening balance and are ignored.
/// - Default: the first trading day on or after the posting date (weekends roll forward).
/// - Large outflows are searched backwards (see `LAG_DAYS`) for the day whose raw dollar
///   change best matches the amount, if that match is close enough.
/// - A flow posted after the last snapshot is only placed if a recent day matches it.
pub fn assign_flows(flows: &[Flow], days: &[DayValue]) -> BTreeMap<NaiveDate, Decimal> {
    let mut out: BTreeMap<NaiveDate, Decimal> = BTreeMap::new();
    let Some(first) = days.first() else {
        return out;
    };

    for flow in flows {
        if flow.date <= first.date {
            continue;
        }
        let posted_idx = days.iter().position(|d| d.date >= flow.date);
        let search_end = posted_idx.unwrap_or(days.len() - 1);
        let mut target = posted_idx;

        let prior = days[search_end.saturating_sub(1)].value;
        if flow.amount < Decimal::ZERO
            && prior > Decimal::ZERO
            && flow.amount.abs() >= lag_min_flow() * prior
        {
            let earliest = flow.date - Duration::days(LAG_DAYS);
            let best = (1..=search_end)
                .filter(|&i| days[i].date >= earliest)
                .min_by_key(|&i| ((days[i].value - days[i - 1].value) - flow.amount).abs());
            if let Some(i) = best {
                let step = days[i].value - days[i - 1].value;
                if (step - flow.amount).abs() <= match_tolerance() * flow.amount.abs() {
                    target = Some(i);
                } else if posted_idx.is_none() {
                    target = None;
                }
            }
        }

        if let Some(i) = target {
            *out.entry(days[i].date).or_insert(Decimal::ZERO) += flow.amount;
        }
    }
    out
}

/// Modified Dietz daily returns chained into a cumulative time-weighted return.
///
/// For each day: r = (V_end - V_prev - flow) / (V_prev + flow/2), cumulative *= (1 + r).
/// `adjusted_value` is the value with every flow so far removed, so differences between
/// adjusted values are pure investment gain.
pub fn flow_adjusted_series(
    days: &[DayValue],
    flows: &BTreeMap<NaiveDate, Decimal>,
) -> Vec<ReturnPoint> {
    let hundred = Decimal::from(100);
    let two = Decimal::from(2);

    let mut out = Vec::with_capacity(days.len());
    let mut cum = Decimal::ONE;
    let mut offset = Decimal::ZERO;
    let mut prev: Option<Decimal> = None;

    for day in days {
        match prev {
            None => out.push(ReturnPoint {
                ts: day.ts,
                date: day.date,
                cum_pct: Decimal::ZERO,
                adjusted_value: day.value,
            }),
            Some(prev_value) => {
                let flow = flows.get(&day.date).copied().unwrap_or(Decimal::ZERO);
                let denom = prev_value + flow / two;
                if denom > Decimal::ZERO {
                    cum *= Decimal::ONE + (day.value - prev_value - flow) / denom;
                }
                offset += flow;
                out.push(ReturnPoint {
                    ts: day.ts,
                    date: day.date,
                    cum_pct: (cum - Decimal::ONE) * hundred,
                    adjusted_value: day.value - offset,
                });
            }
        }
        prev = Some(day.value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn day(date: &str, value: Decimal) -> DayValue {
        let date = d(date);
        // 20:00 UTC is mid-afternoon New York, safely inside the same market day.
        let ts = Utc.from_utc_datetime(&date.and_hms_opt(20, 0, 0).unwrap());
        DayValue { date, ts, value }
    }

    fn flow(date: &str, amount: Decimal) -> Flow {
        Flow { date: d(date), amount }
    }

    /// The balance series from the debugging session (liquid fund, October).
    fn october() -> Vec<DayValue> {
        vec![
            day("2026-10-14", dec!(64113.37)),
            day("2026-10-15", dec!(64252.07)),
            day("2026-10-16", dec!(63492.56)),
            day("2026-10-19", dec!(43860.48)),
            day("2026-10-20", dec!(43830.15)),
            day("2026-10-21", dec!(43800.00)),
        ]
    }

    #[test]
    fn no_flows_chains_plain_returns() {
        let days = vec![
            day("2026-01-05", dec!(100)),
            day("2026-01-06", dec!(110)),
            day("2026-01-07", dec!(99)),
        ];
        let series = flow_adjusted_series(&days, &BTreeMap::new());
        assert_eq!(series[0].cum_pct, dec!(0));
        assert_eq!(series[1].cum_pct, dec!(10));
        // 100 -> 99 overall is -1%, whatever path it took.
        assert_eq!(series[2].cum_pct, dec!(-1));
        assert_eq!(series[2].adjusted_value, dec!(99));
    }

    #[test]
    fn withdrawal_posted_after_the_drop_lands_on_the_drop_day() {
        // $16,500 left on 10-19 but Plaid dated the withdrawal 10-21.
        let flows = assign_flows(&vec![flow("2026-10-21", dec!(-16500))], &october());
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[&d("2026-10-19")], dec!(-16500));
    }

    #[test]
    fn residual_after_the_withdrawal_matches_the_thread() {
        let days = october();
        let flows = assign_flows(&vec![flow("2026-10-21", dec!(-16500))], &days);
        let series = flow_adjusted_series(&days, &flows);

        let p16 = series.iter().find(|p| p.date == d("2026-10-16")).unwrap();
        let p19 = series.iter().find(|p| p.date == d("2026-10-19")).unwrap();

        // Day return = (43860.48 - 63492.56 + 16500) / (63492.56 - 8250) = -5.67%
        let day_return =
            (Decimal::ONE + p19.cum_pct / dec!(100)) / (Decimal::ONE + p16.cum_pct / dec!(100))
                - Decimal::ONE;
        assert!(day_return > dec!(-0.0568) && day_return < dec!(-0.0566), "got {day_return}");

        // The flow is stripped from the value, so the gain line has no cliff.
        assert_eq!(p19.adjusted_value, dec!(60360.48));
        let last = series.last().unwrap();
        assert_eq!(last.adjusted_value, dec!(60300.00));
    }

    #[test]
    fn without_matching_the_chart_would_show_a_fake_crash() {
        // Document why matching matters: ignore the flow and the day looks like -30.9%.
        let series = flow_adjusted_series(&october(), &BTreeMap::new());
        let p19 = series.iter().find(|p| p.date == d("2026-10-19")).unwrap();
        assert!(p19.cum_pct < dec!(-30));
    }

    #[test]
    fn small_contribution_uses_posted_date_and_weekends_roll_forward() {
        let days = vec![
            day("2026-10-22", dec!(23000)),
            day("2026-10-23", dec!(23100)),
            day("2026-10-26", dec!(23700)),
        ];
        // Posted Saturday 10-24 -> first trading day on/after is Monday 10-26.
        let flows = assign_flows(&[flow("2026-10-24", dec!(625))], &days);
        assert_eq!(flows[&d("2026-10-26")], dec!(625));
    }

    #[test]
    fn inflows_never_get_the_lag_search() {
        // A big deposit that happens to resemble an earlier day's jump stays on its posted date.
        let days = vec![
            day("2026-03-02", dec!(10000)),
            day("2026-03-03", dec!(15000)),
            day("2026-03-04", dec!(15050)),
            day("2026-03-05", dec!(15100)),
        ];
        let flows = assign_flows(&[flow("2026-03-05", dec!(5000))], &days);
        assert_eq!(flows[&d("2026-03-05")], dec!(5000));
        assert!(!flows.contains_key(&d("2026-03-03")));
    }

    #[test]
    fn unmatched_large_outflow_keeps_posted_date() {
        let days = vec![
            day("2026-11-17", dec!(43000)),
            day("2026-11-18", dec!(43100)),
            day("2026-11-19", dec!(43050)),
            day("2026-11-20", dec!(41000)),
        ];
        // Nothing near -2,000 in the lag window except the posted day itself.
        let flows = assign_flows(&[flow("2026-11-20", dec!(-2000))], &days);
        assert_eq!(flows[&d("2026-11-20")], dec!(-2000));
    }

    #[test]
    fn outflow_posted_after_last_snapshot_is_skipped_when_nothing_matches() {
        let days = vec![
            day("2026-11-10", dec!(43000)),
            day("2026-11-11", dec!(43100)),
            day("2026-11-12", dec!(43050)),
        ];
        let flows = assign_flows(&[flow("2026-11-20", dec!(-2000))], &days);
        assert!(flows.is_empty());
    }

    #[test]
    fn outflow_posted_after_last_snapshot_matches_a_recent_drop() {
        let days = vec![
            day("2026-11-10", dec!(43000)),
            day("2026-11-11", dec!(41050)), // -1,950 ~ the -2,000 transfer
            day("2026-11-12", dec!(41100)),
        ];
        let flows = assign_flows(&[flow("2026-11-14", dec!(-2000))], &days);
        assert_eq!(flows[&d("2026-11-11")], dec!(-2000));
    }

    #[test]
    fn flows_on_or_before_the_first_day_are_ignored() {
        let days = vec![day("2026-10-14", dec!(100)), day("2026-10-15", dec!(101))];
        let flows = assign_flows(&[flow("2026-10-14", dec!(50)), flow("2026-10-01", dec!(50))], &days);
        assert!(flows.is_empty());
    }

    #[test]
    fn flows_on_the_same_day_are_summed() {
        let days = vec![day("2026-10-14", dec!(1000)), day("2026-10-15", dec!(1300))];
        let flows = assign_flows(&[flow("2026-10-15", dec!(200)), flow("2026-10-15", dec!(100))], &days);
        assert_eq!(flows[&d("2026-10-15")], dec!(300));
    }

    #[test]
    fn deposit_with_flat_market_is_zero_return() {
        let days = vec![day("2026-10-14", dec!(1000)), day("2026-10-15", dec!(1500))];
        let flows = BTreeMap::from([(d("2026-10-15"), dec!(500))]);
        let series = flow_adjusted_series(&days, &flows);
        assert_eq!(series[1].cum_pct, dec!(0));
        assert_eq!(series[1].adjusted_value, dec!(1000));
    }

    #[test]
    fn market_day_uses_new_york_across_dst() {
        // 21:30 EDT on Oct 19 is already Oct 20 in UTC.
        let ts = Utc.with_ymd_and_hms(2026, 10, 20, 1, 30, 0).unwrap();
        assert_eq!(market_day(ts), d("2026-10-19"));
        // Clocks fall back on Nov 1 2026; 23:30 EST Nov 1 is 04:30 UTC Nov 2.
        let ts = Utc.with_ymd_and_hms(2026, 11, 2, 4, 30, 0).unwrap();
        assert_eq!(market_day(ts), d("2026-11-01"));
    }

    #[test]
    fn downsample_keeps_last_snapshot_per_market_day() {
        let at = |h| Utc.with_ymd_and_hms(2026, 10, 19, h, 0, 0).unwrap();
        let snaps = vec![
            (at(15), dec!(1)),
            (at(19), dec!(3)),
            (at(17), dec!(2)),
            (Utc.with_ymd_and_hms(2026, 10, 20, 15, 0, 0).unwrap(), dec!(9)),
        ];
        let days = downsample_daily(&snaps);
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].value, dec!(3));
        assert_eq!(days[1].value, dec!(9));
    }

    #[test]
    fn window_starts_are_new_york_midnights() {
        let now = Utc.with_ymd_and_hms(2026, 12, 21, 15, 0, 0).unwrap();
        assert_eq!(
            window_start(Mode::Daily, now),
            Utc.with_ymd_and_hms(2026, 12, 21, 5, 0, 0).unwrap()
        );
        assert_eq!(
            window_start(Mode::Ytd, now),
            Utc.with_ymd_and_hms(2026, 1, 1, 5, 0, 0).unwrap()
        );
        // 30 days before Dec 21 is Nov 21 (EST).
        assert_eq!(
            window_start(Mode::Monthly, now),
            Utc.with_ymd_and_hms(2026, 11, 21, 5, 0, 0).unwrap()
        );
    }

    #[test]
    fn mode_parsing() {
        assert_eq!("ytd".parse::<Mode>().unwrap(), Mode::Ytd);
        assert!("weekly".parse::<Mode>().is_err());
    }
}