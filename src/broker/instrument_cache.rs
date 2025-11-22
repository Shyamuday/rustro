/// Instrument cache for fast token lookups
use std::collections::HashMap;
use std::sync::Arc;
use std::path::Path;
use tokio::sync::RwLock;
use tokio::fs;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use tracing::{info, warn};
use serde::{Deserialize, Serialize};

use crate::broker::AngelOneClient;
use crate::error::{Result, TradingError};
use crate::types::{Instrument, OptionType};

/// Cache metadata for tracking freshness
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMetadata {
    last_updated: DateTime<Utc>,
    instrument_count: usize,
}

/// Instrument cache for fast lookups
pub struct InstrumentCache {
    broker: Arc<AngelOneClient>,
    instruments: Arc<RwLock<Vec<Instrument>>>,
    token_map: Arc<RwLock<HashMap<String, Instrument>>>,
    last_updated: Arc<RwLock<Option<DateTime<Utc>>>>,
    cache_path: String,
}

impl InstrumentCache {
    pub fn new(broker: Arc<AngelOneClient>) -> Self {
        InstrumentCache {
            broker,
            instruments: Arc::new(RwLock::new(Vec::new())),
            token_map: Arc::new(RwLock::new(HashMap::new())),
            last_updated: Arc::new(RwLock::new(None)),
            cache_path: "data/instrument_cache.json".to_string(),
        }
    }
    
    /// Load instruments from JSON cache file
    async fn load_from_cache(&self) -> Result<bool> {
        let path = Path::new(&self.cache_path);
        
        if !path.exists() {
            info!("📂 No cache file found at {}", self.cache_path);
            return Ok(false);
        }
        
        match fs::read_to_string(path).await {
            Ok(json_data) => {
                match serde_json::from_str::<Vec<Instrument>>(&json_data) {
                    Ok(instruments) => {
                        // Build token map
                        let mut token_map = HashMap::new();
                        for inst in &instruments {
                            token_map.insert(inst.symbol.clone(), inst.clone());
                            token_map.insert(inst.token.clone(), inst.clone());
                        }
                        
                        // Update cache
                        {
                            let mut cache = self.instruments.write().await;
                            *cache = instruments.clone();
                        }
                        {
                            let mut map = self.token_map.write().await;
                            *map = token_map;
                        }
                        
                        // Get file metadata for last updated time
                        if let Ok(metadata) = fs::metadata(path).await {
                            if let Ok(modified) = metadata.modified() {
                                let modified_time: DateTime<Utc> = modified.into();
                                let mut updated = self.last_updated.write().await;
                                *updated = Some(modified_time);
                            }
                        }
                        
                        info!("✅ Loaded {} instruments from cache", instruments.len());
                        Ok(true)
                    }
                    Err(e) => {
                        warn!("⚠️ Failed to parse cache file: {}", e);
                        Ok(false)
                    }
                }
            }
            Err(e) => {
                warn!("⚠️ Failed to read cache file: {}", e);
                Ok(false)
            }
        }
    }
    
    /// Save instruments to JSON cache file
    async fn save_to_cache(&self) -> Result<()> {
        let instruments = self.instruments.read().await;
        
        // Ensure data directory exists
        if let Some(parent) = Path::new(&self.cache_path).parent() {
            fs::create_dir_all(parent).await.map_err(|e| {
                TradingError::FileError(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("Failed to create cache directory: {}", e)
                ))
            })?;
        }
        
        // Serialize to JSON
        let json_data = serde_json::to_string_pretty(&*instruments).map_err(|e| {
            TradingError::InternalError(format!("Failed to serialize instruments: {}", e))
        })?;
        
        // Write to file
        fs::write(&self.cache_path, json_data).await.map_err(|e| {
            TradingError::FileWriteFailed(format!("Failed to write cache file: {}", e))
        })?;
        
