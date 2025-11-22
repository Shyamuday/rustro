/// Download hourly data for stocks and their ATM CE/PE options based on daily bias
/// Usage: cargo run --bin download_bias_options_data

use rustro::broker::AngelOneClient;
use rustro::config::load_config;
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BiasWithOptions {
    pub underlying: String,
    pub spot_token: String,
    pub bias: String,
    pub adx: f64,
    pub plus_di: f64,
    pub minus_di: f64,
    pub close_price: f64,
    pub atm_strike: i32,
    pub ce_option: Option<OptionToken>,
    pub pe_option: Option<OptionToken>,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OptionToken {
    pub token: String,
    pub symbol: String,
    pub name: String,
    pub expiry: String,
    pub strike: f64,
    pub lotsize: i32,
    pub instrument_type: String,
    pub exch_seg: String,
    pub tick_size: f64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("📥 Bias Options Data Downloader");
    info!("================================");

    // Step 1: Load bias with options
    info!("\n📋 Step 1: Loading bias with options...");
    let bias_json = tokio::fs::read_to_string("data/daily_bias_complete_options.json").await?;
    let bias_list: Vec<BiasWithOptions> = serde_json::from_str(&bias_json)?;
    info!("✅ Loaded {} stocks with complete options", bias_list.len());

    // Step 2: Initialize broker
    info!("\n🔐 Step 2: Initializing broker...");
    let config = Arc::new(load_config("config.toml")?);
    let token_manager = Arc::new(rustro::broker::TokenManager::new("data/tokens.json".to_string()));
    
    let broker = Arc::new(AngelOneClient::new(
        Arc::clone(&token_manager),
        config.angel_one_client_code.clone(),
        config.angel_one_password.clone(),
        config.angel_one_mpin.clone(),
        config.angel_one_totp_secret.clone(),
        config.angel_one_api_key.clone(),
    ));
    
    // Try to load existing tokens first
    if token_manager.load_from_file().await.is_ok() {
        if token_manager.is_valid().await {
            info!("✅ Using existing valid tokens");
        } else {
            info!("⚠️  Existing tokens expired, logging in...");
            broker.login().await?;
        }
    } else {
        info!("📝 No existing tokens, logging in...");
        broker.login().await?;
    }
    info!("✅ Broker ready");

    // Step 3: Download data
    info!("\n📊 Step 3: Downloading hourly data...");
    info!("   Timeframe: Last 30 days");
    
    let to_date = chrono::Utc::now();
    let from_date = to_date - chrono::Duration::days(30);
    
    tokio::fs::create_dir_all("data/bias_trading/stocks").await.ok();
    tokio::fs::create_dir_all("data/bias_trading/options").await.ok();

    let mut stock_success = 0;
    let mut stock_failed = 0;
    let mut option_success = 0;
    let mut option_failed = 0;

    for (idx, bias) in bias_list.iter().enumerate() {
        info!("\n[{}/{}] Processing: {}", idx + 1, bias_list.len(), bias.underlying);
        
        // Download underlying stock data
        info!("   📈 Downloading stock: {} ({})", bias.underlying, bias.spot_token);
        match broker.get_candles(
            &bias.spot_token,
            "ONE_HOUR",
            from_date,
            to_date,
        ).await {
            Ok(bars) => {
                if !bars.is_empty() {
                    let filename = format!("data/bias_trading/stocks/{}_hourly.jsonl", bias.underlying);
                    save_bars(&filename, &bars).await?;
                    stock_success += 1;
                    info!("      ✅ Saved {} bars to {}", bars.len(), filename);
                } else {
                    warn!("      ⚠️  No data received");
                    stock_failed += 1;
                }
            }
            Err(e) => {
                error!("      ❌ Failed: {}", e);
                stock_failed += 1;
            }
        }

        // Small delay to avoid rate limiting
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        // Download CE option data if bias is CE
        if bias.bias == "CE" {
            if let Some(ce_option) = &bias.ce_option {
                info!("   📊 Downloading CE option: {} ({})", ce_option.symbol, ce_option.token);
                match broker.get_candles_with_exchange(
                    &ce_option.token,
                    "NFO",
                    "ONE_HOUR",
                    from_date,
                    to_date,
                ).await {
                    Ok(bars) => {
                        if !bars.is_empty() {
                            let filename = format!("data/bias_trading/options/{}_CE_hourly.jsonl", bias.underlying);
                            save_bars(&filename, &bars).await?;
                            option_success += 1;
                            info!("      ✅ Saved {} bars to {}", bars.len(), filename);
                        } else {
                            warn!("      ⚠️  No data received");
                            option_failed += 1;
                        }
                    }
                    Err(e) => {
                        error!("      ❌ Failed: {}", e);
                        option_failed += 1;
                    }
                }
                
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            }
        }

        // Download PE option data if bias is PE
        if bias.bias == "PE" {
            if let Some(pe_option) = &bias.pe_option {
                info!("   📊 Downloading PE option: {} ({})", pe_option.symbol, pe_option.token);
                match broker.get_candles_with_exchange(
                    &pe_option.token,
                    "NFO",
                    "ONE_HOUR",
                    from_date,
                    to_date,
                ).await {
                    Ok(bars) => {
                        if !bars.is_empty() {
                            let filename = format!("data/bias_trading/options/{}_PE_hourly.jsonl", bias.underlying);
                            save_bars(&filename, &bars).await?;
                            option_success += 1;
                            info!("      ✅ Saved {} bars to {}", bars.len(), filename);
                        } else {
                            warn!("      ⚠️  No data received");
                            option_failed += 1;
                        }
                    }
                    Err(e) => {
                        error!("      ❌ Failed: {}", e);
                        option_failed += 1;
                    }
                }
                
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            }
        }
    }

    // Step 4: Summary
    info!("\n📊 Download Summary");
    info!("===================");
    info!("Underlying Stocks:");
    info!("  ✅ Success: {}", stock_success);
    info!("  ❌ Failed: {}", stock_failed);
    info!("\nOptions (CE/PE):");
    info!("  ✅ Success: {}", option_success);
    info!("  ❌ Failed: {}", option_failed);
    info!("\n📁 Data saved to:");
    info!("  - data/bias_trading/stocks/*_hourly.jsonl");
    info!("  - data/bias_trading/options/*_CE_hourly.jsonl");
    info!("  - data/bias_trading/options/*_PE_hourly.jsonl");

    Ok(())
}

async fn save_bars(filename: &str, bars: &[Bar]) -> Result<(), Box<dyn std::error::Error>> {
    let mut content = String::new();
    for bar in bars {
        content.push_str(&serde_json::to_string(bar)?);
        content.push('\n');
    }
    tokio::fs::write(filename, content).await?;
    Ok(())
}
