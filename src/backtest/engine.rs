use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{ensure, Result};
use chrono::{NaiveDate, NaiveTime, TimeDelta};
use serde::Serialize;

use super::data::{Prices, StockDay, NIFTY_BENCHMARK};
use super::strategy::{Observation, Signal, Strategy};
use super::universe::Universe;

pub const SIGNAL_TIMES: [(u32, u32); 6] = [(9, 15), (9, 30), (9, 45), (10, 0), (10, 15), (10, 30)];

pub fn signal_times() -> impl Iterator<Item = NaiveTime> {
    SIGNAL_TIMES
        .into_iter()
        .map(|(hour, minute)| NaiveTime::from_hms_opt(hour, minute, 0).unwrap())
}

pub fn exit_time() -> NaiveTime {
    NaiveTime::from_hms_opt(15, 0, 0).unwrap()
}

fn entry_time(signal: NaiveTime) -> NaiveTime {
    signal + TimeDelta::minutes(1)
}

pub fn required_times() -> BTreeSet<NaiveTime> {
    signal_times()
        .flat_map(|signal| [signal, entry_time(signal)])
        .chain([exit_time()])
        .collect()
}

pub struct Settings {
    pub cost_bps_per_side: f64,
    pub min_coverage_pct: f64,
}

#[derive(Serialize)]
struct Day {
    date: NaiveDate,
    index: &'static str,
    membership: &'static str,
    list_effective_date: Option<NaiveDate>,
    strategy: String,
    nifty_move_pct: Option<f64>,
    action: Option<&'static str>,
    signal_ist: NaiveTime,
    entry_ist: NaiveTime,
    exit_ist: NaiveTime,
    expected_symbols: usize,
    observed_symbols: usize,
    selected: usize,
    status: &'static str,
    missing_selected_price: String,
    net_return_pct: Option<f64>,
}

#[derive(Serialize)]
struct Trade {
    date: NaiveDate,
    index: &'static str,
    strategy: String,
    action: &'static str,
    signal_ist: NaiveTime,
    entry_ist: NaiveTime,
    exit_ist: NaiveTime,
    rank: usize,
    symbol: String,
    opening_move_pct: f64,
    entry_open: f64,
    exit_open: f64,
    weight_pct: f64,
    gross_return_pct: f64,
    net_return_pct: f64,
}

#[derive(Serialize)]
struct Summary {
    index: &'static str,
    membership: &'static str,
    strategy: String,
    signal_ist: NaiveTime,
    entry_ist: NaiveTime,
    exit_ist: NaiveTime,
    first_input_date: NaiveDate,
    last_input_date: NaiveDate,
    input_sessions: usize,
    evaluated_sessions: usize,
    sessions_with_trades: usize,
    skipped_missing_membership: usize,
    skipped_coverage: usize,
    skipped_missing_fill: usize,
    skipped_missing_nifty: usize,
    sessions_skipped_by_bias: usize,
    trades: usize,
    cost_bps_per_side: f64,
    min_coverage_pct: f64,
    average_daily_net_pct: Option<f64>,
    compounded_net_pct: Option<f64>,
    max_drawdown_pct: Option<f64>,
    win_rate_traded_days_pct: Option<f64>,
}