        info!("💾 Saved {} instruments to {}", instruments.len(), self.cache_path);
        Ok(())
    }
    
    /// Initialize cache - load from file or download if needed
    pub async fn initialize(&self) -> Result<()> {
        // Try loading from cache first
        if self.load_from_cache().await? {
            // Check if cache needs refresh
            if !self.needs_refresh().await {
                info!("✅ Using cached instruments (fresh)");
                return Ok(());
            }
            info!("🔄 Cache is stale, refreshing...");
        }
        
        // Download fresh data
        self.refresh().await
    }
    
    /// Download and cache instrument master
    pub async fn refresh(&self) -> Result<()> {
        info!("📥 Downloading instrument master...");
        
        let instruments = self.broker.download_instrument_master().await?;
        
        // Build token map for fast lookups
        let mut token_map = HashMap::new();
        for inst in &instruments {
            token_map.insert(inst.symbol.clone(), inst.clone());
            token_map.insert(inst.token.clone(), inst.clone());
        }
        
        // Update cache
        {
            let mut cache = self.instruments.write().await;
            *cache = instruments.clone();
        }
        {
            let mut map = self.token_map.write().await;
            *map = token_map;
        }
        {
            let mut updated = self.last_updated.write().await;
            *updated = Some(Utc::now());
        }
        
        info!("✅ Cached {} instruments", instruments.len());
        
        // Save to disk
        self.save_to_cache().await?;
        
        Ok(())
    }
    
    /// Find NIFTY underlying token (NSE cash market for historical data)
    pub async fn get_nifty_token(&self) -> Result<String> {
        let instruments = self.instruments.read().await;
        
        // Get NSE NIFTY token (26000) for historical data
        let nifty = instruments.iter()
            .find(|i| i.token == "26000" && i.name == "NIFTY" && i.exch_seg == "NSE")
            .or_else(|| instruments.iter().find(|i| i.symbol == "Nifty 50" && i.exch_seg == "NSE"))
            .or_else(|| instruments.iter().find(|i| i.name == "NIFTY" && i.exch_seg == "NSE" && i.symbol == "NIFTY"))
            .ok_or_else(|| TradingError::InstrumentNotFound("NIFTY NSE token not found".to_string()))?;
        
        info!("🎯 Found NIFTY: symbol={}, token={}, exch={}, type={}", 
              nifty.symbol, nifty.token, nifty.exch_seg, nifty.instrument_type);
        
        Ok(nifty.token.clone())
    }
    
    /// Find option token by strike and type
    pub async fn find_option_token(
        &self,
        underlying: &str,
        strike: i32,
        option_type: OptionType,
        expiry: Option<NaiveDate>,
    ) -> Result<(String, String)> {
        let instruments = self.instruments.read().await;
        
        // Filter by underlying, strike, option type, and NFO exchange
        let mut candidates: Vec<&Instrument> = instruments.iter()
            .filter(|i| {
                i.name == underlying
                    && i.strike as i32 == strike
                    && i.exch_seg == "NFO"
                    && i.symbol.ends_with(option_type.as_str())
            })
            .collect();
        
        if candidates.is_empty() {
            return Err(TradingError::InstrumentNotFound(format!(
                "No option found: {} {} {}",
                underlying, strike, option_type.as_str()
            )));
        }
        
        // If expiry specified, filter by expiry
        if let Some(target_expiry) = expiry {
            candidates.retain(|i| {
                if let Ok(inst_expiry) = NaiveDate::parse_from_str(&i.expiry, "%d%b%Y") {
                    inst_expiry == target_expiry
                } else {
                    false
                }
            });
        } else {
            // Get nearest expiry (weekly)
            candidates.sort_by_key(|i| &i.expiry);
        }
        
        let instrument = candidates.first()
            .ok_or_else(|| TradingError::InstrumentNotFound(format!(
                "No matching expiry: {} {} {}",
                underlying, strike, option_type.as_str()
            )))?;
        
        info!(
            "🎯 Found option: {} (token: {}, expiry: {}, lot: {})",
            instrument.symbol,
            instrument.token,
            instrument.expiry,
            instrument.lotsize
        );
        
        Ok((instrument.token.clone(), instrument.symbol.clone()))
    }
    
    /// Get instrument by token
    pub async fn get_by_token(&self, token: &str) -> Option<Instrument> {
        let map = self.token_map.read().await;
        map.get(token).cloned()
    }
    
    /// Get instrument by symbol
    pub async fn get_by_symbol(&self, symbol: &str) -> Option<Instrument> {
        let map = self.token_map.read().await;
        map.get(symbol).cloned()
    }
    
    /// Get all NIFTY options for a specific expiry
    pub async fn get_nifty_options_chain(
        &self,
        expiry: Option<NaiveDate>,
    ) -> Vec<Instrument> {
        let instruments = self.instruments.read().await;
        
        let mut options: Vec<Instrument> = instruments.iter()
            .filter(|i| i.name == "NIFTY" && i.exch_seg == "NFO")
            .cloned()
            .collect();
        
        if let Some(target_expiry) = expiry {
            options.retain(|i| {
                if let Ok(inst_expiry) = NaiveDate::parse_from_str(&i.expiry, "%d%b%Y") {
                    inst_expiry == target_expiry
                } else {
                    false
                }
            });
        }
        
        options.sort_by_key(|i| i.strike as i32);
        options
    }
    
    /// Check if cache needs refresh
    /// Returns true if:
    /// 1. Cache is empty (never downloaded)
    /// 2. Cache is very old (more than 30 days)
    /// 3. Cache is from a different month (new month started)
    pub async fn needs_refresh(&self) -> bool {
        let last_updated = self.last_updated.read().await;
        
        match *last_updated {
            None => {
                // No cache available - must download
                true
            }
            Some(last) => {
                let now = Utc::now();
                let diff = now - last;
                
                // Check if cache is very old (more than 30 days)
                if diff.num_days() >= 30 {
                    return true;
                }
                
                // Check if cache is from a different month (new month started)
                let now_ist = now.with_timezone(&chrono_tz::Asia::Kolkata);
                let last_ist = last.with_timezone(&chrono_tz::Asia::Kolkata);
                
                // If month or year changed, need to refresh
                if now_ist.date_naive().month() != last_ist.date_naive().month() 
                    || now_ist.date_naive().year() != last_ist.date_naive().year() {
                    return true;
                }
                
                // Otherwise, don't refresh (once downloaded in a month, no need to download again)
                false
            }
        }
    }
    
    /// Get cache size
    pub async fn size(&self) -> usize {
        let instruments = self.instruments.read().await;
        instruments.len()
    }
    
    /// Get all instruments (for historical sync and analysis)
    pub async fn get_all_instruments(&self) -> Vec<Instrument> {
        let instruments = self.instruments.read().await;
        instruments.clone()
    }
}
