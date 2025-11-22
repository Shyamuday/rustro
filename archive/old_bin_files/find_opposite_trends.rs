/// Find stocks with opposite hourly trend vs daily bias
/// Usage: cargo run --bin find_opposite_trends

use rustro::strategy::{BiasDirection, DailyBiasCalculator};
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::{info, warn};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OppositeTrendCandidate {
    pub underlying: String,
    pub spot_token: String,
    pub daily_bias: String,
    pub daily_adx: f64,
    pub daily_plus_di: f64,
    pub daily_minus_di: f64,
    pub hourly_direction: String,
    pub hourly_adx: f64,
    pub hourly_plus_di: f64,
    pub hourly_minus_di: f64,
    pub close_price: f64,
    pub timestamp: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("🔍 Opposite Trend Finder");
    info!("========================");

    // Step 1: Load daily bias results
    info!("\n📋 Step 1: Loading daily bias results...");
    let bias_json = tokio::fs::read_to_string("data/daily_bias_tradeable.json").await?;
    let bias_results: Vec<DailyBiasResult> = serde_json::from_str(&bias_json)?;
    info!("✅ Loaded {} tradeable stocks", bias_results.len());

    // Step 2: Load hourly data for each stock
    info!("\n📊 Step 2: Loading hourly data...");
    let mut hourly_bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
    let mut loaded_count = 0;
    let mut missing_count = 0;

    for bias in &bias_results {
        let filename = format!("data/bias_trading/stocks/{}_hourly.jsonl", bias.underlying);
        
        if let Ok(content) = tokio::fs::read_to_string(&filename).await {
            let mut bars = Vec::new();
            for line in content.lines() {
                if let Ok(bar) = serde_json::from_str::<Bar>(line) {
                    bars.push(bar);
                }
            }
            
            if !bars.is_empty() {
                hourly_bars_map.insert(bias.spot_token.clone(), bars);
                loaded_count += 1;
            }
        } else {
            missing_count += 1;
        }
    }

    info!("✅ Loaded hourly data for {} stocks ({} missing)", loaded_count, missing_count);

    if hourly_bars_map.is_empty() {
        warn!("❌ No hourly data found!");
        info!("\n📝 Please run first: cargo run --bin download_bias_options_data");
        return Err("No hourly data available".into());
    }

    // Step 3: Find opposite trend candidates
    info!("\n🔍 Step 3: Finding opposite trend candidates...");
    info!("   Looking for: Daily CE + Hourly PE, or Daily PE + Hourly CE");
    
    let hourly_adx_period = 14;
    let hourly_adx_threshold = 25.0;
    
    let mut candidates = Vec::new();

    for bias in &bias_results {
        // Skip NoTrade
        if bias.bias == "NO_TRADE" {
            continue;
        }

        // Get hourly bars
        if let Some(hourly_bars) = hourly_bars_map.get(&bias.spot_token) {
            if hourly_bars.len() < hourly_adx_period + 1 {
                continue;
            }

            // Calculate hourly ADX/DMI
            if let Some((hourly_adx, hourly_plus_di, hourly_minus_di)) = 
                rustro::strategy::indicators::calculate_adx(hourly_bars, hourly_adx_period)
            {
                // Check if hourly ADX is strong enough
                if hourly_adx < hourly_adx_threshold {
                    continue;
                }

                // Determine hourly direction
                let hourly_direction = if hourly_plus_di > hourly_minus_di {
                    "CE"
                } else {
                    "PE"
                };

                // Check if opposite to daily bias
                let is_opposite = match bias.bias.as_str() {
                    "CE" => hourly_direction == "PE",  // Daily bullish, hourly bearish
                    "PE" => hourly_direction == "CE",  // Daily bearish, hourly bullish
                    _ => false,
                };

                if is_opposite {
                    info!("   🎯 {} - Daily: {}, Hourly: {} (OPPOSITE)", 
                          bias.underlying, bias.bias, hourly_direction);
                    
                    candidates.push(OppositeTrendCandidate {
                        underlying: bias.underlying.clone(),
                        spot_token: bias.spot_token.clone(),
                        daily_bias: bias.bias.clone(),
                        daily_adx: bias.adx,
                        daily_plus_di: bias.plus_di,
                        daily_minus_di: bias.minus_di,
                        hourly_direction: hourly_direction.to_string(),
                        hourly_adx,
                        hourly_plus_di,
                        hourly_minus_di,
                        close_price: bias.close_price,
                        timestamp: bias.timestamp.clone(),
                    });
                }
            }
        }
    }

    info!("\n📊 Summary:");
    info!("   Total analyzed: {}", bias_results.len());
    info!("   Opposite trends found: {}", candidates.len());

    // Separate by type
    let daily_ce_hourly_pe: Vec<_> = candidates.iter()
        .filter(|c| c.daily_bias == "CE")
        .collect();
    
    let daily_pe_hourly_ce: Vec<_> = candidates.iter()
        .filter(|c| c.daily_bias == "PE")
        .collect();

    info!("\n📈 Daily CE + Hourly PE (Bullish daily, Bearish hourly): {}", daily_ce_hourly_pe.len());
    for (idx, candidate) in daily_ce_hourly_pe.iter().take(10).enumerate() {
        info!("   [{}] {} - Daily ADX: {:.2}, Hourly ADX: {:.2}", 
              idx + 1, candidate.underlying, candidate.daily_adx, candidate.hourly_adx);
    }

    info!("\n📉 Daily PE + Hourly CE (Bearish daily, Bullish hourly): {}", daily_pe_hourly_ce.len());
    for (idx, candidate) in daily_pe_hourly_ce.iter().take(10).enumerate() {
        info!("   [{}] {} - Daily ADX: {:.2}, Hourly ADX: {:.2}", 
              idx + 1, candidate.underlying, candidate.daily_adx, candidate.hourly_adx);
    }

    // Step 4: Save results
    info!("\n💾 Step 4: Saving results...");
    tokio::fs::create_dir_all("data").await.ok();

    // Save all opposite trend candidates
    let all_json = serde_json::to_string_pretty(&candidates)?;
    tokio::fs::write("data/opposite_trend_candidates.json", &all_json).await?;
    info!("✅ Saved: data/opposite_trend_candidates.json ({} candidates)", candidates.len());

    // Save daily CE + hourly PE
    let ce_pe_candidates: Vec<_> = candidates.iter()
        .filter(|c| c.daily_bias == "CE")
        .cloned()
        .collect();
    let ce_pe_json = serde_json::to_string_pretty(&ce_pe_candidates)?;
    tokio::fs::write("data/daily_ce_hourly_pe.json", &ce_pe_json).await?;
    info!("✅ Saved: data/daily_ce_hourly_pe.json ({} candidates)", ce_pe_candidates.len());

    // Save daily PE + hourly CE
    let pe_ce_candidates: Vec<_> = candidates.iter()
        .filter(|c| c.daily_bias == "PE")
        .cloned()
        .collect();
    let pe_ce_json = serde_json::to_string_pretty(&pe_ce_candidates)?;
    tokio::fs::write("data/daily_pe_hourly_ce.json", &pe_ce_json).await?;
    info!("✅ Saved: data/daily_pe_hourly_ce.json ({} candidates)", pe_ce_candidates.len());

    info!("\n✅ Opposite Trend Analysis Complete!");
    info!("=====================================");
    info!("📁 Output Files:");
    info!("   1. data/opposite_trend_candidates.json ⭐ - All candidates");
    info!("   2. data/daily_ce_hourly_pe.json - Bullish daily, Bearish hourly");
    info!("   3. data/daily_pe_hourly_ce.json - Bearish daily, Bullish hourly");
    info!("\n💡 Trading Strategy:");
    info!("   - Daily CE + Hourly PE: Wait for hourly reversal to CE, trade CE options");
    info!("   - Daily PE + Hourly CE: Wait for hourly reversal to PE, trade PE options");

    Ok(())
}
