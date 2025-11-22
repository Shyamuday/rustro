/// Test downloading 1 day data and storing it in JSON
use rustro::broker::{AngelOneClient, TokenManager};
use rustro::config::load_config;
use rustro::types::Bar;
use std::sync::Arc;
use chrono::{Duration, Utc};
use tracing::info;
use serde::{Serialize, Deserialize};
use std::fs;

#[derive(Debug, Serialize, Deserialize)]
struct StockData {
    symbol: String,
    token: String,
    from_date: String,
    to_date: String,
    bars: Vec<Bar>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("rustro=debug")
        .init();

    info!("🧪 Testing 1-day data download and JSON storage...");

    // Load config
    let config = Arc::new(load_config("config.toml")?);

    // Create token manager and broker client
    let token_manager = Arc::new(TokenManager::new("data/tokens.json".to_string()));
    let broker_client = Arc::new(AngelOneClient::new(
        Arc::clone(&token_manager),
        config.angel_one_client_code.clone(),
        config.angel_one_password.clone(),
        config.angel_one_mpin.clone(),
        config.angel_one_totp_secret.clone(),
        config.angel_one_api_key.clone(),
    ));

    // Login if needed
    match token_manager.load_from_file().await {
        Ok(_) if token_manager.is_valid().await => {
            info!("✅ Using existing tokens");
        }
        _ => {
            info!("🔐 Logging in...");
            broker_client.login().await?;
        }
    }

    // Test with RELIANCE (token: 2885) - Get 1 month of data
    let symbol = "RELIANCE";
    let token = "2885";
    
    let to_date = Utc::now();
    let from_date = to_date - Duration::days(30); // Last 30 days (1 month)
    
    info!("📥 Downloading {} (token: {}) - 1 month data...", symbol, token);
    info!("   From: {}", from_date.format("%Y-%m-%d %H:%M"));
    info!("   To: {}", to_date.format("%Y-%m-%d %H:%M"));
    
    match broker_client.get_candles(token, "ONE_DAY", from_date, to_date).await {
        Ok(bars) => {
            info!("✅ Downloaded {} bars", bars.len());
            
            // Display the bars
            for (i, bar) in bars.iter().enumerate() {
                info!("   Bar {}: {} O:{} H:{} L:{} C:{} V:{}", 
                      i+1, bar.timestamp.format("%Y-%m-%d"), 
                      bar.open, bar.high, bar.low, bar.close, bar.volume);
            }
            
            // Create data structure
            let stock_data = StockData {
                symbol: symbol.to_string(),
                token: token.to_string(),
                from_date: from_date.format("%Y-%m-%d %H:%M:%S").to_string(),
                to_date: to_date.format("%Y-%m-%d %H:%M:%S").to_string(),
                bars,
            };
            
            // Save to JSON
            let json_path = "data/test_1month_storage.json";
            let json_str = serde_json::to_string_pretty(&stock_data)?;
            fs::write(json_path, json_str)?;
            
            info!("💾 Saved to {}", json_path);
            info!("📊 File size: {} bytes", fs::metadata(json_path)?.len());
            
            // Verify we can read it back
            let read_back = fs::read_to_string(json_path)?;
            let parsed: StockData = serde_json::from_str(&read_back)?;
            info!("✅ Verified: Successfully read back {} bars from JSON", parsed.bars.len());
            
        }
        Err(e) => {
            info!("❌ Failed: {}", e);
            return Err(e.into());
        }
    }

    Ok(())
}