pub fn run(
    universes: &[Universe],
    prices: &Prices,
    strategies: &[&dyn Strategy],
    signals: &[NaiveTime],
    settings: &Settings,
    output: &Path,
) -> Result<()> {
    ensure!(
        settings.cost_bps_per_side.is_finite()
            && (0.0..10_000.0).contains(&settings.cost_bps_per_side),
        "Cost bps per side must be between 0 and 10000 (exclusive upper bound)"
    );
    ensure!(
        settings.min_coverage_pct.is_finite()
            && (0.0..=100.0).contains(&settings.min_coverage_pct)
            && settings.min_coverage_pct > 0.0,
        "Coverage must be greater than 0 and no more than 100"
    );
    ensure!(
        strategies.iter().all(|strategy| strategy.slots() > 0),
        "Each strategy must have at least one slot"
    );
    ensure!(
        !universes.is_empty() && !strategies.is_empty() && !signals.is_empty(),
        "Choose at least one index, strategy, and signal time"
    );
    let dates: Vec<_> = prices.sessions().map(|(date, _)| *date).collect();
    let first = *dates.first().expect("prices have at least one session");
    let last = *dates.last().expect("prices have at least one session");
    std::fs::create_dir_all(output)?;
    let mut daily = csv::Writer::from_path(output.join("daily.csv"))?;
    let mut summaries = csv::Writer::from_path(output.join("summary.csv"))?;
    let mut trades = csv::WriterBuilder::new()
        .has_headers(false)
        .from_path(output.join("trades.csv"))?;
    trades.write_record([
        "date",
        "index",
        "strategy",
        "action",
        "signal_ist",
        "entry_ist",
        "exit_ist",
        "rank",
        "symbol",
        "opening_move_pct",
        "entry_open",
        "exit_open",
        "weight_pct",
        "gross_return_pct",
        "net_return_pct",
    ])?;
    for universe in universes {
        for &strategy in strategies {
            for &signal in signals {
                let mut totals = Totals::default();
                for (&date, stocks) in prices.sessions() {
                    let (day, orders) =
                        evaluate_day(date, stocks, universe, strategy, signal, settings);
                    totals.record(&day, orders.len());
                    daily.serialize(day)?;
                    for trade in orders {
                        trades.serialize(trade)?;
                    }
                }
                summaries.serialize(Summary {
                    index: universe.index.name(),
                    membership: universe.membership(),
                    strategy: strategy.name().to_owned(),
                    signal_ist: signal,
                    entry_ist: entry_time(signal),
                    exit_ist: exit_time(),
                    first_input_date: first,
                    last_input_date: last,
                    input_sessions: dates.len(),
                    evaluated_sessions: totals.evaluated,
                    sessions_with_trades: totals.traded,
                    skipped_missing_membership: totals.missing_membership,
                    skipped_coverage: totals.low_coverage,
                    skipped_missing_fill: totals.missing_fill,
                    skipped_missing_nifty: totals.missing_bias,
                    sessions_skipped_by_bias: totals.bias_skips,
                    trades: totals.trades,
                    cost_bps_per_side: settings.cost_bps_per_side,
                    min_coverage_pct: settings.min_coverage_pct,
                    average_daily_net_pct: (totals.evaluated > 0)
                        .then(|| totals.sum / totals.evaluated as f64),
                    compounded_net_pct: (totals.evaluated > 0)
                        .then_some((totals.equity - 1.0) * 100.0),
                    max_drawdown_pct: (totals.evaluated > 0).then_some(totals.drawdown * 100.0),
                    win_rate_traded_days_pct: (totals.traded > 0)
                        .then(|| 100.0 * totals.wins as f64 / totals.traded as f64),
                })?;
            }
        }
    }
    daily.flush()?;
    trades.flush()?;
    summaries.flush()?;
    Ok(())
}

