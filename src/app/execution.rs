use chrono::{NaiveDate, Utc};
use chrono_tz::Asia::Kolkata;
use tracing::{error, info, warn};

use crate::events::{Event, EventPayload, EventType};
use crate::orders::{OrderIntent, PaperFill};
use crate::risk::manager::position_budget;
use crate::strategy::BiasDirection;
use crate::trading::journal::OrderPurpose;
use crate::{Bar, Direction, Instrument, OptionType, Position, PositionStatus, Result, Side};

use super::scanner::expiry;
use super::TradingApp;

impl TradingApp {
    pub(super) async fn enter(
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

    pub(super) fn halt_for_day(&mut self, day: NaiveDate) -> Result<()> {
        if self.state.risk_halt_day == Some(day) {
            return Ok(());
        }
        let mut state = self.state.clone();
        state.risk_halt_day = Some(day);
        self.commit(state)
    }

    pub(super) async fn update_positions(&mut self, force_exit: Option<&str>) -> Result<bool> {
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
}

fn order_limit(quote: f64, tick: f64, side: Side, slippage: f64) -> f64 {
    let ticks = match side {
        Side::Buy => (quote * (1.0 + slippage) / tick + 1e-8).floor(),
        Side::Sell => (quote * (1.0 - slippage) / tick - 1e-8).ceil(),
    };
    ticks.max(1.0) * tick
}
