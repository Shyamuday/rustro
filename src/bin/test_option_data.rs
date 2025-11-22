/// Test if historical data is available for a specific option
/// Usage: cargo run --bin test_option_data

use rustro::broker::AngelOneClient;
use rustro::config::load_config;
use std::sync::Arc;
use tracing::{info, warn, debug};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("debug"))
        .init();

    info!("🧪 Option Data Availability Test");
    info!("=================================");

    // Test option details
    let token = "115557";
    let symbol = "RELIANCE25NOV251560PE";
    let name = "RELIANCE";
    let expiry = "25NOV2025";
    let strike = 156000.0;
    
    info!("\n📊 Testing Option:");
    info!("   Symbol: {}", symbol);
    info!("   Token: {}", token);
    info!("   Name: {}", name);
    info!("   Expiry: {}", expiry);
    info!("   Strike: {}", strike);

    // Initialize broker
    info!("\n🔐 Initializing broker...");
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
    
    // Try to load existing tokens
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

    // Test different timeframes
    let to_date = chrono::Utc::now();
    
    info!("\n📥 Testing data availability...");
    
    // Test 1: Last 7 days, 1 hour
    info!("\n1️⃣  Test: Last 7 days, 1 hour interval");
    let from_date = to_date - chrono::Duration::days(7);
    match broker.get_candles_with_exchange(token, "NFO", "ONE_HOUR", from_date, to_date).await {
        Ok(bars) => {
            if bars.is_empty() {
                warn!("   ⚠️  No data received");
            } else {
                info!("   ✅ Success! Received {} bars", bars.len());
                info!("   First bar: {}", bars.first().unwrap().timestamp);
                info!("   Last bar: {}", bars.last().unwrap().timestamp);
                info!("   Sample: O:{:.2}, H:{:.2}, L:{:.2}, C:{:.2}, V:{}", 
                      bars.last().unwrap().open,
                      bars.last().unwrap().high,
                      bars.last().unwrap().low,
                      bars.last().unwrap().close,
                      bars.last().unwrap().volume);
            }
        }
        Err(e) => {
            warn!("   ❌ Error: {}", e);
        }
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // Test 2: Last 30 days, 1 hour
    info!("\n2️⃣  Test: Last 30 days, 1 hour interval");
    let from_date = to_date - chrono::Duration::days(30);
    match broker.get_candles_with_exchange(token, "NFO", "ONE_HOUR", from_date, to_date).await {
        Ok(bars) => {
            if bars.is_empty() {
                warn!("   ⚠️  No data received");
            } else {
                info!("   ✅ Success! Received {} bars", bars.len());
                info!("   First bar: {}", bars.first().unwrap().timestamp);
                info!("   Last bar: {}", bars.last().unwrap().timestamp);
            }
        }
        Err(e) => {
            warn!("   ❌ Error: {}", e);
        }
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // Test 3: Last 3 days, 15 minute
    info!("\n3️⃣  Test: Last 3 days, 15 minute interval");
    let from_date = to_date - chrono::Duration::days(3);
    match broker.get_candles_with_exchange(token, "NFO", "FIFTEEN_MINUTE", from_date, to_date).await {
        Ok(bars) => {
            if bars.is_empty() {
                warn!("   ⚠️  No data received");
            } else {
                info!("   ✅ Success! Received {} bars", bars.len());
                info!("   First bar: {}", bars.first().unwrap().timestamp);
                info!("   Last bar: {}", bars.last().unwrap().timestamp);
            }
        }
        Err(e) => {
            warn!("   ❌ Error: {}", e);
        }
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // Test 4: Today only, 5 minute
    info!("\n4️⃣  Test: Today only, 5 minute interval");
    let from_date = chrono::Utc::now().date_naive().and_hms_opt(9, 15, 0).unwrap().and_utc();
    match broker.get_candles_with_exchange(token, "NFO", "FIVE_MINUTE", from_date, to_date).await {
        Ok(bars) => {
            if bars.is_empty() {
                warn!("   ⚠️  No data received");
            } else {
                info!("   ✅ Success! Received {} bars", bars.len());
                info!("   First bar: {}", bars.first().unwrap().timestamp);
                info!("   Last bar: {}", bars.last().unwrap().timestamp);
            }
        }
        Err(e) => {
            warn!("   ❌ Error: {}", e);
        }
    }

    info!("\n✅ Test Complete!");
    info!("=================");
    info!("\n💡 Conclusion:");
    info!("   If all tests show 'No data received', this option likely has:");
    info!("   - No trading activity (illiquid)");
    info!("   - Strike too far OTM/ITM");
    info!("   - Expiry too near (low volume)");

    Ok(())
}