fn evaluate_day(
    date: NaiveDate,
    stocks: &BTreeMap<String, StockDay>,
    universe: &Universe,
    strategy: &dyn Strategy,
    signal: NaiveTime,
    settings: &Settings,
) -> (Day, Vec<Trade>) {
    let nifty_change = stocks
        .get(NIFTY_BENCHMARK)
        .and_then(|index| Some(index.open(signal)? / index.previous_close - 1.0))
        .filter(|change| change.is_finite());
    let mut day = Day {
        date,
        index: universe.index.name(),
        membership: universe.membership(),
        list_effective_date: universe.effective_date(date),
        strategy: strategy.name().to_owned(),
        nifty_move_pct: nifty_change.map(|change| 100.0 * change),
        action: None,
        signal_ist: signal,
        entry_ist: entry_time(signal),
        exit_ist: exit_time(),
        expected_symbols: 0,
        observed_symbols: 0,
        selected: 0,
        status: "missing_membership",
        missing_selected_price: String::new(),
        net_return_pct: None,
    };
    let Some(symbols) = universe.symbols(date) else {
        return (day, vec![]);
    };
    day.expected_symbols = symbols.len();
    let market: Vec<_> = symbols
        .keys()
        .filter_map(|symbol| {
            let stock = stocks.get(symbol)?;
            Some(Observation {
                symbol,
                previous_close: stock.previous_close,
                observed_price: stock.open(signal)?,
            })
        })
        .collect();
    day.observed_symbols = market.len();
    let action = match strategy.signal(nifty_change) {
        Signal::Trade(action) => action,
        Signal::Skip => {
            day.status = "skipped_by_bias";
            day.net_return_pct = Some(0.0);
            return (day, vec![]);
        }
        Signal::MissingBias => {
            day.status = "missing_nifty_bias";
            return (day, vec![]);
        }
    };
    day.action = Some(action.name());
    if 100.0 * market.len() as f64 / symbols.len() as f64 + 1e-9 < settings.min_coverage_pct {
        day.status = "insufficient_coverage";
        return (day, vec![]);
    }
    let picks = strategy.select(action, &market);
    day.selected = picks.len();
    let cost = settings.cost_bps_per_side / 10_000.0;
    let weight = 1.0 / strategy.slots() as f64;
    let mut trades = Vec::with_capacity(picks.len());
    let mut missing = Vec::new();
    for (index, pick) in picks.into_iter().enumerate() {
        let (entry, exit) = stocks
            .get(pick.symbol)
            .map(|stock| (stock.open(day.entry_ist), stock.open(day.exit_ist)))
            .unwrap_or_default();
        let (Some(buy), Some(sell)) = (entry, exit) else {
            missing.push(pick.symbol);
            continue;
        };
        let ratio = sell / buy;
        let gross = if action.is_short() {
            1.0 - ratio
        } else {
            ratio - 1.0
        };
        let net = (gross - cost * (1.0 + ratio)) / (1.0 + cost);
        trades.push(Trade {
            date,
            index: day.index,
            strategy: day.strategy.clone(),
            action: action.name(),
            signal_ist: signal,
            entry_ist: day.entry_ist,
            exit_ist: day.exit_ist,
            rank: index + 1,
            symbol: pick.symbol.into(),
            opening_move_pct: pick.change * 100.0,
            entry_open: buy,
            exit_open: sell,
            weight_pct: weight * 100.0,
            gross_return_pct: gross * 100.0,
            net_return_pct: net * 100.0,
        });
    }
    if !missing.is_empty() {
        day.status = "missing_fill";
        day.missing_selected_price = missing.join("|");
        return (day, vec![]);
    }
    day.status = if trades.is_empty() {
        "no_signal"
    } else {
        "evaluated"
    };
    day.net_return_pct = Some(
        trades
            .iter()
            .map(|trade| trade.net_return_pct * weight)
            .sum(),
    );
    (day, trades)
}

struct Totals {
    evaluated: usize,
    traded: usize,
    missing_membership: usize,
    low_coverage: usize,
    missing_fill: usize,
    missing_bias: usize,
    bias_skips: usize,
    wins: usize,
    trades: usize,
    sum: f64,
    equity: f64,
    peak: f64,
    drawdown: f64,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            evaluated: 0,
            traded: 0,
            missing_membership: 0,
            low_coverage: 0,
            missing_fill: 0,
            missing_bias: 0,
            bias_skips: 0,
            wins: 0,
            trades: 0,
            sum: 0.0,
            equity: 1.0,
            peak: 1.0,
            drawdown: 0.0,
        }
    }
}

