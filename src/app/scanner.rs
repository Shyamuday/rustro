use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Kolkata;
use tracing::{info, warn};

use crate::broker::{InstrumentCache, KotakClient};
use crate::strategy::{calculate_adx, BiasDirection, DailyBias, DailyBiasCalculator};
use crate::trading::journal::save_json;
use crate::{Bar, Config, Instrument, OptionType, Result, TradingError};

struct SymbolData {
    spot: Instrument,
    options: Vec<Instrument>,
    daily_bias: Option<BiasDirection>,
    hourly: Vec<Bar>,
    checked: Option<NaiveTime>,
}

pub(super) struct MarketScanner {
    instruments: InstrumentCache,
    market_day: Option<NaiveDate>,
    symbols: Vec<SymbolData>,
    bias_path: PathBuf,
    biases: BTreeMap<String, DailyBias>,
    next_symbol: usize,
}

impl MarketScanner {
    pub(super) fn new(broker: Arc<KotakClient>, bias_path: PathBuf) -> Self {
        Self {
            instruments: InstrumentCache::new(broker),
            market_day: None,
            symbols: Vec::new(),
            bias_path,
            biases: BTreeMap::new(),
            next_symbol: 0,
        }
    }

    pub(super) async fn scan_next(
        &mut self,
        broker: &KotakClient,
        config: &Config,
        day: NaiveDate,
        expected: NaiveTime,
        now: DateTime<Utc>,
    ) -> Result<Option<(Instrument, Bar, BiasDirection)>> {
        if self.market_day != Some(day) {
            self.instruments.initialize().await?;
            self.symbols = build_universe(
                self.instruments.get_all_instruments().await,
                &config.trading_symbols,
            )?;
            self.next_symbol = 0;
            self.biases.clear();
            self.market_day = Some(day);
            info!(
                symbol_count = self.symbols.len(),
                "Kotak trading universe loaded"
            );
        }
        for _ in 0..self.symbols.len() {
            let index = self.next_symbol;
            self.next_symbol = (index + 1) % self.symbols.len();
            if self.symbols[index].checked == Some(expected) {
                continue;
            }
            // Interleave contract scans with position monitoring and order reconciliation.
            return self
                .scan_symbol(broker, config, index, day, expected, now)
                .await;
        }
        Ok(None)
    }

    async fn scan_symbol(
        &mut self,
        broker: &KotakClient,
        config: &Config,
        index: usize,
        day: NaiveDate,
        expected: NaiveTime,
        now: DateTime<Utc>,
    ) -> Result<Option<(Instrument, Bar, BiasDirection)>> {
        let symbol = &mut self.symbols[index];
        if symbol.daily_bias.is_none() {
            let calculator =
                DailyBiasCalculator::new(config.daily_adx_period, config.daily_adx_threshold);
            let bars = broker
                .get_candles(
                    &symbol.spot.token,
                    "D",
                    now - chrono::Duration::days(180),
                    now,
                )
                .await?;
            let Some(bias) =
                calculator.calculate_bias(&symbol.spot.name, &symbol.spot.token, &bars)
            else {
                warn!(
                    symbol = symbol.spot.name,
                    "Insufficient completed daily bars for ADX"
                );
                return Ok(None);
            };
            symbol.daily_bias = Some(bias.bias);
            self.biases.insert(bias.underlying.clone(), bias);
            let rows: Vec<_> = self.biases.values().collect();
            if let Err(err) = save_json(&self.bias_path, &rows) {
                warn!("Could not save daily bias report: {err}");
            }
        }
        let bias = symbol.daily_bias.expect("daily bias computed");
        if bias == BiasDirection::NoTrade {
            symbol.checked = Some(expected);
            return Ok(None);
        }

        let lookback = if symbol.hourly.is_empty() { 60 } else { 3 };
        let from = now - chrono::Duration::days(lookback);
        let recent = broker
            .get_candles(&symbol.spot.token, "60min", from, now)
            .await?;
        merge_bars(&mut symbol.hourly, recent);
        let Some(latest) = symbol.hourly.last().cloned() else {
            return Ok(None);
        };
        let bar_time = latest.timestamp.with_timezone(&Kolkata);
        if bar_time.date_naive() != day || bar_time.time() != expected {
            return Ok(None);
        }
        let period = config.hourly_adx_period;
        if !hourly_alignment(&symbol.hourly, bias, period, config.hourly_adx_threshold) {
            symbol.checked = Some(expected);
            return Ok(None);
        }
        let option_type = if bias == BiasDirection::CE {
            OptionType::CE
        } else {
            OptionType::PE
        };
        let contract = nearest_option(&symbol.options, option_type, latest.close, day);
        symbol.checked = Some(expected);
        Ok(contract.map(|contract| (contract, latest, bias)))
    }
}

