use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Asia::Kolkata;
use serde::{Deserialize, Serialize};

use crate::broker::BrokerOrder;
use crate::orders::OrderIntent;
use crate::{Config, Instrument, Position, PositionStatus, Result, TradingError};

#[derive(Clone, Serialize, Deserialize)]
pub struct OpenPosition {
    pub instrument: Instrument,
    pub position: Position,
    pub exit_reason: Option<String>,
}

impl OpenPosition {
    pub fn mark(&mut self, price: f64, config: &Config) {
        let position = &mut self.position;
        position.current_price = price;
        let change = price - position.entry_price;
        position.pnl = change * f64::from(position.quantity);
        position.pnl_pct = 100.0 * change / position.entry_price;
        if config.use_trailing_stop
            && (position.trailing_active
                || position.pnl_pct >= 100.0 * config.trail_activate_pnl_pct)
        {
            position.trailing_active = true;
            let proposed = price * (1.0 - config.trail_gap_pct);
            position.trailing_stop = Some(position.trailing_stop.unwrap_or(proposed).max(proposed));
        }
        if self.exit_reason.is_some() {
            return;
        }
        self.exit_reason = if price <= position.stop_loss {
            Some("STOP_LOSS".into())
        } else if position.trailing_stop.is_some_and(|stop| price <= stop) {
            Some("TRAILING_STOP".into())
        } else if position.target.is_some_and(|target| price >= target) {
            Some("TARGET".into())
        } else {
            None
        };
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum OrderPurpose {
    Entry(Position),
    Exit { position_id: String, reason: String },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PendingOrder {
    pub order: OrderIntent,
    pub purpose: OrderPurpose,
    pub broker_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ClosedTrade {
    pub position_id: String,
    pub symbol: String,
    pub quantity: i32,
    pub price: f64,
    pub pnl: f64,
    pub reason: String,
    pub time: DateTime<Utc>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct TradingState {
    pub positions: BTreeMap<String, OpenPosition>,
    pub pending: BTreeMap<String, PendingOrder>,
    pub last_entry: BTreeMap<String, DateTime<Utc>>,
    pub trades: Vec<ClosedTrade>,
    #[serde(default)]
    pub risk_halt_day: Option<NaiveDate>,
}

impl TradingState {
    pub fn daily_results(&self, day: NaiveDate) -> (f64, usize) {
        let mut totals = BTreeMap::new();
        let mut closures = Vec::new();
        let mut pnl = 0.0;
        for trade in &self.trades {
            let total = totals.entry(&trade.position_id).or_insert(0.0);
            *total += trade.pnl;
            if trade.time.with_timezone(&Kolkata).date_naive() == day {
                pnl += trade.pnl;
            }
        }
        let mut finished = std::collections::BTreeSet::new();
        for trade in self.trades.iter().rev() {
            if trade.time.with_timezone(&Kolkata).date_naive() != day {
                continue;
            }
            if !self.positions.contains_key(&trade.position_id)
                && finished.insert(&trade.position_id)
            {
                closures.push(totals[&trade.position_id]);
            }
        }
        let losses = closures.into_iter().take_while(|pnl| *pnl < 0.0).count();
        (pnl, losses)
    }

    pub fn settle(
        &mut self,
        tag: &str,
        fill: &BrokerOrder,
        config: &Config,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let pending = self
            .pending
            .get(tag)
            .ok_or_else(|| TradingError::OrderNotFound(tag.into()))?;
        if !fill.terminal || fill.quantity < 0 || fill.quantity > pending.order.quantity {
            return Err(TradingError::RecoveryFailed(format!(
                "Invalid terminal fill for {tag}"
            )));
        }
        if fill.quantity > 0 {
            let price = fill
                .average_price
                .filter(|price| price.is_finite() && *price > 0.0)
                .ok_or_else(|| {
                    TradingError::RecoveryFailed(format!("Invalid fill price for {tag}"))
                })?;
            match &pending.purpose {
                OrderPurpose::Entry(position) => {
                    let mut position = position.clone();
                    position.quantity = fill.quantity;
                    position.entry_price = price;
                    position.entry_time = now;
                    position.entry_time_ms = now.timestamp_millis();
                    position.current_price = price;
                    position.stop_loss = price * (1.0 - config.option_stop_loss_pct);
                    position.status = PositionStatus::Open;
                    self.positions.insert(
                        position.position_id.clone(),
                        OpenPosition {
                            instrument: pending.order.instrument.clone(),
                            position,
                            exit_reason: None,
                        },
                    );
                }
                OrderPurpose::Exit {
                    position_id,
                    reason,
                } => {
                    let open = self
                        .positions
                        .get_mut(position_id)
                        .ok_or_else(|| TradingError::PositionNotFound(position_id.clone()))?;
                    if fill.quantity > open.position.quantity {
                        return Err(TradingError::RecoveryFailed(format!(
                            "Exit exceeds open quantity for {position_id}"
                        )));
                    }
                    let pnl = (price - open.position.entry_price) * f64::from(fill.quantity);
                    self.trades.push(ClosedTrade {
                        position_id: position_id.clone(),
                        symbol: open.position.symbol.clone(),
                        quantity: fill.quantity,
                        price,
                        pnl,
                        reason: reason.clone(),
                        time: now,
                    });
                    open.position.quantity -= fill.quantity;
                    open.position.pnl = (open.position.current_price - open.position.entry_price)
                        * f64::from(open.position.quantity);
                    if open.position.quantity == 0 {
                        self.positions.remove(position_id);
                    }
                }
            }
        }
        self.pending.remove(tag);
        Ok(())
    }
}

pub struct Journal {
    path: PathBuf,
    _lock: std::fs::File,
}

impl Journal {
    pub fn open(path: PathBuf) -> Result<(Self, TradingState)> {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(|error| {
            TradingError::RecoveryFailed(format!("Cannot lock trading journal: {error}"))
        })?;
        let state = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => TradingState::default(),
            Err(error) => return Err(error.into()),
        };
        Ok((Self { path, _lock: lock }, state))
    }

    pub fn save(&self, state: &TradingState) -> Result<()> {
        save_json(&self.path, state)
    }
}

pub fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temporary)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::OrderManager;
    use crate::{OptionType, Side};

    #[tokio::test]
    async fn paper_orders_and_partial_exits_survive_journal_reopen() {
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
        let config: Config = toml::from_str(include_str!("../../config.toml")).unwrap();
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
