/// Main entry point for the trading bot
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{error, info, warn};
use tracing_subscriber;
use chrono::Timelike;

use rustro::{
    broker::{AngelOneClient, AngelWebSocket, InstrumentCache, PaperTradingBroker, TokenExtractor, TokenManager},
    config::load_config,
    data::{ConcurrentBarStore, HistoricalDataSync, MultiBarAggregator},
    error::{Result, TradingError},
    events::{Event, EventBus, EventPayload, EventType},
    orders::{OrderManager, OrderValidator},
    positions::PositionManager,
    risk::RiskManager,
    strategy::{adx_strategy::EntrySignal, AdxStrategy, BiasDirection, DailyBias, DailyBiasCalculator, HourlyCrossoverMonitor},
    time::{get_market_timings, holidays::is_trading_day as is_trading_day_with_holidays},
    trading::PremarketSelector,
    utils::{calculate_days_to_expiry, generate_idempotency_key, is_in_entry_window},
    types::Bar,
    Config, Direction, OrderType, OptionType, Position, PositionStatus, Side,
};

/// Application state
pub struct TradingApp {
    config: Arc<Config>,
    event_bus: Arc<EventBus>,
    token_manager: Arc<TokenManager>,
    broker_client: Arc<AngelOneClient>,
    paper_broker: Option<Arc<PaperTradingBroker>>,
    websocket: Option<Arc<AngelWebSocket>>,
    bar_aggregator: Arc<MultiBarAggregator>,
    instrument_cache: Arc<InstrumentCache>,
    token_extractor: Arc<TokenExtractor>,
    _order_validator: Arc<OrderValidator>,
    strategy: Arc<AdxStrategy>,
    order_manager: Arc<OrderManager>,
    position_manager: Arc<PositionManager>,
    risk_manager: Arc<RiskManager>,
    
    // Hybrid strategy components
    daily_bias_calculator: Arc<DailyBiasCalculator>,
    premarket_selector: Arc<PremarketSelector>,
    hourly_crossover: Arc<HourlyCrossoverMonitor>,
    
    // Bar stores
    daily_bars: Arc<ConcurrentBarStore>,
    hourly_bars: Arc<ConcurrentBarStore>,
    
    // Historical data sync
    historical_sync: Arc<HistoricalDataSync>,
    
    // State
    session_uuid: String,
    trading_symbols: Arc<RwLock<Vec<(String, String)>>>, // (symbol, token) pairs
    daily_biases: Arc<RwLock<Vec<DailyBias>>>,
    trade_candidates: Arc<RwLock<Vec<DailyBias>>>, // Stocks with opposite trends (candidates)
    daily_analysis_done: Arc<RwLock<bool>>,
    last_hourly_check: Arc<RwLock<Option<chrono::DateTime<chrono::Utc>>>>,
    shutdown: Arc<RwLock<bool>>,
}