pub(super) fn expiry(contract: &Instrument) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(&contract.expiry, "%d%b%Y").ok()
}

fn build_universe(instruments: Vec<Instrument>, requested: &[String]) -> Result<Vec<SymbolData>> {
    let allowed: HashSet<_> = requested.iter().map(|name| name.to_uppercase()).collect();
    let mut spots = BTreeMap::new();
    let mut options = BTreeMap::<String, Vec<Instrument>>::new();
    for instrument in instruments {
        if !allowed.is_empty() && !allowed.contains(&instrument.name) {
            continue;
        }
        if instrument.exch_seg == "NSE" {
            if instrument.symbol.ends_with("-EQ") || instrument.symbol == instrument.name {
                spots.entry(instrument.name.clone()).or_insert(instrument);
            }
        } else if instrument.exch_seg == "NFO" && instrument.instrument_type.starts_with("OPT") {
            options
                .entry(instrument.name.clone())
                .or_default()
                .push(instrument);
        }
    }
    let universe: Vec<_> = spots
        .into_iter()
        .filter_map(|(name, spot)| {
            Some(SymbolData {
                spot,
                options: options.remove(&name)?,
                daily_bias: None,
                hourly: Vec::new(),
                checked: None,
            })
        })
        .collect();
    for name in allowed {
        if !universe.iter().any(|item| item.spot.name == name) {
            return Err(TradingError::InstrumentNotFound(format!(
                "No Kotak NSE spot and option pair for {name}"
            )));
        }
    }
    if universe.is_empty() {
        return Err(TradingError::MissingData(
            "Kotak master contains no configured spot and option pairs".into(),
        ));
    }
    Ok(universe)
}

fn nearest_option(
    contracts: &[Instrument],
    kind: OptionType,
    price: f64,
    day: NaiveDate,
) -> Option<Instrument> {
    contracts
        .iter()
        .filter(|contract| contract.symbol.ends_with(kind.as_str()))
        .filter_map(|contract| Some((expiry(contract)?, contract)))
        .filter(|(expiry, _)| *expiry >= day)
        .min_by(|(a_expiry, a), (b_expiry, b)| {
            a_expiry
                .cmp(b_expiry)
                .then_with(|| {
                    (a.strike - price)
                        .abs()
                        .total_cmp(&(b.strike - price).abs())
                })
                .then_with(|| a.symbol.cmp(&b.symbol))
        })
        .map(|(_, contract)| contract.clone())
}

fn merge_bars(bars: &mut Vec<Bar>, recent: Vec<Bar>) {
    let mut ordered: BTreeMap<_, _> = bars
        .drain(..)
        .chain(recent)
        .map(|bar| (bar.timestamp, bar))
        .collect();
    while ordered.len() > 500 {
        ordered.pop_first();
    }
    bars.extend(ordered.into_values());
}

fn hourly_alignment(bars: &[Bar], bias: BiasDirection, period: usize, threshold: f64) -> bool {
    let Some((adx, plus, minus)) = calculate_adx(bars, period) else {
        return false;
    };
    let Some((_, prev_plus, prev_minus)) = calculate_adx(&bars[..bars.len() - 1], period) else {
        return false;
    };
    adx >= threshold
        && match bias {
            BiasDirection::CE => prev_plus <= prev_minus && plus > minus,
            BiasDirection::PE => prev_minus <= prev_plus && minus > plus,
            BiasDirection::NoTrade => false,
        }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_an_aligned_crossover_from_completed_candles() {
        let start = DateTime::parse_from_rfc3339("2026-08-20T09:15:00+05:30")
            .unwrap()
            .with_timezone(&Utc);
        let prices = [120.0, 115.0, 110.0, 105.0, 100.0, 101.0, 110.0];
        let bars: Vec<_> = prices
            .into_iter()
            .enumerate()
            .map(|(index, price)| {
                let timestamp = start + chrono::Duration::hours(index as i64);
                Bar {
                    timestamp,
                    timestamp_ms: timestamp.timestamp_millis(),
                    open: price,
                    high: price + 1.0,
                    low: price - 1.0,
                    close: price,
                    volume: 10,
                    bar_complete: true,
                }
            })
            .collect();
        assert!(hourly_alignment(&bars, BiasDirection::CE, 3, 0.0));
        assert!(!hourly_alignment(&bars, BiasDirection::PE, 3, 0.0));
    }
}
