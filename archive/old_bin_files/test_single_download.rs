/// Test downloading data for a single stock to debug the issue
use rustro::broker::{AngelOneClient, TokenManager};
use rustro::config::load_config;
use std::sync::Arc;
use chrono::{Duration, Utc};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("rustro=debug")
        .init();

    info!("🧪 Testing single stock download...");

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

    // Test with RELIANCE (token: 2885)
    let symbol = "RELIANCE";
    let token = "2885";
    
    let to_date = Utc::now();
    let from_date = to_date - Duration::days(7); // Last 7 days
    
    info!("📥 Downloading {} (token: {})...", symbol, token);
    info!("   From: {}", from_date.format("%Y-%m-%d %H:%M"));
    info!("   To: {}", to_date.format("%Y-%m-%d %H:%M"));
    
    match broker_client.get_candles(token, "ONE_DAY", from_date, to_date).await {
        Ok(bars) => {
            info!("✅ Success! Downloaded {} bars", bars.len());
            for (i, bar) in bars.iter().take(3).enumerate() {
                info!("   Bar {}: {} O:{} H:{} L:{} C:{} V:{}", 
                      i+1, bar.timestamp, bar.open, bar.high, bar.low, bar.close, bar.volume);
            }
        }
        Err(e) => {
            info!("❌ Failed: {}", e);
        }
    }

    Ok(())
}
