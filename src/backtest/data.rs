use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Asia::Kolkata;
use serde::{Deserialize, Serialize};

use crate::{broker::KotakClient, Bar};

pub const NIFTY_BENCHMARK: &str = "NIFTY50";

#[derive(Clone, Serialize, Deserialize)]
pub struct PriceRow {
    pub date: NaiveDate,
    pub symbol: String,
    pub time: NaiveTime,
    pub open: f64,
    pub previous_close: f64,
}

#[derive(Default)]
pub struct Prices {
    sessions: BTreeMap<NaiveDate, BTreeMap<String, StockDay>>,
}

pub struct StockDay {
    pub previous_close: f64,
    opens: BTreeMap<NaiveTime, f64>,
}

impl StockDay {
    pub fn open(&self, time: NaiveTime) -> Option<f64> {
        self.opens.get(&time).copied()
    }
}

impl Prices {
    pub fn read(path: &Path) -> Result<Self> {
        let mut reader =
            csv::Reader::from_path(path).with_context(|| format!("Reading {}", path.display()))?;
        Self::from_rows(reader.deserialize())
    }

    pub fn from_rows(rows: impl IntoIterator<Item = csv::Result<PriceRow>>) -> Result<Self> {
        let mut prices = Self::default();
        for (index, row) in rows.into_iter().enumerate() {
            let row = row.with_context(|| format!("Invalid price CSV record {}", index + 1))?;
            let mut symbol = row.symbol.trim().to_ascii_uppercase();
            if symbol == "NIFTY 50" {
                symbol = NIFTY_BENCHMARK.into();
            }
            ensure!(
                !symbol.is_empty()
                    && row.open.is_finite()
                    && row.open > 0.0
                    && row.previous_close.is_finite()
                    && row.previous_close > 0.0,
                "Invalid symbol or price on price CSV record {}",
                index + 1
            );
            let stock = prices
                .sessions
                .entry(row.date)
                .or_default()
                .entry(symbol)
                .or_insert_with(|| StockDay {
                    previous_close: row.previous_close,
                    opens: BTreeMap::new(),
                });
            ensure!(
                stock.previous_close == row.previous_close,
                "Inconsistent previous close for {} on {}",
                row.symbol,
                row.date
            );
            if let Some(prior) = stock.opens.insert(row.time, row.open) {
                ensure!(
                    prior == row.open,
                    "Conflicting opening prices for {} at {} {}",
                    row.symbol,
                    row.date,
                    row.time
                );
            }
        }
        ensure!(!prices.sessions.is_empty(), "No historical prices in input");
        Ok(prices)
    }

    pub fn sessions(&self) -> impl Iterator<Item = (&NaiveDate, &BTreeMap<String, StockDay>)> {
        self.sessions.iter()
    }
}

pub async fn download(
    broker: &KotakClient,
    symbols: &BTreeMap<String, BTreeSet<String>>,
    from: NaiveDate,
    to: NaiveDate,
    times: &BTreeSet<NaiveTime>,
    output: &Path,
) -> Result<()> {
    ensure!(from <= to, "Start date must precede or equal end date");
    let market_end = ist(to, NaiveTime::from_hms_opt(15, 31, 0).unwrap())?;
    ensure!(
        market_end <= Utc::now(),
        "The requested end date must have a completed regular session"
    );
    let lookback = from
        .checked_sub_signed(Duration::days(14))
        .context("Start date is too early")?;
    let midnight = NaiveTime::MIN;
    let daily_start = ist(lookback, midnight)?;
    let intraday_start = ist(from, midnight)?;
    // Kotak omits the daily candle on the request end date, so fetch through the following midnight.
    let daily_end = ist(to.succ_opt().context("End date is too late")?, midnight)?;
    let mut master: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for instrument in broker.download_instrument_master().await? {
        if instrument.exch_seg != "NSE" {
            continue;
        }
        if let Some((symbol, series)) = instrument.symbol.rsplit_once('-') {
            master
                .entry(symbol.to_owned())
                .or_default()
                .push((series.to_owned(), instrument.token));
        }
    }
    let reference = token_for(&master, "RELIANCE", &BTreeSet::from(["EQ".to_owned()]))?;
    let reference_days = daily_closes(
        broker
            .get_candles(reference, "D", daily_start, daily_end)
            .await?,
    );
    let previous: BTreeMap<_, _> = reference_days
        .keys()
        .skip(1)
        .copied()
        .zip(reference_days.keys().copied())
        .filter(|(day, _)| (from..=to).contains(day))
        .collect();
    ensure!(
        !previous.is_empty(),
        "No Kotak trading sessions found within the requested dates"
    );

    let history = History {
        broker,
        times,
        previous,
        daily_start,
        daily_end,
        intraday_start,
        market_end,
    };
    if let Some(parent) = output.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| format!("Creating new price file {}", output.display()))?;
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(file);
    writer.write_record(["date", "symbol", "time", "open", "previous_close"])?;
    let mut written = 0;
    match history.nifty().await {
        Ok(rows) => {
            for row in rows {
                writer.serialize(row)?;
            }
        }
        Err(error) => eprintln!(
            "Nifty 50 benchmark unavailable ({error}); include its NIFTY50 rows from a historical export to test bias policies"
        ),
    }
    let mut failed = 0;
    for (index, (symbol, series)) in symbols.iter().enumerate() {
        if index % 25 == 0 {
            eprintln!("Fetching {}/{} cash instruments", index + 1, symbols.len());
        }
        let rows = match token_for(&master, symbol, series) {
            Ok(token) => history.fetch(symbol, token).await,
            Err(error) => Err(error),
        };
        match rows {
            Ok(rows) => {
                written += rows.len();
                for row in rows {
                    writer.serialize(row)?;
                }
            }
            Err(error) => {
                failed += 1;
                eprintln!("{symbol}: {error}");
            }
        }
    }
    writer.flush()?;
    ensure!(written > 0, "Kotak returned no usable prices");
    eprintln!("Saved {written} price observations with {failed} symbols unavailable");
    Ok(())
}

