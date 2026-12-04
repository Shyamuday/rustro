use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::broker::{BrokerOrder, KotakClient, PaperTradingBroker};
use crate::{Instrument, OrderType, Result, Side, TradingError};

#[derive(Clone, Serialize, Deserialize)]
pub struct OrderIntent {
    pub tag: String,
    pub instrument: Instrument,
    pub side: Side,
    pub quantity: i32,
    pub limit: f64,
}

pub enum OrderManager {
    Paper(PaperTradingBroker),
    Live(Arc<KotakClient>),
}

impl OrderManager {
    pub fn new(broker: Arc<KotakClient>, paper: bool) -> Self {
        if paper {
            Self::paper()
        } else {
            Self::Live(broker)
        }
    }

    pub fn paper() -> Self {
        Self::Paper(PaperTradingBroker::new(true, 0.0))
    }

    /// The caller must record the intent before calling this method.
    pub async fn submit(&self, order: &OrderIntent) -> Result<Option<String>> {
        let Self::Live(broker) = self else {
            return Ok(None);
        };
        broker
            .submit_order(
                &order.instrument,
                order.side,
                order.quantity,
                order.limit,
                &order.tag,
            )
            .await
            .map(Some)
    }

    pub async fn reconcile(
        &self,
        order: &OrderIntent,
        id: Option<&str>,
    ) -> Result<Option<BrokerOrder>> {
        match self {
            Self::Paper(paper) => {
                let id = paper
                    .place_order(
                        order.instrument.symbol.clone(),
                        order.side,
                        order.quantity,
                        OrderType::Limit,
                        Some(order.limit),
                    )
                    .await?;
                let price = paper.get_fill_price(&id).await.ok_or_else(|| {
                    TradingError::RecoveryFailed("Paper execution missing fill".into())
                })?;
                Ok(Some(BrokerOrder {
                    id,
                    quantity: order.quantity,
                    average_price: Some(price),
                    terminal: true,
                }))
            }
            Self::Live(broker) => broker.find_order(id, &order.tag).await,
        }
    }
}
