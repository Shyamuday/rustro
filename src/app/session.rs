use std::collections::HashSet;

use chrono::{NaiveDate, NaiveTime};

use crate::Config;

pub(super) struct MarketTimes {
    pub(super) entry_start: NaiveTime,
    pub(super) entry_end: NaiveTime,
    pub(super) exit: NaiveTime,
    pub(super) close: NaiveTime,
    pub(super) holidays: HashSet<NaiveDate>,
}

impl MarketTimes {
    pub(super) fn new(config: &Config) -> Self {
        let time =
            |value| NaiveTime::parse_from_str(value, "%H:%M:%S").expect("validated market time");
        Self {
            entry_start: time(&config.entry_window_start),
            entry_end: time(&config.entry_window_end),
            exit: time(&config.eod_exit_time),
            close: time(&config.market_close_time),
            holidays: config
                .extra_market_holidays
                .iter()
                .map(|date| {
                    NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("validated market holiday")
                })
                .collect(),
        }
    }
}

pub(super) fn market_open() -> NaiveTime {
    NaiveTime::from_hms_opt(9, 15, 0).expect("valid NSE open")
}

pub(super) fn latest_closed_hour(now: NaiveTime, grace: u64) -> Option<NaiveTime> {
    let elapsed = (now - market_open()).num_seconds() - grace.min(3599) as i64;
    let completed = elapsed.div_euclid(3600);
    (completed >= 1).then(|| market_open() + chrono::Duration::hours(completed - 1))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_first_completed_hour_and_grace() {
        let time = |s| NaiveTime::parse_from_str(s, "%H:%M").unwrap();
        assert_eq!(latest_closed_hour(time("09:45"), 120), None);
        assert_eq!(latest_closed_hour(time("10:16"), 120), None);
        assert_eq!(latest_closed_hour(time("10:17"), 120), Some(time("09:15")));
        assert_eq!(latest_closed_hour(time("11:17"), 120), Some(time("10:15")));
    }
}