struct History<'a> {
    broker: &'a KotakClient,
    times: &'a BTreeSet<NaiveTime>,
    previous: BTreeMap<NaiveDate, NaiveDate>,
    daily_start: DateTime<Utc>,
    daily_end: DateTime<Utc>,
    intraday_start: DateTime<Utc>,
    market_end: DateTime<Utc>,
}

impl History<'_> {
    async fn nifty(&self) -> Result<Vec<PriceRow>> {
        match self.fetch(NIFTY_BENCHMARK, "Nifty 50").await {
            Ok(rows) => Ok(rows),
            Err(named_error) => self
                .fetch(NIFTY_BENCHMARK, "26000")
                .await
                .with_context(|| format!("Nifty 50 name lookup also failed: {named_error}")),
        }
    }

    async fn fetch(&self, symbol: &str, token: &str) -> Result<Vec<PriceRow>> {
        let closes = daily_closes(
            self.broker
                .get_candles(token, "D", self.daily_start, self.daily_end)
                .await?,
        );
        let minute = self
            .broker
            .get_candles(token, "1min", self.intraday_start, self.market_end)
            .await?;
        let rows: Vec<_> = minute
            .into_iter()
            .filter_map(|bar| {
                let local = bar.timestamp.with_timezone(&Kolkata);
                let (date, time) = (local.date_naive(), local.time());
                if !self.times.contains(&time) {
                    return None;
                }
                let previous_close = *closes.get(self.previous.get(&date)?)?;
                Some(PriceRow {
                    date,
                    time,
                    previous_close,
                    symbol: symbol.into(),
                    open: bar.open,
                })
            })
            .collect();
        ensure!(
            !rows.is_empty(),
            "No requested bars paired with the previous session close"
        );
        Ok(rows)
    }
}

fn token_for<'a>(
    master: &'a BTreeMap<String, Vec<(String, String)>>,
    symbol: &str,
    series: &BTreeSet<String>,
) -> Result<&'a str> {
    let listings = master.get(symbol).context("No active NSE cash token")?;
    let mut candidates = listings.iter().filter(|(kind, _)| {
        if series.is_empty() {
            kind == "EQ"
        } else {
            series.contains(kind)
        }
    });
    let (_, token) = candidates
        .next()
        .context("No Kotak cash token matching the constituent's series")?;
    ensure!(
        candidates.next().is_none(),
        "Multiple cash tokens match the constituent's series"
    );
    Ok(token)
}

fn daily_closes(bars: Vec<Bar>) -> BTreeMap<NaiveDate, f64> {
    bars.into_iter()
        .map(|bar| {
            (
                bar.timestamp.with_timezone(&Kolkata).date_naive(),
                bar.close,
            )
        })
        .collect()
}

fn ist(date: NaiveDate, time: NaiveTime) -> Result<DateTime<Utc>> {
    Kolkata
        .from_local_datetime(&date.and_time(time))
        .single()
        .map(|datetime| datetime.with_timezone(&Utc))
        .context("Invalid IST date or time")
}
