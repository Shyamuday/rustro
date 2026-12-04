use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::broker::{BrokerOrder, KotakClient, Quote};
use crate::{Instrument, Result, Side};

#[derive(Clone, Serialize, Deserialize)]
pub struct OrderIntent {
    pub tag: String,
    pub instrument: Instrument,
    pub side: Side,
    pub quantity: i32,
    pub limit: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_fill: Option<PaperFill>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct PaperFill {
    quantity: i32,
    price: Option<f64>,
}

impl PaperFill {
    pub fn from_quote(quote: Quote, side: Side, quantity: i32, lot: i32, limit: f64) -> Self {
        if lot <= 0 || quantity <= 0 {
            return Self {
                quantity: 0,
                price: None,
            };
        }
        let executable = match side {
            Side::Buy => quote.ask.filter(|level| level.price <= limit),
            Side::Sell => quote.bid.filter(|level| level.price >= limit),
        };
        let fill = executable.and_then(|level| {
            let quantity = level.quantity.min(quantity) / lot * lot;
            (quantity > 0).then_some(Self {
                quantity,
                price: Some(level.price),
            })
        });
        fill.unwrap_or(Self {
            quantity: 0,
            price: None,
        })
    }
}

pub enum OrderManager {
    Paper,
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
        Self::Paper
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
            Self::Paper => {
                // Pending intents from before depth-based simulation used their recorded limit.
                let fill = order.paper_fill.unwrap_or(PaperFill {
                    quantity: order.quantity,
                    price: Some(order.limit),
                });
                Ok(Some(BrokerOrder {
                    id: format!("PAPER_{}", order.tag),
                    quantity: fill.quantity,
                    average_price: fill.price,
                    terminal: true,
                }))
            }
            Self::Live(broker) => broker.find_order(id, &order.tag).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::BookLevel;

    #[test]
    fn paper_ioc_respects_the_limit_and_quoted_lot_depth() {
        let quote = Quote {
            price: 100.0,
            bid: Some(BookLevel {
                price: 99.0,
                quantity: 75,
            }),
            ask: Some(BookLevel {
                price: 102.0,
                quantity: 44,
            }),
        };
        let fill = PaperFill::from_quote(quote, Side::Buy, 50, 25, 101.0);
        assert_eq!(fill.quantity, 0);
        let fill = PaperFill::from_quote(quote, Side::Buy, 50, 25, 102.0);
        assert_eq!(fill.quantity, 25);
        assert_eq!(fill.price, Some(102.0));
        let fill = PaperFill::from_quote(quote, Side::Sell, 50, 25, 99.0);
        assert_eq!(fill.quantity, 50);
        assert_eq!(fill.price, Some(99.0));
    }
}