impl TradingApp {
    pub async fn new(config_path: &str) -> Result<Self> {
        // Initialize logging
        tracing_subscriber::fmt()
            .with_env_filter("rustro=info")
            .init();
        
        info!("🚀 Starting Rustro Trading Bot...");
        
        // Load configuration
        let config = Arc::new(load_config(config_path)?);
        info!("✅ Configuration loaded");
        
        // Create data directory
        tokio::fs::create_dir_all("data").await.ok();
        
        // Create event bus
        let event_bus = Arc::new(EventBus::new("data/events.jsonl".to_string()));
        event_bus.start_processing().await;
        
        event_bus.publish(Event::new(
            EventType::LogInitialized,
            EventPayload::LogInitialized {
                log_level: config.log_level.clone(),
            },
        )).await?;
        
        // Create token manager
        let token_manager = Arc::new(TokenManager::new("data/tokens.json".to_string()));
        
        // Create broker client
        let broker_client = Arc::new(AngelOneClient::new(
            Arc::clone(&token_manager),
            config.angel_one_client_code.clone(),
            config.angel_one_password.clone(),
            config.angel_one_mpin.clone(),
            config.angel_one_totp_secret.clone(),
            config.angel_one_api_key.clone(),
        ));
        
        // Create paper trading broker if enabled
        let paper_broker = if config.enable_paper_trading {
            info!("📝 Paper trading mode ENABLED");
            Some(Arc::new(PaperTradingBroker::new(true, 5.0))) // Auto-fill with 5bps slippage
        } else {
            info!("💰 Live trading mode");
            None
        };
        
        // Create WebSocket client (optional - can use REST fallback)
        let websocket = if !config.enable_paper_trading {
            info!("📡 WebSocket enabled for real-time data");
            Some(Arc::new(AngelWebSocket::new(Arc::clone(&token_manager))))
        } else {
            info!("📝 Paper mode - WebSocket disabled");
            None
        };
        
        // Create bar aggregator
        let bar_aggregator = Arc::new(MultiBarAggregator::new(Arc::clone(&event_bus)));
        
        // Create instrument cache
        let instrument_cache = Arc::new(InstrumentCache::new(Arc::clone(&broker_client)));
        
        // Create token extractor
        let token_extractor = Arc::new(TokenExtractor::new(Vec::new())); // Will be updated after instrument download
        
        // Create order validator
        let _order_validator = Arc::new(OrderValidator::new(Arc::clone(&config)));
        
        // Create managers
        let strategy = Arc::new(AdxStrategy::new(Arc::clone(&config)));
        let order_manager = Arc::new(OrderManager::new(
            Arc::clone(&broker_client),
            Arc::clone(&event_bus),
            Arc::clone(&config),
        ));
        let position_manager = Arc::new(PositionManager::new(
            Arc::clone(&event_bus),
            Arc::clone(&config),
        ));
        let risk_manager = Arc::new(RiskManager::new(
            Arc::clone(&event_bus),
            Arc::clone(&config),
            Arc::clone(&position_manager),
        ));
        
        // Create hybrid strategy components
        let daily_bias_calculator = Arc::new(DailyBiasCalculator::new(
            config.daily_adx_period,
            config.daily_adx_threshold,
        ));
        let premarket_selector = Arc::new(PremarketSelector::new(Arc::clone(&token_extractor)));
        let hourly_crossover = Arc::new(HourlyCrossoverMonitor::new(
            config.hourly_adx_period,
            config.hourly_adx_threshold,
        ));
        
        // Bar stores will be created dynamically per symbol
        // For now, create placeholder stores (will be replaced with multi-symbol support)
        let daily_bars = Arc::new(ConcurrentBarStore::new(
            "PLACEHOLDER".to_string(),
            "1d".to_string(),
            PathBuf::from("data/bars_placeholder_daily.jsonl"),
            100,
        ));
        
        let hourly_bars = Arc::new(ConcurrentBarStore::new(
            "PLACEHOLDER".to_string(),
            "1h".to_string(),
            PathBuf::from("data/bars_placeholder_hourly.jsonl"),
            500,
        ));
        
        // Create historical data sync
        let historical_sync = Arc::new(HistoricalDataSync::new(
            Arc::clone(&broker_client),
            Arc::clone(&instrument_cache),
            Arc::clone(&daily_bars),
            Arc::clone(&hourly_bars),
            Arc::clone(&config),
        ));
        
        let session_uuid = uuid::Uuid::new_v4().to_string();
        
        Ok(TradingApp {
            config,
            event_bus,
            token_manager,
            broker_client,
            paper_broker,
            websocket,
            bar_aggregator,
            instrument_cache,
            token_extractor,
            _order_validator,
            strategy,
            order_manager,
            position_manager,
            risk_manager,
            daily_bias_calculator,
            premarket_selector,
            hourly_crossover,
            daily_bars,
            hourly_bars,
            historical_sync,
            session_uuid,
            trading_symbols: Arc::new(RwLock::new(Vec::new())),
            daily_biases: Arc::new(RwLock::new(Vec::new())),
            trade_candidates: Arc::new(RwLock::new(Vec::new())),
            daily_analysis_done: Arc::new(RwLock::new(false)),
            last_hourly_check: Arc::new(RwLock::new(None)),
            shutdown: Arc::new(RwLock::new(false)),
        })
    }
    
    /// Setup event subscriptions for auto-triggering
    async fn setup_event_subscriptions(&self) {
        info!("📡 Setting up event subscriptions...");
        
        // Subscribe BarReady → Check for hourly crossover
        let hourly_crossover = Arc::clone(&self.hourly_crossover);
        let daily_biases = Arc::clone(&self.daily_biases);
        let event_bus = Arc::clone(&self.event_bus);
        
        self.event_bus.subscribe(
            EventType::BarReady,
            Arc::new(move |event| {
                let hourly_crossover = Arc::clone(&hourly_crossover);
                let daily_biases = Arc::clone(&daily_biases);
                let event_bus = Arc::clone(&event_bus);
                
                Box::pin(async move {
                    if let EventPayload::BarReady { symbol, timeframe, .. } = &event.payload {
                        if timeframe == "1h" {
                            info!("⏰ Hourly bar ready for {}, checking crossovers...", symbol);
                            
                            // Check crossovers for all biased underlyings
                            let biases = daily_biases.read().await;
                            for bias in biases.iter() {
                                if bias.bias == BiasDirection::NoTrade {
                                    continue;
                                }
                                
                                if let Ok(Some(signal)) = hourly_crossover.check_crossover(
                                    &bias.underlying,
                                    &bias.spot_token,
                                    bias.bias,
                                ).await {
                                    // Save crossover signal to JSON
                                    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
                                    let signal_file = format!("data/crossover_signal_{}_{}.json", 
                                                             signal.underlying, timestamp);
                                    if let Ok(signal_json) = serde_json::to_string_pretty(&signal) {
                                        let _ = tokio::fs::write(&signal_file, &signal_json).await;
                                        info!("💾 Saved crossover signal to: {}", signal_file);
                                    }
                                    
                                    // Also append to daily signals log
                                    let daily_signals_file = format!("data/crossover_signals_{}.jsonl", 
                                                                    chrono::Utc::now().format("%Y%m%d"));
                                    if let Ok(signal_json) = serde_json::to_string(&signal) {
                                        use tokio::io::AsyncWriteExt;
                                        if let Ok(mut file) = tokio::fs::OpenOptions::new()
                                            .create(true)
                                            .append(true)
                                            .open(&daily_signals_file)
                                            .await 
                                        {
                                            let _ = file.write_all(format!("{}\n", signal_json).as_bytes()).await;
                                        }
                                    }
                                    
                                    // Publish SignalGenerated event
                                    let _ = event_bus.publish(Event::new(
                                        EventType::SignalGenerated,
                                        EventPayload::SignalGenerated {
                                            symbol: signal.underlying.clone(),
                                            underlying: signal.underlying.clone(),
                                            direction: match signal.direction {
                                                BiasDirection::CE => Direction::CE,
                                                BiasDirection::PE => Direction::PE,
                                                BiasDirection::NoTrade => Direction::NoTrade,
                                            },
                                            strike: 0, // Will be filled by premarket selector
                                            option_type: match signal.direction {
                                                BiasDirection::CE => OptionType::CE,
                                                BiasDirection::PE => OptionType::PE,
                                                BiasDirection::NoTrade => OptionType::CE,
                                            },
                                            side: Side::Buy,
                                            reason: format!("Hourly crossover aligned with daily bias"),
                                            underlying_ltp: signal.close_price,
                                            option_ltp: 0.0,
                                            vix: 0.0,
                                        },
                                    )).await;
                                }
                            }
                        }
                    }
                    Ok(())
                })
            }),
        ).await;
        
        info!("✅ Event subscriptions configured");
    }
    
