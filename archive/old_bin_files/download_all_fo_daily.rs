/// Download 3 months of daily data for all F&O stocks
/// Usage: cargo run --bin download_all_fo_daily

use rustro::broker::AngelOneClient;
use rustro::config::load_config;
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Deserialize)]
struct FoStock {
    symbol: String,
    nse_token: String,
    trading_symbol: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("📥 F&O Historical Data Downloader");
    info!("==================================");

    // Step 1: Load F&O stocks
    info!("\n📋 Step 1: Loading F&O stocks list...");
    
    if !tokio::fs::try_exists("data/fo_stocks_with_tokens.json").await.unwrap_or(false) {
        error!("❌ File not found: data/fo_stocks_with_tokens.json");
        return Err("Missing fo_stocks_with_tokens.json".into());
    }
    
    let fo_json = tokio::fs::read_to_string("data/fo_stocks_with_tokens.json").await?;
    let fo_stocks: Vec<FoStock> = serde_json::from_str(&fo_json)?;
    
    info!("✅ Loaded {} F&O stocks", fo_stocks.len());

    // Step 2: Authenticate
    info!("\n🔑 Step 2: Authenticating with Angel One...");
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
    match token_manager.load_from_file().await {
        Ok(_) => {
            if token_manager.is_valid().await {
                info!("✅ Using existing valid tokens");
            } else {
                info!("🔄 Tokens expired - logging in...");
                broker.login().await?;
            }
        }
        Err(_) => {
            info!("🆕 No tokens found - logging in...");
            broker.login().await?;
        }
    }
    info!("✅ Authentication successful");

    // Step 3: Download daily bars (last 90 days = 3 months)
    info!("\n📥 Step 3: Downloading daily bars (last 90 days)...");
    info!("   This will take ~{} minutes for {} stocks...", 
          (fo_stocks.len() * 200) / 60000 + 1, fo_stocks.len());
    
    let mut bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
    let to_date = chrono::Utc::now();
    let from_date = to_date - chrono::Duration::days(90);
    
    let mut success_count = 0;
    let mut failed_count = 0;
    let mut empty_count = 0;

    for (idx, stock) in fo_stocks.iter().enumerate() {
        info!("   [{}/{}] {} (token: {})...", 
              idx + 1, fo_stocks.len(), stock.symbol, stock.nse_token);

        match broker.get_candles(&stock.nse_token, "ONE_DAY", from_date, to_date).await {
            Ok(bars) => {
                if !bars.is_empty() {
                    info!("      ✅ Got {} bars", bars.len());
                    bars_map.insert(stock.symbol.clone(), bars);
                    success_count += 1;
                } else {
                    warn!("      ⚠️  No bars returned");
                    empty_count += 1;
                }
            }
            Err(e) => {
                error!("      ❌ Failed: {}", e);
                failed_count += 1;
            }
        }

        // Rate limiting (200ms between requests)
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
    }

    info!("\n✅ Download complete!");
    info!("   Success: {} stocks", success_count);
    info!("   Empty: {} stocks", empty_count);
    info!("   Failed: {} stocks", failed_count);

    // Step 4: Save to JSON
    info!("\n💾 Step 4: Saving data...");
    tokio::fs::create_dir_all("data/stock_data").await.ok();
    
    for (symbol, bars) in &bars_map {
        let filename = format!("data/stock_data/{}_daily.jsonl", symbol);
        let mut content = String::new();
        
        for bar in bars {
            if let Ok(json) = serde_json::to_string(&bar) {
                content.push_str(&json);
                content.push('\n');
            }
        }
        
        tokio::fs::write(&filename, &content).await?;
    }
    
    info!("✅ Saved {} stock data files to data/stock_data/", bars_map.len());

    // Step 5: Create summary
    #[derive(Serialize)]
    struct Summary {
        total_stocks: usize,
        success_count: usize,
        empty_count: usize,
        failed_count: usize,
        download_date: String,
        from_date: String,
        to_date: String,
        stocks_with_data: Vec<String>,
    }
    
    let summary = Summary {
        total_stocks: fo_stocks.len(),
        success_count,
        empty_count,
        failed_count,
        download_date: chrono::Utc::now().to_rfc3339(),
        from_date: from_date.to_rfc3339(),
        to_date: to_date.to_rfc3339(),
        stocks_with_data: bars_map.keys().cloned().collect(),
    };
    
    let summary_json = serde_json::to_string_pretty(&summary)?;
    tokio::fs::write("data/stock_data/download_summary.json", &summary_json).await?;
    
    info!("✅ Saved summary to: data/stock_data/download_summary.json");
    
    info!("\n🎉 All done!");
    info!("   Next step: Run daily bias calculator");
    info!("   Command: cargo run --bin calculate_daily_bias");

    Ok(())
}
