/// Download historical data for all F&O stocks
use rustro::broker::{AngelOneClient, TokenManager};
use rustro::config::load_config;
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use chrono::{Duration, Utc};
use tracing::{info, warn, error};
use tokio::fs;

#[derive(Debug, Serialize, Deserialize)]
struct FoStockWithToken {
    id: u32,
    name: String,
    symbol: String,
    nse_token: String,
    trading_symbol: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct DownloadReport {
    symbol: String,
    token: String,
    daily_bars: usize,
    hourly_bars: usize,
    success: bool,
    error: Option<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("rustro=info")
        .init();

    println!("🚀 Starting download process...");
    info!("🚀 Downloading historical data for F&O stocks...");

    // Load config
    println!("📋 Loading config...");
    let config = Arc::new(load_config("config.toml").map_err(|e| {
        eprintln!("❌ Failed to load config: {}", e);
        e
    })?);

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

    // Load F&O stocks with tokens
    println!("📋 Loading F&O stocks with tokens...");
    let fo_stocks_json = fs::read_to_string("data/fo_stocks_with_tokens.json").await.map_err(|e| {
        eprintln!("❌ Failed to read fo_stocks_with_tokens.json: {}", e);
        e
    })?;
    let fo_stocks: Vec<FoStockWithToken> = serde_json::from_str(&fo_stocks_json).map_err(|e| {
        eprintln!("❌ Failed to parse fo_stocks_with_tokens.json: {}", e);
        e
    })?;
    println!("✅ Loaded {} F&O stocks", fo_stocks.len());
    info!("📋 Loaded {} F&O stocks", fo_stocks.len());

    // Create data directory
    println!("📁 Creating data/stock_data directory...");
    fs::create_dir_all("data/stock_data").await?;
    println!("✅ Directory ready");

    let mut reports = Vec::new();
    let to_date = Utc::now();
    let from_daily = to_date - Duration::days(365); // Last 1 year daily
    let from_hourly = to_date - Duration::days(30); // Last 30 days hourly

    println!("📅 Date range:");
    println!("   Daily: {} to {}", from_daily.format("%Y-%m-%d"), to_date.format("%Y-%m-%d"));
    println!("   Hourly: {} to {}", from_hourly.format("%Y-%m-%d"), to_date.format("%Y-%m-%d"));
    println!("\n🔄 Starting downloads for {} stocks...\n", fo_stocks.len());

    // Download data for each stock
    for (idx, stock) in fo_stocks.iter().enumerate() {
        println!("📥 [{}/{}] Downloading {} (token: {})...", 
              idx + 1, fo_stocks.len(), stock.symbol, stock.nse_token);
        info!("📥 [{}/{}] Downloading {} (token: {})...", 
              idx + 1, fo_stocks.len(), stock.symbol, stock.nse_token);

        let mut report = DownloadReport {
            symbol: stock.symbol.clone(),
            token: stock.nse_token.clone(),
            daily_bars: 0,
            hourly_bars: 0,
            success: false,
            error: None,
        };

        // Download daily bars
        match broker_client.get_candles(&stock.nse_token, "ONE_DAY", from_daily, to_date).await {
            Ok(daily_bars) => {
                report.daily_bars = daily_bars.len();
                
                // Save to JSONL
                let daily_file = format!("data/stock_data/{}_daily.jsonl", stock.symbol);
                if let Err(e) = save_bars_to_jsonl(&daily_bars, &daily_file).await {
                    warn!("⚠️  Failed to save daily bars for {}: {}", stock.symbol, e);
                }
                
                info!("  ✅ Daily: {} bars", daily_bars.len());
            }
            Err(e) => {
                error!("  ❌ Daily failed: {}", e);
                report.error = Some(format!("Daily: {}", e));
            }
        }

        // Small delay to avoid rate limiting
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        // Download hourly bars
        match broker_client.get_candles(&stock.nse_token, "ONE_HOUR", from_hourly, to_date).await {
            Ok(hourly_bars) => {
                report.hourly_bars = hourly_bars.len();
                
                // Save to JSONL
                let hourly_file = format!("data/stock_data/{}_hourly.jsonl", stock.symbol);
                if let Err(e) = save_bars_to_jsonl(&hourly_bars, &hourly_file).await {
                    warn!("⚠️  Failed to save hourly bars for {}: {}", stock.symbol, e);
                }
                
                info!("  ✅ Hourly: {} bars", hourly_bars.len());
            }
            Err(e) => {
                error!("  ❌ Hourly failed: {}", e);
                if report.error.is_none() {
                    report.error = Some(format!("Hourly: {}", e));
                }
            }
        }

        report.success = report.daily_bars > 0 || report.hourly_bars > 0;
        reports.push(report);

        // Delay between stocks to avoid rate limiting
        tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;
    }

    // Save download report
    let report_json = serde_json::to_string_pretty(&reports)?;
    fs::write("data/stock_data/download_report.json", report_json).await?;

    // Summary
    let successful = reports.iter().filter(|r| r.success).count();
    let failed = reports.len() - successful;
    let total_daily = reports.iter().map(|r| r.daily_bars).sum::<usize>();
    let total_hourly = reports.iter().map(|r| r.hourly_bars).sum::<usize>();

    info!("✅ Download complete!");
    info!("   Successful: {}/{}", successful, reports.len());
    info!("   Failed: {}", failed);
    info!("   Total daily bars: {}", total_daily);
    info!("   Total hourly bars: {}", total_hourly);
    info!("💾 Report saved to data/stock_data/download_report.json");

    Ok(())
}

async fn save_bars_to_jsonl(bars: &[Bar], file_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::AsyncWriteExt;
    
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(file_path)
        .await?;
    
    for bar in bars {
        let json = serde_json::to_string(bar)?;
        file.write_all(format!("{}\n", json).as_bytes()).await?;
    }
    
    Ok(())
}
