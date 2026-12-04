/// Complete historical data synchronization module
/// Downloads data for underlying + relevant option strikes
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, info, warn};

use crate::broker::{KotakClient, InstrumentCache};
use crate::data::ConcurrentBarStore;
use crate::error::Result;
use crate::Config;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub timestamp: DateTime<Utc>,
    pub symbol: String,
    pub underlying_bars_downloaded: usize,
    pub option_strikes_synced: usize,
    pub daily_bars_downloaded: usize,
    pub hourly_bars_downloaded: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataQualityMetrics {
    pub symbol: String,
    pub daily_bars_count: usize,
    pub hourly_bars_count: usize,
    pub last_sync: Option<DateTime<Utc>>,
}

pub struct HistoricalDataSync {
    broker: Arc<KotakClient>,
    daily_store: Arc<ConcurrentBarStore>,
    hourly_store: Arc<ConcurrentBarStore>,
    data_dir: String,
}

impl HistoricalDataSync {
    pub fn new(
        broker: Arc<KotakClient>,
        _instrument_cache: Arc<InstrumentCache>,
        daily_store: Arc<ConcurrentBarStore>,
        hourly_store: Arc<ConcurrentBarStore>,
        _config: Arc<Config>,
    ) -> Self {
        Self {
            broker,
            daily_store,
            hourly_store,
            data_dir: "data/bars".to_string(),
        }
    }

    /// Complete sync: underlying only (options selected based on daily bias later)
    /// We only need underlying hourly bars for analysis
    /// Options are selected dynamically based on daily bias (CE/PE) and ATM strike
    pub async fn sync_historical_data(&self, underlying_token: &str, underlying: &str) -> Result<SyncReport> {
        info!("📊 Starting historical data sync for {}", underlying);
        info!("   Downloading: underlying only (options selected based on daily bias)");

        let mut report = SyncReport {
            timestamp: Utc::now(),
            symbol: underlying.to_string(),
            underlying_bars_downloaded: 0,
            option_strikes_synced: 0,
            daily_bars_downloaded: 0,
            hourly_bars_downloaded: 0,
            errors: Vec::new(),
        };

        // Create data directory
        tokio::fs::create_dir_all(&self.data_dir).await?;

        // Sync underlying only - this is what we need for hourly analysis
        // Options will be selected dynamically based on daily bias (CE/PE) and ATM strike
        info!("📥 Downloading underlying {} data...", underlying);
        match self.sync_underlying_data(underlying_token).await {
            Ok((daily, hourly)) => {
                report.underlying_bars_downloaded = daily + hourly;
                report.daily_bars_downloaded += daily;
                report.hourly_bars_downloaded += hourly;
                info!("✅ Downloaded {} daily + {} hourly bars for {}", daily, hourly, underlying);
            }
            Err(e) => {
                let err_msg = format!("Failed to sync underlying: {}", e);
                error!("❌ {}", err_msg);
                report.errors.push(err_msg);
            }
        }
        
        info!("✅ Historical sync complete - only underlying data needed for analysis");
        info!("   Options will be selected dynamically based on daily bias (CE/PE)");

        // Save report
        self.save_sync_report(&report).await?;

        info!("✅ Historical sync finished:");
        info!("   Underlying bars: {} (daily + hourly)", report.underlying_bars_downloaded);
        info!("   Daily bars: {}", report.daily_bars_downloaded);
        info!("   Hourly bars: {}", report.hourly_bars_downloaded);
        if !report.errors.is_empty() {
            warn!("   Errors encountered: {}", report.errors.len());
        }

        Ok(report)
    }

    /// Sync underlying index data (NIFTY)
    async fn sync_underlying_data(&self, token: &str) -> Result<(usize, usize)> {
        let to_date = Utc::now();
        
        // Download daily bars (last 365 days)
        let from_daily = to_date - Duration::days(365);
        let daily_bars = self.broker.get_candles(token, "ONE_DAY", from_daily, to_date).await?;
        let daily_count = daily_bars.len();
        
        for bar in daily_bars {
            self.daily_store.append(bar).await?;
        }

        // Download hourly bars (last 30 days)
        let from_hourly = to_date - Duration::days(30);
        let hourly_bars = self.broker.get_candles(token, "ONE_HOUR", from_hourly, to_date).await?;
        let hourly_count = hourly_bars.len();
        
        for bar in hourly_bars {
            self.hourly_store.append(bar).await?;
        }

        Ok((daily_count, hourly_count))
    }

    /// Save sync report to disk
    async fn save_sync_report(&self, report: &SyncReport) -> Result<()> {
        let filename = format!("{}/sync_report_{}.json", 
                              self.data_dir, 
                              report.timestamp.format("%Y%m%d_%H%M%S"));
        
        let json = serde_json::to_string_pretty(report)?;
        tokio::fs::write(&filename, json).await?;

        info!("💾 Saved sync report to {}", filename);
        Ok(())
    }

    /// Get data quality metrics
    pub async fn get_data_quality_metrics(&self, symbol: &str) -> DataQualityMetrics {
        let daily_count = self.daily_store.memory_count().await;
        let hourly_count = self.hourly_store.memory_count().await;

        DataQualityMetrics {
            symbol: symbol.to_string(),
            daily_bars_count: daily_count,
            hourly_bars_count: hourly_count,
            last_sync: Some(Utc::now()),
        }
    }
}