    /// Start the trading bot
    pub async fn run(&self) -> Result<()> {
        info!("🏁 Trading bot starting main loop...");
        
        // Setup graceful shutdown handler
        self.setup_shutdown_handler().await;
        
        // Setup event subscriptions
        self.setup_event_subscriptions().await;
        
        // Initialize session (authenticate)
        self.initialize_session().await?;
        
        // Main trading loop
        loop {
            // Check shutdown flag
            {
                let shutdown = self.shutdown.read().await;
                if *shutdown {
                    info!("🛑 Shutdown signal received");
                    break;
                }
            }
            
            let now = chrono::Utc::now();
            let today = now.date_naive();
            
            // Check if today is a trading day (includes NSE holidays)
            if !is_trading_day_with_holidays(today) {
                info!("📅 Today is not a trading day (weekend or holiday) - waiting");
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
                continue;
            }
            
            // Check if market is open
            let (market_open, market_close) = get_market_timings(now);
            
            if now < market_open {
                let wait_secs = (market_open - now).num_seconds().max(0) as u64;
                info!("⏰ Market opens at {} IST - waiting {} minutes", 
                      market_open.format("%H:%M:%S"),
                      wait_secs / 60);
                tokio::time::sleep(tokio::time::Duration::from_secs(wait_secs.min(300))).await;
                continue;
            }
            
            if now >= market_close {
                info!("🌙 Market closed for the day");
                // Reset for next day
                self.end_of_day_sequence().await?;
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
                continue;
            }
            
            // Market is OPEN - run trading cycle
            if let Err(e) = self.run_trading_cycle().await {
                error!("❌ Trading cycle error: {} ({})", e, e.error_code());
                
                if e.is_fatal() {
                    error!("💀 Fatal error - initiating shutdown");
                    break;
                }
                
                if e.requires_exit() {
                    warn!("⚠️  Risk event requires position exit");
                    let _ = self.position_manager.close_all_positions(e.to_string()).await;
                }
            }
            
            // Sleep before next cycle (1 minute intervals)
            tokio::time::sleep(tokio::time::Duration::from_secs(60)).await;
        }
        
        // Shutdown sequence
        self.shutdown_sequence().await?;
        
        Ok(())
    }
    
    /// Start tick processing loop
    async fn start_tick_processing(&self) {
        if let Some(ws) = &self.websocket {
            let rx = ws.get_tick_receiver();
            let aggregator = Arc::clone(&self.bar_aggregator);
            
            tokio::spawn(async move {
                let mut rx = rx.write().await;
                
                while let Some(tick) = rx.recv().await {
                    // Process tick through bar aggregators
                    if let Err(e) = aggregator.process_tick(tick).await {
                        error!("Error processing tick: {}", e);
                    }
                }
                
                warn!("Tick processing loop ended");
            });
            
            info!("✅ Tick processing loop started");
        }
    }
    