impl Totals {
    fn record(&mut self, day: &Day, trades: usize) {
        match day.status {
            "missing_membership" => self.missing_membership += 1,
            "insufficient_coverage" => self.low_coverage += 1,
            "missing_fill" => self.missing_fill += 1,
            "missing_nifty_bias" => self.missing_bias += 1,
            "skipped_by_bias" => self.bias_skips += 1,
            _ => {}
        }
        let Some(value) = day.net_return_pct else {
            return;
        };
        self.evaluated += 1;
        if trades > 0 {
            self.traded += 1;
            self.trades += trades;
            self.wins += usize::from(value > 0.0);
        }
        self.sum += value;
        self.equity *= (1.0 + value / 100.0).max(0.0);
        self.peak = self.peak.max(self.equity);
        self.drawdown = self.drawdown.max(1.0 - self.equity / self.peak);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backtest::data::PriceRow;
    use crate::backtest::strategy::{Action, Policy, TopMovers};
    use crate::backtest::universe::Index;

    #[test]
    fn ranks_observed_prices_then_exits_at_three_and_never_substitutes_missing_fills() {
        let root = std::env::temp_dir().join(format!("rustro-backtest-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("nifty50.csv"), "Symbol\nA\nB\nC\nD\nE\nF\nG\n").unwrap();
        let universe = Universe::load(Index::Nifty50, &root).unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let signal = signal_times().next().unwrap();
        let mut rows = Vec::new();
        for (symbol, observed) in [
            ("A", 107.0),
            ("B", 106.0),
            ("C", 105.0),
            ("D", 104.0),
            ("E", 103.0),
            ("F", 102.0),
            ("G", 99.0),
        ] {
            for (time, open) in [
                (signal, observed),
                (entry_time(signal), 100.0),
                (exit_time(), 110.0),
            ] {
                rows.push(PriceRow {
                    date,
                    symbol: symbol.into(),
                    time,
                    open,
                    previous_close: 100.0,
                });
            }
        }
        let settings = Settings {
            cost_bps_per_side: 0.0,
            min_coverage_pct: 100.0,
        };
        let strategy = TopMovers::new(Policy::Fixed(Action::BuyGainers), 5);
        let prices = Prices::from_rows(rows.iter().cloned().map(Ok)).unwrap();
        let (_, stocks) = prices.sessions().next().unwrap();
        let (day, trades) = evaluate_day(date, stocks, &universe, &strategy, signal, &settings);
        assert_eq!(
            trades
                .iter()
                .map(|trade| trade.symbol.as_str())
                .collect::<Vec<_>>(),
            ["A", "B", "C", "D", "E"]
        );
        assert_eq!(
            trades[0].entry_ist,
            NaiveTime::from_hms_opt(9, 16, 0).unwrap()
        );
        assert_eq!(trades[0].exit_ist, exit_time());
        assert!((day.net_return_pct.unwrap() - 10.0).abs() < 1e-9);
        let loser = TopMovers::new(Policy::Fixed(Action::BuyLosers), 5);
        let (day, trades) = evaluate_day(date, stocks, &universe, &loser, signal, &settings);
        assert_eq!(trades[0].symbol, "G");
        assert!((day.net_return_pct.unwrap() - 2.0).abs() < 1e-9);

        let conditional = TopMovers::new(
            Policy::NiftyBias {
                bullish: Some(Action::BuyGainers),
                bearish: Some(Action::SellLosers),
            },
            5,
        );
        let (day, trades) = evaluate_day(date, stocks, &universe, &conditional, signal, &settings);
        assert_eq!(day.status, "missing_nifty_bias");
        assert!(trades.is_empty());

        let nifty = PriceRow {
            date,
            symbol: "NIFTY 50".into(),
            time: signal,
            open: 99.0,
            previous_close: 100.0,
        };
        let prices_with_index =
            Prices::from_rows(rows.iter().cloned().chain([nifty]).map(Ok)).unwrap();
        let (_, stocks_with_index) = prices_with_index.sessions().next().unwrap();
        let with_cost = Settings {
            cost_bps_per_side: 10.0,
            min_coverage_pct: 100.0,
        };
        let (day, trades) = evaluate_day(
            date,
            stocks_with_index,
            &universe,
            &conditional,
            signal,
            &with_cost,
        );
        assert_eq!(day.action, Some("sell-losers"));
        assert_eq!(trades[0].symbol, "G");
        assert!((trades[0].gross_return_pct + 10.0).abs() < 1e-9);
        assert!(day.net_return_pct.unwrap() < -2.0);

        rows.retain(|row| !(row.symbol == "A" && row.time == exit_time()));
        let prices = Prices::from_rows(rows.into_iter().map(Ok)).unwrap();
        let (_, stocks) = prices.sessions().next().unwrap();
        let (day, trades) = evaluate_day(date, stocks, &universe, &strategy, signal, &settings);
        assert_eq!(day.status, "missing_fill");
        assert_eq!(day.missing_selected_price, "A");
        assert!(trades.is_empty());
        assert_eq!(day.selected, 5);

        std::fs::remove_file(root.join("nifty50.csv")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
