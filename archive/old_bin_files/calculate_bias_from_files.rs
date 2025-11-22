/// Calculate daily bias from downloaded stock data files
/// Usage: cargo run --bin calculate_bias_from_files

use rustro::broker::AngelOneClient;
use rustro::config::load_config;
use rustro::strategy::{BiasDirection, DailyBiasCalculator};
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyBiasResult {
    pub underlying: String,
    pub spot_token: String,
    pub bias: String,
    pub adx: f64,
    pub plus_di: f64,
    pub minus_di: f64,
    pub close_price: f64,
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
struct FoStock {
    symbol: String,
    nse_token: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("📊 Daily Bias Calculator (from files)");
    info!("======================================");

    // Step 1: Load F&O stocks list
    info!("\n📋 Step 1: Loading F&O stocks list...");
    let fo_json = tokio::fs::read_to_string("data/fo_stocks_with_tokens.json").await?;
    let fo_stocks: Vec<FoStock> = serde_json::from_str(&fo_json)?;
    info!("✅ Loaded {} F&O stocks", fo_stocks.len());

    // Step 2: Load bars from files
    info!("\n📂 Step 2: Loading daily bars from files...");
    let mut bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
    let mut loaded_count = 0;
    let mut missing_count = 0;

    for stock in &fo_stocks {
        let filename = format!("data/stock_data/{}_daily.jsonl", stock.symbol);
        
        if let Ok(content) = tokio::fs::read_to_string(&filename).await {
            let mut bars = Vec::new();
            for line in content.lines() {
                if let Ok(bar) = serde_json::from_str::<Bar>(line) {
                    bars.push(bar);
                }
            }
            
            if !bars.is_empty() {
                bars_map.insert(stock.symbol.clone(), bars);
                loaded_count += 1;
            }
        } else {
            missing_count += 1;
        }
    }

    info!("✅ Loaded data for {} stocks ({} missing)", loaded_count, missing_count);

    if bars_map.is_empty() {
        error!("❌ No stock data found!");
        info!("\n📝 Please run first: cargo run --bin download_all_fo_daily");
        return Err("No stock data available".into());
    }

    // Step 3: Load config and calculate bias
    info!("\n🧮 Step 3: Calculating daily bias...");
    let config = Arc::new(load_config("config.toml")?);
    let calculator = DailyBiasCalculator::new(
        config.daily_adx_period,
        config.daily_adx_threshold,
    );

    let mut results = Vec::new();
    let mut ce_count = 0;
    let mut pe_count = 0;
    let mut no_trade_count = 0;

    for (symbol, bars) in &bars_map {
        if bars.len() < config.daily_adx_period + 1 {
            warn!("   {} - Insufficient bars ({} < {})", symbol, bars.len(), config.daily_adx_period + 1);
            continue;
        }

        // Find token for this symbol
        let token = fo_stocks.iter()
            .find(|s| s.symbol == *symbol)
            .map(|s| s.nse_token.clone())
            .unwrap_or_default();

        if let Some(bias) = calculator.calculate_bias(symbol, &token, bars) {
            let bias_str = match bias.bias {
                BiasDirection::CE => { ce_count += 1; "CE" },
                BiasDirection::PE => { pe_count += 1; "PE" },
                BiasDirection::NoTrade => { no_trade_count += 1; "NO_TRADE" },
            };

            results.push(DailyBiasResult {
                underlying: symbol.clone(),
                spot_token: token,
                bias: bias_str.to_string(),
                adx: bias.adx,
                plus_di: bias.plus_di,
                minus_di: bias.minus_di,
                close_price: bias.close_price,
                timestamp: bias.timestamp.to_rfc3339(),
            });
        }
    }

    info!("✅ Calculated bias for {} stocks", results.len());

    // Step 4: Summary
    info!("\n📊 Step 4: Summary");
    info!("==================");
    info!("Total analyzed: {}", results.len());
    info!("  CE (Bullish): {}", ce_count);
    info!("  PE (Bearish): {}", pe_count);
    info!("  NO_TRADE (Sideways): {}", no_trade_count);

    // Show top 10 CE
    info!("\n📈 Top 10 CE Bias (Bullish - Trade ATM CE):");
    let mut ce_results: Vec<_> = results.iter()
        .filter(|r| r.bias == "CE")
        .collect();
    ce_results.sort_by(|a, b| b.adx.partial_cmp(&a.adx).unwrap());
    
    for (idx, result) in ce_results.iter().take(10).enumerate() {
        info!("  [{}] {} - ADX: {:.2}, +DI: {:.2}, -DI: {:.2}, Close: {:.2}",
              idx + 1, result.underlying, result.adx, result.plus_di, 
              result.minus_di, result.close_price);
    }

    // Show top 10 PE
    info!("\n📉 Top 10 PE Bias (Bearish - Trade ATM PE):");
    let mut pe_results: Vec<_> = results.iter()
        .filter(|r| r.bias == "PE")
        .collect();
    pe_results.sort_by(|a, b| b.adx.partial_cmp(&a.adx).unwrap());
    
    for (idx, result) in pe_results.iter().take(10).enumerate() {
        info!("  [{}] {} - ADX: {:.2}, +DI: {:.2}, -DI: {:.2}, Close: {:.2}",
              idx + 1, result.underlying, result.adx, result.plus_di, 
              result.minus_di, result.close_price);
    }

    // Step 5: Save results
    info!("\n💾 Step 5: Saving results...");
    tokio::fs::create_dir_all("data").await.ok();

    // Save complete results
    let results_json = serde_json::to_string_pretty(&results)?;
    tokio::fs::write("data/daily_bias_results.json", &results_json).await?;
    info!("✅ Saved complete results: data/daily_bias_results.json");

    // Save tradeable only (CE + PE, no NO_TRADE)
    let tradeable: Vec<_> = results.iter()
        .filter(|r| r.bias != "NO_TRADE")
        .cloned()
        .collect();
    let tradeable_json = serde_json::to_string_pretty(&tradeable)?;
    tokio::fs::write("data/daily_bias_tradeable.json", &tradeable_json).await?;
    info!("✅ Saved tradeable stocks: data/daily_bias_tradeable.json ({} stocks)", tradeable.len());

    // Save CE only
    let ce_only: Vec<_> = results.iter()
        .filter(|r| r.bias == "CE")
        .cloned()
        .collect();
    let ce_json = serde_json::to_string_pretty(&ce_only)?;
    tokio::fs::write("data/daily_bias_ce.json", &ce_json).await?;
    info!("✅ Saved CE bias: data/daily_bias_ce.json ({} stocks)", ce_only.len());

    // Save PE only
    let pe_only: Vec<_> = results.iter()
        .filter(|r| r.bias == "PE")
        .cloned()
        .collect();
    let pe_json = serde_json::to_string_pretty(&pe_only)?;
    tokio::fs::write("data/daily_bias_pe.json", &pe_json).await?;
    info!("✅ Saved PE bias: data/daily_bias_pe.json ({} stocks)", pe_only.len());

    info!("\n✅ Daily Bias Calculation Complete!");
    info!("====================================");
    info!("📁 Output Files:");
    info!("   1. data/daily_bias_tradeable.json ⭐ - BOTH CE & PE (NO_TRADE filtered)");
    info!("   2. data/daily_bias_ce.json - Bullish only");
    info!("   3. data/daily_bias_pe.json - Bearish only");
    info!("   4. data/daily_bias_results.json - Complete results");
    info!("\n📝 Next steps:");
    info!("   1. Review: data/daily_bias_tradeable.json");
    info!("   2. Select top stocks by ADX strength");
    info!("   3. Add to config.toml: trading_symbols = [\"RELIANCE\", \"TCS\", ...]");
    info!("   4. Run main bot: cargo run --release");

    Ok(())
}