    /// Initialize session (authentication, data loading)
    async fn initialize_session(&self) -> Result<()> {
        info!("🔐 Initializing session...");
        
        // Try to load existing tokens
        match self.token_manager.load_from_file().await {
            Ok(_) => {
                if self.token_manager.is_valid().await {
                    info!("✅ Valid tokens loaded from file");
                    let tokens = self.token_manager.get_tokens().await.unwrap();
                    info!("🔑 Tokens expire at: {}", tokens.jwt_expiry);
                } else {
                    info!("🔄 Tokens expired - logging in");
                    self.broker_client.login().await?;
                }
            }
            Err(_) => {
                info!("🆕 No tokens found - logging in");
                self.broker_client.login().await?;
            }
        }
        
        self.event_bus.publish(Event::new(
            EventType::BrokerClientReady,
            EventPayload::BrokerClientReady {
                session_id: self.session_uuid.clone(),
            },
        )).await?;
        
        // Initialize instrument cache (load from JSON or download if needed)
        info!("📥 Initializing instrument cache...");
        self.instrument_cache.initialize().await?;
        
        self.event_bus.publish(Event::new(
            EventType::InstrumentMasterDownloaded,
            EventPayload::InstrumentMasterDownloaded {
                instrument_count: self.instrument_cache.size().await,
                file_path: "data/instrument_cache.json".to_string(),
            },
        )).await?;
        
        // Get all instruments and create token extractor
        info!("🔍 Getting all instruments from cache...");
        let instruments = self.instrument_cache.get_all_instruments().await;
        let token_extractor = TokenExtractor::new(instruments);
        
        // Get all F&O stocks (stocks with futures and options)
        info!("📋 Filtering F&O stocks from instrument cache...");
        let fno_stocks = token_extractor.get_all_fno_stocks();
        info!("✅ Found {} F&O stocks", fno_stocks.len());
        
        // Extract spot tokens for all F&O stocks and filter valid ones
        info!("🔍 Extracting spot tokens for F&O stocks...");
        let mut trading_symbols = Vec::new();
        let mut valid_count = 0;
        let mut invalid_count = 0;
        
        for (idx, stock) in fno_stocks.iter().enumerate() {
            if idx % 20 == 0 && idx > 0 {
                info!("   Progress: {}/{} stocks processed", idx, fno_stocks.len());
            }
            
            let asset_tokens = token_extractor.extract_asset_tokens(stock);
            
            // Only include stocks with valid spot tokens
            if let Some(ref spot_token) = asset_tokens.spot_token {
                trading_symbols.push((stock.clone(), spot_token.clone()));
                valid_count += 1;
                if valid_count <= 10 || idx < 10 {
                    info!("  ✓ {}: {}", stock, spot_token);
                }
            } else {
                invalid_count += 1;
                if invalid_count <= 5 {
                    warn!("  ⚠️  {}: No spot token found (skipped)", stock);
                }
            }
        }
        
        info!("✅ Extracted {} valid F&O stocks ({} skipped)", valid_count, invalid_count);
        
        // Filter symbols based on config (if specified)
        if !self.config.trading_symbols.is_empty() {
            info!("🔍 Filtering by configured symbols...");
            let configured_symbols: std::collections::HashSet<String> = 
                self.config.trading_symbols.iter().cloned().collect();
            
            trading_symbols.retain(|(symbol, _)| configured_symbols.contains(symbol));
            info!("✅ Filtered to {} configured symbols", trading_symbols.len());
        }
        
        if trading_symbols.is_empty() {
            return Err(TradingError::ConfigError(
                format!("No valid F&O stocks found with spot tokens. Found {} F&O stocks but none had valid spot tokens.", fno_stocks.len())
            ));
        }
        
        info!("✅ Loaded {} trading symbols from F&O stocks", trading_symbols.len());
        
        // Store trading symbols
        {
            let mut symbols = self.trading_symbols.write().await;
            *symbols = trading_symbols.clone();
        }
        
        // Connect WebSocket if available
        if let Some(ws) = &self.websocket {
            match ws.connect().await {
                Ok(_) => {
                    // Subscribe to all trading symbols
                    let tokens: Vec<String> = trading_symbols.iter().map(|(_, token)| token.clone()).collect();
                    ws.subscribe(tokens, "NFO").await?;
                    
                    // Start tick processing loop
                    self.start_tick_processing().await;
                    
                    info!("✅ WebSocket connected and subscribed to {} symbols", trading_symbols.len());
                }
                Err(e) => {
                    warn!("⚠️  WebSocket connection failed: {} - using REST fallback", e);
                }
            }
        }
        
        // Step 1: Sync historical data for all trading symbols if needed
        info!("📊 Checking historical data for all trading symbols...");
        let symbols = self.trading_symbols.read().await.clone();
        
        for (symbol, token) in &symbols {
            info!("📊 Checking data for {}...", symbol);
            
            // Note: For now, we skip historical sync as it's designed for single symbol
            // In production, you'd want to sync data for each symbol individually
            // or implement multi-symbol historical sync
            info!("  ℹ️  Historical sync for {} will be done on-demand", symbol);
        }
        
        info!("✅ Historical data check completed for {} symbols", symbols.len());
        
        // Step 2: Publish DataReady event for all symbols
        let symbols = self.trading_symbols.read().await.clone();
        for (symbol, _) in &symbols {
            self.event_bus.publish(Event::new(
                EventType::DataReady,
                EventPayload::DataReady {
                    symbol: symbol.clone(),
                    daily_bars_count: 0, // Will be populated on-demand
                    hourly_bars_count: 0, // Will be populated on-demand
                    data_sufficient: true, // Assume sufficient for now
                },
            )).await?;
        }
        
        info!("✅ Data ready for {} symbols", symbols.len());
        
        info!("✅ Session initialized successfully");
        Ok(())
    }
    
