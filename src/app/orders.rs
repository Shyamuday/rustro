use std::sync::atomic::Ordering;

use chrono::Utc;
use chrono_tz::Asia::Kolkata;
use tracing::{error, info, warn};

use crate::orders::OrderIntent;
use crate::trading::journal::{OrderPurpose, PendingOrder, TradingState};
use crate::{Result, Side, TradingError};

use super::session::market_open;
use super::TradingApp;

impl TradingApp {
    pub(super) async fn queue(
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

    pub(super) async fn reconcile(&mut self) -> Result<()> {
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
