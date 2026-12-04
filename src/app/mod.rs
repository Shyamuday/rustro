//! Application orchestration for Rustro.

mod execution;
mod orders;
mod runtime;
mod scanner;
mod session;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::broker::KotakClient;
use crate::config::loader::validate_config;
use crate::events::EventBus;
use crate::orders::{OrderManager, OrderValidator};
use crate::trading::journal::{Journal, TradingState};
use crate::{Config, Result};

use scanner::MarketScanner;
use session::MarketTimes;

/// Application state for a single Kotak account and trading mode.
pub struct TradingApp {
    config: Arc<Config>,
    times: MarketTimes,
    broker: Arc<KotakClient>,
    orders: OrderManager,
    validator: OrderValidator,
    journal: Journal,
    state: TradingState,
    events: EventBus,
    scanner: MarketScanner,
    vix_breaker: bool,
    shutdown_requested: Arc<AtomicBool>,
}

impl TradingApp {
    /// Validates configuration and opens the account journal without placing orders.
    pub async fn new(config: Config) -> Result<Self> {
        validate_config(&config)?;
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
            scanner: MarketScanner::new(
                Arc::clone(&broker),
                PathBuf::from(format!("data/kotak_{mode}_{account}_bias.json")),
            ),
            orders: OrderManager::new(Arc::clone(&broker), config.enable_paper_trading),
            validator: OrderValidator::new(Arc::clone(&config)),
            broker,
            config,
            journal,
            state,
            events,
            vix_breaker: false,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        })
    }

    fn commit(&mut self, state: TradingState) -> Result<()> {
        self.journal.save(&state)?;
        self.state = state;
        Ok(())
    }
}