    /// Check if we need to sync historical data
    async fn needs_data_sync(&self) -> bool {
        !self.has_sufficient_data().await
    }
    
    /// Check if we have sufficient data for analysis
    async fn has_sufficient_data(&self) -> bool {
        // Check if we have enough daily bars (need at least daily_adx_period)
        let daily_count = self.daily_bars.total_count().await;
        if daily_count < self.config.daily_adx_period as usize {
            info!("📊 Insufficient daily bars: have {}, need {}", daily_count, self.config.daily_adx_period);
            return false;
        }
        
        // Check if we have enough hourly bars (need at least hourly_adx_period)
        let hourly_count = self.hourly_bars.total_count().await;
        if hourly_count < self.config.hourly_adx_period as usize {
            info!("📊 Insufficient hourly bars: have {}, need {}", hourly_count, self.config.hourly_adx_period);
            return false;
        }
        
        info!("✅ Sufficient data: {} daily bars, {} hourly bars", daily_count, hourly_count);
        true
    }
    
    /// Run one trading cycle
    async fn run_trading_cycle(&self) -> Result<()> {
        let now = chrono::Utc::now();
        let now_ist = now.with_timezone(&chrono_tz::Asia::Kolkata);
        
        // Step 1: Fetch latest data
        self.fetch_and_update_bars().await?;
        
        // Step 2: Verify data is still sufficient (should be ready from initialization)
        if !self.has_sufficient_data().await {
            warn!("⚠️  Data became insufficient - waiting for data sync...");
            // Data sync would be done per-symbol in production
            info!("⚠️  Data sync needed - skipping this cycle");
            return Ok(());
        }
        
        // Step 3: Daily analysis (runs once at 9:30 AM)
        if now_ist.hour() >= 9 && now_ist.minute() >= 30 {
            let daily_done = self.daily_analysis_done.read().await;
            if !*daily_done {
                drop(daily_done);
                if let Err(e) = self.run_daily_analysis().await {
                    warn!("⚠️  Daily analysis failed: {}", e);
                }
            }
        }
        
        // Step 4: Hourly analysis (runs every hour after bar completes)
        if now_ist.minute() >= 15 {
            let last_check = self.last_hourly_check.read().await;
            let should_run = match *last_check {
                None => true,
                Some(last_time) => {
                    let diff = (now - last_time).num_minutes();
                    diff >= 60 // Run if 60+ minutes since last check
                }
            };
            
            if should_run {
                drop(last_check);
                if let Err(e) = self.run_hourly_analysis().await {
                    warn!("⚠️  Hourly analysis failed: {}", e);
                }
            }
        }
        
        // Step 5: Update open positions
        self.update_positions().await?;
        
        // Step 6: Check EOD exit (3:20 PM)
        if now_ist.hour() == 15 && now_ist.minute() >= 20 {
            self.eod_exit_positions().await?;
        }
        
        Ok(())
    }
    
    /// Fetch latest bars from broker
    async fn fetch_and_update_bars(&self) -> Result<()> {
        // Get trading symbols
        let symbols = self.trading_symbols.read().await.clone();
        
        // Fetch hourly bars for each symbol
        for (symbol, token) in symbols {
            let to_date = chrono::Utc::now();
            let from_date = to_date - chrono::Duration::hours(2); // Last 2 hours
            
            match self.broker_client.get_candles(&token, "ONE_HOUR", from_date, to_date).await {
                Ok(bars) => {
                    let bars_count = bars.len();
                    if !bars.is_empty() {
                        info!("📊 Fetched {} hourly bars for {}", bars_count, symbol);
                        // Note: Bar storage would need to be per-symbol in production
                        // For now, we just log the data
                    }
                }
                Err(e) => {
                    warn!("⚠️  Failed to fetch hourly bars for {}: {}", symbol, e);
                }
            }
        }
        
        Ok(())
    }
    
