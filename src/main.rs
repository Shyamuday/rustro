use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Kolkata;
use tracing::{error, info, warn};

use rustro::broker::{InstrumentCache, KotakClient};
use rustro::config::load_config;
use rustro::events::{Event, EventBus, EventPayload, EventType};
use rustro::orders::{OrderIntent, OrderManager, OrderValidator, PaperFill};
use rustro::risk::manager::position_budget;
use rustro::strategy::{calculate_adx, BiasDirection, DailyBiasCalculator};
use rustro::time::is_trading_day;
use rustro::trading::journal::{Journal, OrderPurpose, PendingOrder, TradingState};
use rustro::{
    Bar, Config, Direction, Instrument, OptionType, Position, PositionStatus, Result, Side,
    TradingError,
};

struct MarketTimes {
    entry_start: NaiveTime,
    entry_end: NaiveTime,
    exit: NaiveTime,
    close: NaiveTime,
    holidays: HashSet<NaiveDate>,
}

impl MarketTimes {
    fn new(config: &Config) -> Self {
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

fn market_open() -> NaiveTime {
    NaiveTime::from_hms_opt(9, 15, 0).expect("valid NSE open")
}

struct SymbolData {
    spot: Instrument,
    options: Vec<Instrument>,
    daily_bias: Option<BiasDirection>,
    hourly: Vec<Bar>,
    checked: Option<NaiveTime>,
}

struct TradingApp {
    config: Arc<Config>,
    times: MarketTimes,
    broker: Arc<KotakClient>,
    instruments: InstrumentCache,
    orders: OrderManager,
    validator: OrderValidator,
    journal: Journal,
    state: TradingState,
    events: EventBus,
    market_day: Option<NaiveDate>,
    symbols: Vec<SymbolData>,
    bias_path: PathBuf,
    biases: BTreeMap<String, rustro::strategy::DailyBias>,
    next_symbol: usize,
    vix_breaker: bool,
    shutdown_requested: Arc<AtomicBool>,
}

impl TradingApp {
    async fn new(config: Config) -> Result<Self> {
        let config = Arc::new(config);
        let broker = Arc::new(KotakClient::from_env(&config)?);
        tokio::fs::create_dir_all("data").await?;
        let mode = if config.enable_paper_trading {
            "paper"
        } else {
            "live"
        };
        let account = broker.account_key();
        let (journal, state) =
            Journal::open(PathBuf::from(format!("data/kotak_{mode}_{account}.json")))?;
        let events = EventBus::new(format!("data/kotak_{mode}_{account}_events.jsonl"));
        events.start_processing().await;
        Ok(Self {
            times: MarketTimes::new(&config),
            instruments: InstrumentCache::new(Arc::clone(&broker)),
            orders: OrderManager::new(Arc::clone(&broker), config.enable_paper_trading),
            validator: OrderValidator::new(Arc::clone(&config)),
            broker,
            config,
            journal,
            state,
            events,
            market_day: None,
            symbols: Vec::new(),
            next_symbol: 0,
            vix_breaker: false,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            bias_path: PathBuf::from(format!("data/kotak_{mode}_{account}_bias.json")),
            biases: BTreeMap::new(),
        })
    }

    fn commit(&mut self, state: TradingState) -> Result<()> {
        self.journal.save(&state)?;
        self.state = state;
        Ok(())
    }

    async fn run(&mut self) -> Result<()> {
        let requested = Arc::clone(&self.shutdown_requested);
        let mut shutdown = tokio::spawn(async move {
            tokio::signal::ctrl_c().await?;
            requested.store(true, Ordering::Relaxed);
            Ok::<_, std::io::Error>(())
        });
        loop {
            let now = Utc::now();
            let ist = now.with_timezone(&Kolkata);
            let today = ist.date_naive();
            let time = ist.time();
            let is_open = is_trading_day(today)
                && !self.times.holidays.contains(&today)
                && time >= market_open()
                && time < self.times.close;
            let delay = if is_open {
                if let Err(err) = self.cycle(now).await {
                    error!("Trading cycle failed: {err}");
                }
                Duration::from_secs(5)
            } else {
                if !self.state.pending.is_empty() {
                    self.reconcile().await?;
                }
                if !self.state.positions.is_empty() {
                    warn!(
                        open = self.state.positions.len(),
                        "Positions remain open outside the regular market session"
                    );
                }
                Duration::from_secs(30)
            };
            tokio::select! {
                result = &mut shutdown => {
                    result.map_err(|error| TradingError::InternalError(error.to_string()))??;
                    return self.finish_shutdown().await;
                }
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn finish_shutdown(&mut self) -> Result<()> {
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.config.recovery_timeout_sec);
        loop {
            self.reconcile().await?;
            if self.state.positions.is_empty() && self.state.pending.is_empty() {
                return Ok(());
            }
            let now = Utc::now().with_timezone(&Kolkata);
            let today = now.date_naive();
            if !is_trading_day(today)
                || self.times.holidays.contains(&today)
                || now.time() < market_open()
                || now.time() >= self.times.close
                || tokio::time::Instant::now() >= deadline
            {
                return Err(TradingError::RecoveryFailed(
                    "Shutdown left open or pending exposure in the journal".into(),
                ));
            }
            self.update_positions(Some("SHUTDOWN")).await?;
            if self.state.positions.is_empty() && self.state.pending.is_empty() {
                return Ok(());
            }
            tokio::time::sleep_until(
                (tokio::time::Instant::now() + Duration::from_secs(1)).min(deadline),
            )
            .await;
        }
    }

    async fn cycle(&mut self, now: DateTime<Utc>) -> Result<()> {
        let ist = now.with_timezone(&Kolkata);
        let day = ist.date_naive();
        self.reconcile().await?;

        if Utc::now().with_timezone(&Kolkata).time() >= self.times.exit {
            self.update_positions(Some("EOD_MANDATORY_EXIT")).await?;
            return Ok(());
        }
        let (daily_pnl, _) = self.state.daily_results(day);
        let loss_limit = -self.config.capital * self.config.daily_loss_limit_pct / 100.0;
        let vix = self
            .broker
            .get_fresh_ltp("NSE", "INDIA VIX", self.config.data_gap_threshold_sec)
            .await;
        if let Ok(value) = vix {
            if value >= self.config.vix_spike_threshold {
                self.vix_breaker = true;
            } else if value < self.config.vix_resume_threshold {
                self.vix_breaker = false;
            }
        }
        let exit_reason = if Utc::now().with_timezone(&Kolkata).time() >= self.times.exit {
            Some("EOD_MANDATORY_EXIT")
        } else if daily_pnl <= loss_limit || self.state.risk_halt_day == Some(day) {
            Some("DAILY_LOSS_LIMIT")
        } else if self.vix_breaker {
            Some("VIX_SPIKE")
        } else {
            None
        };

        if exit_reason == Some("DAILY_LOSS_LIMIT") {
            self.halt_for_day(day)?;
        }
        let positions_healthy = self.update_positions(exit_reason).await?;
        if exit_reason.is_some() || !positions_healthy {
            return Ok(());
        }
        let vix = vix?;
        let (realized, consecutive_losses) = self.state.daily_results(day);
        let marked: f64 = self
            .state
            .positions
            .values()
            .map(|open| open.position.pnl)
            .sum();
        if realized + marked <= loss_limit {
            self.halt_for_day(day)?;
            self.update_positions(Some("DAILY_LOSS_LIMIT")).await?;
            return Ok(());
        }
        if self.shutdown_requested.load(Ordering::Relaxed)
            || vix >= self.config.vix_threshold
            || (self.config.consecutive_loss_limit > 0
                && consecutive_losses >= self.config.consecutive_loss_limit)
            || self.state.positions.len() >= self.config.max_positions
            || !self.state.pending.is_empty()
        {
            return Ok(());
        }
        let now = Utc::now();
        let time = now.with_timezone(&Kolkata).time();
        if time < self.times.entry_start || time >= self.times.entry_end {
            return Ok(());
        }
        if !self.config.enable_paper_trading && day.year() != self.config.market_calendar_year {
            return Err(TradingError::ConfigError(format!(
                "Refresh the NSE live-trading holiday calendar for {}",
                day.year()
            )));
        }
        let Some(expected) = latest_closed_hour(time, self.config.bar_ready_grace_sec) else {
            return Ok(());
        };

        if self.market_day != Some(day) {
            self.instruments.initialize().await?;
            self.symbols = build_universe(
                self.instruments.get_all_instruments().await,
                &self.config.trading_symbols,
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
            if let Some((contract, candle, bias)) =
                self.scan_symbol(index, day, expected, now).await?
            {
                self.enter(contract, &candle, bias, vix, day).await?;
            }
            // Interleave contract scans with position monitoring and order reconciliation.
            break;
        }
        Ok(())
    }

    async fn scan_symbol(
        &mut self,
        index: usize,
        day: NaiveDate,
        expected: NaiveTime,
        now: DateTime<Utc>,
    ) -> Result<Option<(Instrument, Bar, BiasDirection)>> {
        let symbol = &mut self.symbols[index];
        if symbol.daily_bias.is_none() {
            let calculator = DailyBiasCalculator::new(
                self.config.daily_adx_period,
                self.config.daily_adx_threshold,
            );
            let bars = self
                .broker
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
            if let Err(err) = rustro::trading::journal::save_json(&self.bias_path, &rows) {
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
        let recent = self
            .broker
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
        let period = self.config.hourly_adx_period;
        if !hourly_alignment(
            &symbol.hourly,
            bias,
            period,
            self.config.hourly_adx_threshold,
        ) {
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

    async fn enter(
        &mut self,
        contract: Instrument,
        bar: &Bar,
        bias: BiasDirection,
        vix: f64,
        day: NaiveDate,
    ) -> Result<()> {
        if self
            .state
            .last_entry
            .get(&contract.name)
            .is_some_and(|last| *last >= bar.timestamp)
            || self
                .state
                .positions
                .values()
                .any(|open| open.position.underlying == contract.name)
        {
            return Ok(());
        }
        let quote = self
            .broker
            .get_fresh_quote(
                &contract.exch_seg,
                &contract.token,
                self.config.data_gap_threshold_sec,
            )
            .await?;
        let time = Utc::now().with_timezone(&Kolkata).time();
        if time < self.times.entry_start || time >= self.times.entry_end {
            return Ok(());
        }
        let limit = order_limit(
            quote.price,
            contract.tick_size,
            Side::Buy,
            self.config.execution_slippage_pct,
        );
        let expiry = expiry(&contract).expect("selected contract has an expiry");
        let days = (expiry - day).num_days() as i32;
        let invested: f64 = self
            .state
            .positions
            .values()
            .map(|open| f64::from(open.position.quantity) * open.position.entry_price)
            .sum();
        let (daily_pnl, _) = self.state.daily_results(day);
        let available = (self.config.capital + daily_pnl - invested).max(0.0);
        let budget = position_budget(&self.config, vix, days).min(available);
        let max_qty = contract
            .freeze_quantity
            .unwrap_or_else(|| self.config.get_freeze_quantity(&contract.name));
        let quantity =
            ((budget / limit).floor() as i32).min(max_qty) / contract.lotsize * contract.lotsize;
        if quantity <= 0 {
            info!(symbol = contract.symbol, "Budget below the cost of one lot");
            return Ok(());
        }
        self.validator
            .validate_contract(&contract, quantity, limit)?;
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        let (direction, option_type) = if bias == BiasDirection::CE {
            (Direction::CE, OptionType::CE)
        } else {
            (Direction::PE, OptionType::PE)
        };
        let reason = "Hourly ADX/DMI crossover aligned with the daily bias".to_owned();
        let position = Position {
            position_id: tag.clone(),
            symbol: contract.symbol.clone(),
            underlying: contract.name.clone(),
            strike: contract.strike.round() as i32,
            option_type,
            side: Side::Buy,
            quantity: 0,
            entry_price: 0.0,
            entry_time: now,
            entry_time_ms: now.timestamp_millis(),
            underlying_entry: bar.close,
            stop_loss: 0.0,
            target: None,
            trailing_stop: None,
            trailing_active: false,
            current_price: 0.0,
            pnl: 0.0,
            pnl_pct: 0.0,
            status: PositionStatus::Open,
            entry_reason: reason.clone(),
            idempotency_key: tag.clone(),
        };
        if self.config.audit_trail_enabled {
            self.events
                .publish(Event::new(
                    EventType::SignalGenerated,
                    EventPayload::SignalGenerated {
                        symbol: contract.symbol.clone(),
                        underlying: contract.name.clone(),
                        direction,
                        strike: position.strike,
                        option_type,
                        side: Side::Buy,
                        reason,
                        underlying_ltp: bar.close,
                        option_ltp: quote.price,
                        vix,
                    },
                ))
                .await?;
        }
        let mut state = self.state.clone();
        state
            .last_entry
            .insert(contract.name.clone(), bar.timestamp);
        let paper_fill = self
            .config
            .enable_paper_trading
            .then(|| PaperFill::from_quote(quote, Side::Buy, quantity, contract.lotsize, limit));
        self.queue(
            state,
            OrderIntent {
                tag,
                instrument: contract,
                side: Side::Buy,
                quantity,
                limit,
                paper_fill,
            },
            OrderPurpose::Entry(position),
        )
        .await
    }

    fn halt_for_day(&mut self, day: NaiveDate) -> Result<()> {
        if self.state.risk_halt_day == Some(day) {
            return Ok(());
        }
        let mut state = self.state.clone();
        state.risk_halt_day = Some(day);
        self.commit(state)
    }

    async fn update_positions(&mut self, force_exit: Option<&str>) -> Result<bool> {
        let mut healthy = true;
        let ids: Vec<_> = self.state.positions.keys().cloned().collect();
        for id in ids {
            if self.state.pending.values().any(|pending| {
                matches!(&pending.purpose, OrderPurpose::Exit { position_id, .. } if position_id == &id)
            }) {
                healthy = false;
                continue;
            }
            let mut state = self.state.clone();
            let open = state
                .positions
                .get_mut(&id)
                .expect("listed position exists");
            if let Some(reason) = force_exit {
                open.exit_reason = Some(reason.into());
            }
            let contract = open.instrument.clone();
            let quote = match self
                .broker
                .get_fresh_quote(
                    &contract.exch_seg,
                    &contract.token,
                    self.config.data_gap_threshold_sec,
                )
                .await
            {
                Ok(price) => price,
                Err(err) => {
                    self.commit(state)?;
                    healthy = false;
                    warn!(
                        symbol = contract.symbol,
                        "Could not mark position or submit exit: {err}"
                    );
                    continue;
                }
            };
            if open
                .position
                .entry_time
                .with_timezone(&Kolkata)
                .date_naive()
                < Utc::now().with_timezone(&Kolkata).date_naive()
                && open.exit_reason.is_none()
            {
                open.exit_reason = Some("CARRIED_POSITION".into());
            }
            open.mark(quote.price, &self.config);
            let reason = open.exit_reason.clone();
            let quantity = open.position.quantity;
            if let Some(reason) = reason {
                healthy = false;
                if Utc::now().with_timezone(&Kolkata).time() >= self.times.close {
                    self.commit(state)?;
                    continue;
                }
                let limit = order_limit(
                    quote.price,
                    contract.tick_size,
                    Side::Sell,
                    self.config.execution_slippage_pct,
                );
                let paper_fill = self.config.enable_paper_trading.then(|| {
                    PaperFill::from_quote(quote, Side::Sell, quantity, contract.lotsize, limit)
                });
                let order = OrderIntent {
                    tag: uuid::Uuid::new_v4().simple().to_string(),
                    instrument: contract,
                    side: Side::Sell,
                    quantity,
                    limit,
                    paper_fill,
                };
                self.commit(state)?;
                if let Err(err) = self
                    .queue(
                        self.state.clone(),
                        order,
                        OrderPurpose::Exit {
                            position_id: id,
                            reason,
                        },
                    )
                    .await
                {
                    error!("Could not submit exit: {err}");
                }
            } else {
                self.commit(state)?;
            }
        }
        Ok(healthy)
    }

    async fn queue(
        &mut self,
        mut saved: TradingState,
        order: OrderIntent,
        purpose: OrderPurpose,
    ) -> Result<()> {
        if !self.config.enable_paper_trading {
            self.broker.authenticate().await?;
            let quantity = self.broker.net_position(&order.instrument).await?;
            let expected = if order.side == Side::Sell {
                i64::from(order.quantity)
            } else {
                0
            };
            if quantity != expected {
                return Err(TradingError::RecoveryFailed(format!(
                    "Kotak reports {quantity} units of {}; journal expects {expected}. Reconcile before placing the order.",
                    order.instrument.symbol,
                )));
            }
            let time = Utc::now().with_timezone(&Kolkata).time();
            if time < market_open()
                || time >= self.times.close
                || (order.side == Side::Buy && time >= self.times.entry_end)
            {
                return Err(TradingError::MarketClosed(
                    "Order preparation crossed the execution window".into(),
                ));
            }
        }
        if order.side == Side::Buy && self.shutdown_requested.load(Ordering::Relaxed) {
            return Ok(());
        }
        saved.pending.insert(
            order.tag.clone(),
            PendingOrder {
                order: order.clone(),
                purpose,
                broker_id: None,
            },
        );
        self.commit(saved)?;
        let id = match self.orders.submit(&order).await {
            Ok(id) => id,
            Err(error @ TradingError::OrderRejected(_)) => {
                let mut state = self.state.clone();
                state.pending.remove(&order.tag);
                self.commit(state)?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if let Some(id) = id {
            let mut state = self.state.clone();
            state
                .pending
                .get_mut(&order.tag)
                .expect("saved intent")
                .broker_id = Some(id);
            self.commit(state)?;
        }
        self.reconcile().await
    }

    async fn reconcile(&mut self) -> Result<()> {
        let pending: Vec<_> = self.state.pending.values().cloned().collect();
        for item in pending {
            let tag = &item.order.tag;
            match self
                .orders
                .reconcile(&item.order, item.broker_id.as_deref())
                .await
            {
                Ok(Some(fill)) if fill.terminal => {
                    let mut state = self.state.clone();
                    if let Err(error) = state.settle(tag, &fill, &self.config, Utc::now()) {
                        error!(%tag, "Broker report needs reconciliation: {error}");
                        continue;
                    }
                    self.commit(state)?;
                    info!(%tag, broker_order = fill.id, filled_quantity = fill.quantity, "Order reconciled");
                }
                Ok(Some(fill)) if item.broker_id.is_none() => {
                    let mut state = self.state.clone();
                    state.pending.get_mut(tag).expect("saved intent").broker_id = Some(fill.id);
                    self.commit(state)?;
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    warn!(%tag, "Order missing from Kotak report. Exposure remains pending.")
                }
                Err(err) => warn!(%tag, "Could not reconcile order: {err}"),
            }
        }
        Ok(())
    }
}

fn expiry(contract: &Instrument) -> Option<NaiveDate> {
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

fn latest_closed_hour(now: NaiveTime, grace: u64) -> Option<NaiveTime> {
    let elapsed = (now - market_open()).num_seconds() - grace.min(3599) as i64;
    let completed = elapsed.div_euclid(3600);
    (completed >= 1).then(|| market_open() + chrono::Duration::hours(completed - 1))
}

fn order_limit(quote: f64, tick: f64, side: Side, slippage: f64) -> f64 {
    let ticks = match side {
        Side::Buy => (quote * (1.0 + slippage) / tick + 1e-8).floor(),
        Side::Sell => (quote * (1.0 - slippage) / tick - 1e-8).ceil(),
    };
    ticks.max(1.0) * tick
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

#[tokio::main]
async fn main() -> Result<()> {
    let config_path = std::env::var("CONFIG_PATH").unwrap_or_else(|_| "config.toml".into());
    let config = load_config(config_path)?;
    tracing_subscriber::fmt()
        .with_env_filter(&config.log_level)
        .init();
    info!(
        paper = config.enable_paper_trading,
        "Starting Rustro with Kotak Neo"
    );
    TradingApp::new(config).await?.run().await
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

    #[tokio::test]
    async fn paper_orders_and_partial_exits_survive_journal_reopen() {
        use rustro::broker::BrokerOrder;

        let root = std::env::temp_dir().join(format!("rustro-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("state.json");
        let (journal, mut state) = Journal::open(path.clone()).unwrap();
        assert!(Journal::open(path.clone()).is_err());
        let now = Utc::now();
        let contract = Instrument {
            token: "55".into(),
            symbol: "TCS26DEC3500CE".into(),
            name: "TCS".into(),
            expiry: "25DEC2026".into(),
            strike: 3500.0,
            lotsize: 25,
            instrument_type: "OPTSTK".into(),
            exch_seg: "NFO".into(),
            tick_size: 0.05,
            freeze_quantity: Some(1800),
        };
        let order = OrderIntent {
            tag: "entry".into(),
            instrument: contract.clone(),
            side: Side::Buy,
            quantity: 50,
            limit: 120.0,
            paper_fill: None,
        };
        let position = Position {
            position_id: "entry".into(),
            symbol: contract.symbol.clone(),
            underlying: contract.name.clone(),
            strike: 3500,
            option_type: OptionType::CE,
            side: Side::Buy,
            quantity: 0,
            entry_price: 0.0,
            entry_time: now,
            entry_time_ms: now.timestamp_millis(),
            underlying_entry: 3500.0,
            stop_loss: 0.0,
            target: None,
            trailing_stop: None,
            trailing_active: false,
            current_price: 0.0,
            pnl: 0.0,
            pnl_pct: 0.0,
            status: PositionStatus::Open,
            entry_reason: "fixture".into(),
            idempotency_key: "entry".into(),
        };
        let orders = OrderManager::paper();
        state.pending.insert(
            "entry".into(),
            PendingOrder {
                order: order.clone(),
                purpose: OrderPurpose::Entry(position),
                broker_id: None,
            },
        );
        journal.save(&state).unwrap();
        drop(journal);

        let (journal, mut state) = Journal::open(path.clone()).unwrap();
        assert!(state.positions.is_empty());
        let fill = orders.reconcile(&order, None).await.unwrap().unwrap();
        let config: Config = toml::from_str(include_str!("../config.toml")).unwrap();
        state.settle("entry", &fill, &config, now).unwrap();
        let open = state.positions.get_mut("entry").unwrap();
        assert_eq!(open.position.entry_price, 120.0);
        open.mark(95.0, &config);
        assert_eq!(open.exit_reason.as_deref(), Some("STOP_LOSS"));

        let exit = OrderIntent {
            tag: "exit".into(),
            instrument: contract,
            side: Side::Sell,
            quantity: 50,
            limit: 95.0,
            paper_fill: None,
        };
        state.pending.insert(
            "exit".into(),
            PendingOrder {
                order: exit,
                purpose: OrderPurpose::Exit {
                    position_id: "entry".into(),
                    reason: "STOP_LOSS".into(),
                },
                broker_id: Some("123".into()),
            },
        );
        let partial = BrokerOrder {
            id: "123".into(),
            quantity: 25,
            average_price: Some(95.0),
            terminal: true,
        };
        state.settle("exit", &partial, &config, now).unwrap();
        journal.save(&state).unwrap();
        drop(journal);
        let (journal, state) = Journal::open(path.clone()).unwrap();
        assert_eq!(state.positions["entry"].position.quantity, 25);
        assert_eq!(state.trades[0].pnl, -625.0);
        assert!(state.pending.is_empty());
        assert_eq!(state.positions["entry"].position.pnl, -625.0);
        let day = now.with_timezone(&Kolkata).date_naive();
        assert_eq!(state.daily_results(day), (-625.0, 0));
        let mut state = state;
        state.risk_halt_day = Some(day);
        journal.save(&state).unwrap();
        drop(journal);
        let (journal, persisted) = Journal::open(path.clone()).unwrap();
        assert_eq!(persisted.risk_halt_day, Some(day));
        drop(journal);
        std::fs::remove_file(path.with_extension("lock")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