    /// Run daily direction analysis for all F&O stocks
    async fn run_daily_analysis(&self) -> Result<()> {
        use std::collections::HashMap;
        use chrono::Duration;
        
        info!("📊 Running daily bias calculation for all trading symbols...");
        
        let symbols = self.trading_symbols.read().await.clone();
        
        // Validate: Need at least some symbols to process
        if symbols.is_empty() {
            warn!("⚠️  No trading symbols configured. Cannot run daily analysis.");
            warn!("   Symbols are loaded from F&O stock filtering during initialization.");
            return Ok(()); // Not an error, just nothing to do
        }
        
        info!("   Processing {} symbols", symbols.len());
        let mut all_biases: Vec<DailyBias> = Vec::new();
        let mut daily_bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
        let mut hourly_bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
        
        let to_date = chrono::Utc::now();
        let from_daily = to_date - Duration::days(90); // 3 months
        let from_hourly = to_date - Duration::days(90); // 3 months
        
        // Step 1: Download daily and hourly data for all symbols
        info!("📥 Downloading historical data for {} symbols...", symbols.len());
        for (idx, (symbol, token)) in symbols.iter().enumerate() {
            if idx % 10 == 0 && idx > 0 {
                info!("   Progress: {}/{} symbols", idx, symbols.len());
            }
            
            // Download daily bars
            match self.broker_client.get_candles(token, "ONE_DAY", from_daily, to_date).await {
                Ok(bars) => {
                    if bars.len() >= self.config.daily_adx_period as usize {
                        daily_bars_map.insert(token.clone(), bars);
                    } else {
                        warn!("{}: Insufficient daily bars ({})", symbol, bars.len());
                    }
                }
                Err(e) => {
                    warn!("{}: Failed to download daily bars: {}", symbol, e);
                }
            }
            
            // Small delay to avoid rate limiting
            tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
            
            // Download hourly bars
            match self.broker_client.get_candles(token, "ONE_HOUR", from_hourly, to_date).await {
                Ok(bars) => {
                    if bars.len() >= self.config.hourly_adx_period as usize {
                        hourly_bars_map.insert(token.clone(), bars);
                    }
                }
                Err(e) => {
                    warn!("{}: Failed to download hourly bars: {}", symbol, e);
                }
            }
            
            // Small delay to avoid rate limiting
            tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
        }
        
        info!("✅ Downloaded data: {} daily, {} hourly", daily_bars_map.len(), hourly_bars_map.len());
        
        // Step 2: Calculate daily bias for all symbols
        info!("🧮 Calculating daily bias...");
        for (symbol, token) in &symbols {
            if let Some(daily_bars) = daily_bars_map.get(token) {
                if let Some(bias) = self.daily_bias_calculator.calculate_bias(
                    symbol,
                    token,
                    daily_bars,
                ) {
                    all_biases.push(bias);
                }
            }
        }
        
        info!("✅ Calculated daily bias for {} symbols", all_biases.len());
        
        // Step 3: Find opposite trend candidates (daily bullish but hourly bearish, or vice versa)
        info!("🔍 Finding opposite trend candidates...");
        let candidates = DailyBiasCalculator::find_opposite_trend_candidates(
            &all_biases,
            &hourly_bars_map,
            self.config.hourly_adx_period,
            self.config.hourly_adx_threshold,
        );
        
        // Step 4: Store results
        {
            let mut biases = self.daily_biases.write().await;
            *biases = all_biases.clone();
        }
        
        {
            let mut candidates_store = self.trade_candidates.write().await;
            *candidates_store = candidates.clone();
        }
        
        info!("✅ Found {} trade candidates (opposite trends)", candidates.len());
        
        // Step 5: Save biases to JSON
        if !all_biases.is_empty() {
            let daily_bias_file = format!("data/daily_bias_{}.json", chrono::Utc::now().format("%Y%m%d"));
            let bias_json = serde_json::to_string_pretty(&all_biases)?;
            tokio::fs::write(&daily_bias_file, &bias_json).await?;
            info!("💾 Saved daily biases to: {}", daily_bias_file);
        }
        
        // Save candidates
        if !candidates.is_empty() {
            let candidates_file = format!("data/trade_candidates_{}.json", chrono::Utc::now().format("%Y%m%d"));
            let candidates_json = serde_json::to_string_pretty(&candidates)?;
            tokio::fs::write(&candidates_file, &candidates_json).await?;
            info!("💾 Saved trade candidates to: {}", candidates_file);
        }
        
        let mut done = self.daily_analysis_done.write().await;
        *done = true;
        
        info!("✅ Daily analysis completed:");
        info!("   - Total symbols analyzed: {}", all_biases.len());
        info!("   - Trade candidates: {}", candidates.len());
        Ok(())
    }
    
    /// Run hourly alignment check and entry logic
    async fn run_hourly_analysis(&self) -> Result<()> {
        info!("🔍 Running hourly analysis...");
        
        let hourly_bars_vec = self.hourly_bars.get_recent(30).await?;
        
        if hourly_bars_vec.len() < self.config.hourly_adx_period {
            warn!("⚠️  Insufficient hourly bars for analysis");
            return Ok(());
        }
        
        // Check alignment
        let aligned = self.strategy.analyze_hourly(&hourly_bars_vec).await?;
        
        if !aligned {
            info!("❌ Hourly not aligned with daily");
            let mut last_check = self.last_hourly_check.write().await;
            *last_check = Some(chrono::Utc::now());
            return Ok(());
        }
        
        // Check if we're in entry window
        let now = chrono::Utc::now();
        if !is_in_entry_window(now, &self.config.entry_window_start, &self.config.entry_window_end) {
            info!("⏰ Outside entry window");
            let mut last_check = self.last_hourly_check.write().await;
            *last_check = Some(chrono::Utc::now());
            return Ok(());
        }
        
        // Pre-entry risk check
        if let Err(e) = self.risk_manager.pre_entry_risk_check().await {
            warn!("⚠️  Risk check failed: {}", e);
            let mut last_check = self.last_hourly_check.write().await;
            *last_check = Some(chrono::Utc::now());
            return Ok(());
        }
        
        // Get current VIX (placeholder - would fetch from broker)
        let vix = self.risk_manager.get_current_vix().await.unwrap_or(20.0);
        
        // Get underlying LTP (placeholder - would fetch from broker)
        let underlying_ltp = 19500.0; // Placeholder
        
        // Evaluate entry
        if let Some(signal) = self.strategy.evaluate_entry(&hourly_bars_vec, underlying_ltp, vix).await? {
            info!("🎯 Entry signal generated!");
            self.execute_entry(signal).await?;
        }
        
        let mut last_check = self.last_hourly_check.write().await;
        *last_check = Some(chrono::Utc::now());
        
        Ok(())
    }
    
    /// Execute entry based on signal
    async fn execute_entry(&self, signal: EntrySignal) -> Result<()> {
        info!("📈 Executing entry: {:?} @ {}", signal.option_type, signal.strike);
        
        // Calculate position size
        let vix = self.risk_manager.get_current_vix().await.unwrap_or(20.0);
        let dte = calculate_days_to_expiry(chrono::Utc::now());
        let quantity = self.risk_manager.calculate_position_size(1_000_000.0, vix, dte);
        
        // Get underlying symbol (would come from signal in production)
        let underlying = "NIFTY"; // Placeholder - should come from signal
        
        // Generate idempotency key
        let idempotency_key = generate_idempotency_key(&[
            &self.session_uuid,
            underlying,
            signal.option_type.as_str(),
            &signal.strike.to_string(),
            &chrono::Utc::now().timestamp_millis().to_string(),
        ]);
        
        // Get actual token and symbol from instrument cache
        let (token, symbol) = self.instrument_cache
            .find_option_token(underlying, signal.strike, signal.option_type, None)
            .await?;
        
        info!("📍 Using instrument: {} (token: {})", symbol, token);
        
        // Placeholder option price
        let option_price = 125.0;
        
        let order_id: String;
        let filled_price: f64;

        if self.config.enable_paper_trading {
            if let Some(paper_broker) = &self.paper_broker {
                // Use paper trading broker
                order_id = paper_broker.place_order(
                    symbol.clone(),
                    signal.side,
                    quantity,
                    OrderType::Limit, // Assuming Limit for paper trades
                    Some(option_price),
                ).await?;
                filled_price = paper_broker.get_fill_price(&order_id).await.unwrap_or(option_price);
                info!("📝 [PAPER] Order executed: {} @ {:.2}", order_id, filled_price);
            } else {
                return Err(TradingError::ConfigError("Paper trading enabled but broker not initialized".to_string()));
            }
        } else {
            // Use live order manager
            order_id = self.order_manager.place_order(
                symbol.clone(),
                token.to_string(),
                signal.side,
                quantity,
                option_price,
                idempotency_key.clone(),
            ).await?;
            // In a live scenario, you would wait for a fill event.
            // For now, we assume it's filled at the requested price.
            filled_price = option_price;
            info!("✅ Live order placed: {}", order_id);
        }

        // Create and open the position with the correct fill price
        let position = Position {
            position_id: order_id.clone(),
            symbol,
            underlying: underlying.to_string(),
            strike: signal.strike,
            option_type: signal.option_type,
            side: signal.side,
            quantity,
            entry_price: filled_price, // Use the actual filled price
            entry_time: chrono::Utc::now(),
            entry_time_ms: chrono::Utc::now().timestamp_millis(),
            underlying_entry: signal.underlying_ltp,
            stop_loss: filled_price * (1.0 - self.config.option_stop_loss_pct),
            target: None,
            trailing_stop: None,
            trailing_active: false,
            current_price: filled_price,
            pnl: 0.0,
            pnl_pct: 0.0,
            status: PositionStatus::Open,
            entry_reason: signal.reason,
            idempotency_key,
        };

        self.position_manager.open_position(position.clone()).await?;
        
        // Save position to JSON
        let position_file = format!("data/position_{}_{}.json", 
                                   position.symbol, 
                                   chrono::Utc::now().format("%Y%m%d_%H%M%S"));
        let position_json = serde_json::to_string_pretty(&position)?;
        tokio::fs::write(&position_file, &position_json).await?;
        info!("💾 Saved position to: {}", position_file);
        
        // Append to daily positions log
        let daily_positions_file = format!("data/positions_{}.jsonl", 
                                          chrono::Utc::now().format("%Y%m%d"));
        let position_json_line = serde_json::to_string(&position)?;
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&daily_positions_file)
            .await?;
        file.write_all(format!("{}\n", position_json_line).as_bytes()).await?;
        
        Ok(())
    }
    
    /// Update open positions with current prices
    async fn update_positions(&self) -> Result<()> {
        let positions = self.position_manager.get_open_positions().await;
        
        for position in positions {
            // Fetch current price from broker (real-time LTP)
            let current_price = match self.broker_client.get_ltp(&position.symbol).await {
                Ok(price) => price,
                Err(e) => {
                    warn!("⚠️  Failed to get LTP for {}: {} - skipping update", position.symbol, e);
                    continue; // Skip this position if price fetch fails
                }
            };
            
            // Update position with real price
            if let Some(exit_reason) = self.position_manager.update_position(
                &position.position_id,
                current_price,
            ).await? {
                // Exit signal generated
                info!("🚪 Exit signal for {}: {}", position.position_id, exit_reason);
                
                // Close position
                self.position_manager.close_position(
                    &position.position_id,
                    current_price,
                    exit_reason.clone(),
                ).await?;
                
                // Save closed position to JSON
                if let Some(closed_position) = self.position_manager.get_position(&position.position_id).await {
                    let exit_file = format!("data/exit_{}_{}.json", 
                                          closed_position.symbol,
                                          chrono::Utc::now().format("%Y%m%d_%H%M%S"));
                    let exit_json = serde_json::to_string_pretty(&closed_position)?;
                    tokio::fs::write(&exit_file, &exit_json).await?;
                    info!("💾 Saved exit to: {}", exit_file);
                    
                    // Append to daily exits log
                    let daily_exits_file = format!("data/exits_{}.jsonl", 
                                                  chrono::Utc::now().format("%Y%m%d"));
                    let exit_json_line = serde_json::to_string(&closed_position)?;
                    use tokio::io::AsyncWriteExt;
                    let mut file = tokio::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&daily_exits_file)
                        .await?;
                    file.write_all(format!("{}\n", exit_json_line).as_bytes()).await?;
                }
            }
        }
        
        Ok(())
    }
    
    /// EOD mandatory exit
    async fn eod_exit_positions(&self) -> Result<()> {
        let positions = self.position_manager.get_open_positions().await;
        
        if positions.is_empty() {
            return Ok(());
        }
        
        info!("🌆 EOD: Closing {} open positions", positions.len());
        
        self.position_manager.close_all_positions("EOD_MANDATORY_EXIT".to_string()).await?;
        
        Ok(())
    }
    
    /// End of day cleanup
    async fn end_of_day_sequence(&self) -> Result<()> {
        info!("🌙 Running end of day sequence...");
        
        // Save trades
        let trades = self.position_manager.get_daily_trades().await;
        if !trades.is_empty() {
            let trades_json = serde_json::to_string_pretty(&trades)?;
            let filename = format!("data/trades_{}.json", chrono::Utc::now().format("%Y%m%d"));
            tokio::fs::write(filename, trades_json).await?;
            info!("💾 Saved {} trades", trades.len());
        }
        
        // Historical data sync would be done per-symbol in production
        info!("📊 Historical data sync - skipped (multi-symbol support pending)");
        
        // Reset daily state
        {
            let mut done = self.daily_analysis_done.write().await;
            *done = false;
        }
        {
            let mut last_check = self.last_hourly_check.write().await;
            *last_check = None;
        }
        
        self.position_manager.reset_daily_pnl().await;
        self.risk_manager.reset_daily().await;
        self.strategy.reset().await;
        
        info!("✅ EOD sequence completed");
        Ok(())
    }
    
    /// Setup graceful shutdown handler
    async fn setup_shutdown_handler(&self) {
        let shutdown = Arc::clone(&self.shutdown);
        let event_bus = Arc::clone(&self.event_bus);
        
        tokio::spawn(async move {
            tokio::signal::ctrl_c().await.expect("Failed to listen for Ctrl+C");
            
            info!("⚠️  Ctrl+C received - initiating graceful shutdown");
            
            {
                let mut flag = shutdown.write().await;
                *flag = true;
            }
            
            let _ = event_bus.publish(Event::new(
                EventType::GracefulShutdownInitiated,
                EventPayload::GracefulShutdownInitiated {
                    reason: "User requested (Ctrl+C)".to_string(),
                },
            )).await;
        });
    }
    
    /// Shutdown sequence
    async fn shutdown_sequence(&self) -> Result<()> {
        info!("🛑 Starting shutdown sequence...");
        
        let start_time = chrono::Utc::now();
        
        // Close all open positions
        let open_positions = self.position_manager.get_open_positions().await;
        if !open_positions.is_empty() {
            warn!("⚠️  Closing {} open positions", open_positions.len());
            let _ = self.position_manager.close_all_positions("Shutdown".to_string()).await;
        }
        
        // Save daily trades
        let trades = self.position_manager.get_daily_trades().await;
        if !trades.is_empty() {
            let trades_json = serde_json::to_string_pretty(&trades)?;
            tokio::fs::write(
                format!("data/trades_{}.json", chrono::Utc::now().format("%Y%m%d")),
                trades_json
            ).await?;
            info!("💾 Saved {} trades", trades.len());
        }
        
        let duration = (chrono::Utc::now() - start_time).num_seconds() as u64;
        
        self.event_bus.publish(Event::new(
            EventType::ShutdownCompleted,
            EventPayload::ShutdownCompleted {
                duration_sec: duration,
            },
        )).await?;
        
        info!("✅ Shutdown completed in {}s", duration);
        info!("👋 Goodbye!");
        
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config_path = std::env::var("CONFIG_PATH")
        .unwrap_or_else(|_| "config.toml".to_string());
    
    let app = TradingApp::new(&config_path).await?;
    
    app.run().await?;
    
    Ok(())
}
