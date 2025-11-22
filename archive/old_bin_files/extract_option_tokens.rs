/// Extract ATM CE/PE option tokens based on daily bias
/// Usage: cargo run --bin extract_option_tokens

use rustro::broker::{AngelOneClient, InstrumentCache};
use rustro::config::load_config;
use rustro::types::Instrument;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("🎯 Option Token Extractor");
    info!("=========================");

    // Step 1: Load daily bias results
    info!("\n📋 Step 1: Loading daily bias results...");
    let bias_json = tokio::fs::read_to_string("data/daily_bias_tradeable.json").await?;
    let bias_results: Vec<DailyBiasResult> = serde_json::from_str(&bias_json)?;
    info!("✅ Loaded {} tradeable stocks", bias_results.len());

    // Step 2: Load instrument cache
    info!("\n📥 Step 2: Loading instrument cache...");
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
    
    let instrument_cache = Arc::new(InstrumentCache::new(Arc::clone(&broker)));
    instrument_cache.initialize().await?;
    let instruments = instrument_cache.get_all_instruments().await;
    info!("✅ Loaded {} instruments", instruments.len());

    // Step 3: Extract option tokens
    info!("\n🔍 Step 3: Extracting ATM CE/PE option tokens...");
    let mut results = Vec::new();
    let mut found_count = 0;
    let mut missing_count = 0;

    for bias in &bias_results {
        // Calculate ATM strike based on close price
        let strike_increment = get_strike_increment(&bias.underlying);
        let atm_strike = ((bias.close_price / strike_increment as f64).round() 
                         * strike_increment as f64) as i32;
        
        // Strikes in instrument cache are multiplied by 100
        let atm_strike_cache = (atm_strike * 100) as f64;

        // Find matching options in NFO segment
        let nfo_options: Vec<_> = instruments.iter()
            .filter(|inst| {
                inst.exch_seg == "NFO" 
                && inst.name == bias.underlying
                && inst.instrument_type == "OPTSTK"
            })
            .collect();

        if nfo_options.is_empty() {
            warn!("   {} - No NFO options found", bias.underlying);
            missing_count += 1;
            continue;
        }

        // Find nearest expiry
        let nearest_expiry = find_nearest_expiry(&nfo_options);
        
        if nearest_expiry.is_none() {
            warn!("   {} - No expiry found", bias.underlying);
            missing_count += 1;
            continue;
        }

        let expiry = nearest_expiry.unwrap();

        // Find ATM CE and PE at nearest expiry
        let mut ce_option = None;
        let mut pe_option = None;

        for inst in &nfo_options {
            if inst.expiry != expiry {
                continue;
            }

            let strike_diff = (inst.strike - atm_strike_cache).abs();
            
            // Match strike within tolerance (strike_increment * 100)
            if strike_diff <= (strike_increment * 100) as f64 {
                // Check if symbol ends with CE or PE (not just contains)
                if inst.symbol.ends_with("CE") && ce_option.is_none() {
                    ce_option = Some(OptionToken {
                        token: inst.token.clone(),
                        symbol: inst.symbol.clone(),
                        name: inst.name.clone(),
                        expiry: inst.expiry.clone(),
                        strike: inst.strike,
                        lotsize: inst.lotsize,
                        instrument_type: inst.instrument_type.clone(),
                        exch_seg: inst.exch_seg.clone(),
                        tick_size: inst.tick_size,
                    });
                } else if inst.symbol.ends_with("PE") && pe_option.is_none() {
                    pe_option = Some(OptionToken {
                        token: inst.token.clone(),
                        symbol: inst.symbol.clone(),
                        name: inst.name.clone(),
                        expiry: inst.expiry.clone(),
                        strike: inst.strike,
                        lotsize: inst.lotsize,
                        instrument_type: inst.instrument_type.clone(),
                        exch_seg: inst.exch_seg.clone(),
                        tick_size: inst.tick_size,
                    });
                }
            }

            if ce_option.is_some() && pe_option.is_some() {
                break;
            }
        }

        if ce_option.is_some() && pe_option.is_some() {
            found_count += 1;
            info!("   ✅ {} - ATM: {}, Expiry: {}", bias.underlying, atm_strike, expiry);
        } else {
            warn!("   ⚠️  {} - ATM: {}, Missing: {}", 
                  bias.underlying, atm_strike,
                  if ce_option.is_none() && pe_option.is_none() { "CE & PE" }
                  else if ce_option.is_none() { "CE" }
                  else { "PE" });
            missing_count += 1;
        }

        results.push(BiasWithOptions {
            underlying: bias.underlying.clone(),
            spot_token: bias.spot_token.clone(),
            bias: bias.bias.clone(),
            adx: bias.adx,
            plus_di: bias.plus_di,
            minus_di: bias.minus_di,
            close_price: bias.close_price,
            atm_strike,
            ce_option,
            pe_option,
            timestamp: bias.timestamp.clone(),
        });
    }

    info!("\n📊 Summary:");
    info!("   Found options: {}", found_count);
    info!("   Missing options: {}", missing_count);

    // Step 4: Save results
    info!("\n💾 Step 4: Saving results...");
    tokio::fs::create_dir_all("data").await.ok();

    // Save all results with options
    let all_json = serde_json::to_string_pretty(&results)?;
    tokio::fs::write("data/daily_bias_with_options.json", &all_json).await?;
    info!("✅ Saved: data/daily_bias_with_options.json");

    // Save only stocks with both CE and PE found
    let complete: Vec<_> = results.iter()
        .filter(|r| r.ce_option.is_some() && r.pe_option.is_some())
        .cloned()
        .collect();
    let complete_json = serde_json::to_string_pretty(&complete)?;
    tokio::fs::write("data/daily_bias_complete_options.json", &complete_json).await?;
    info!("✅ Saved: data/daily_bias_complete_options.json ({} stocks)", complete.len());

    // Save CE tokens for download
    let ce_tokens: Vec<_> = results.iter()
        .filter(|r| r.bias == "CE" && r.ce_option.is_some())
        .map(|r| r.ce_option.as_ref().unwrap().clone())
        .collect();
    let ce_tokens_json = serde_json::to_string_pretty(&ce_tokens)?;
    tokio::fs::write("data/ce_option_tokens.json", &ce_tokens_json).await?;
    info!("✅ Saved: data/ce_option_tokens.json ({} tokens)", ce_tokens.len());

    // Save PE tokens for download
    let pe_tokens: Vec<_> = results.iter()
        .filter(|r| r.bias == "PE" && r.pe_option.is_some())
        .map(|r| r.pe_option.as_ref().unwrap().clone())
        .collect();
    let pe_tokens_json = serde_json::to_string_pretty(&pe_tokens)?;
    tokio::fs::write("data/pe_option_tokens.json", &pe_tokens_json).await?;
    info!("✅ Saved: data/pe_option_tokens.json ({} tokens)", pe_tokens.len());

    info!("\n✅ Option Token Extraction Complete!");
    info!("=====================================");
    info!("📁 Output Files:");
    info!("   1. data/daily_bias_complete_options.json ⭐ - Stocks with both CE & PE");
    info!("   2. data/ce_option_tokens.json - CE tokens for bullish stocks");
    info!("   3. data/pe_option_tokens.json - PE tokens for bearish stocks");
    info!("   4. data/daily_bias_with_options.json - All results");

    Ok(())
}

fn get_strike_increment(symbol: &str) -> i32 {
    match symbol {
        "NIFTY" | "FINNIFTY" => 50,
        "BANKNIFTY" => 100,
        "MIDCPNIFTY" => 25,
        _ => 50, // Default for stocks
    }
}

fn find_nearest_expiry(options: &[&Instrument]) -> Option<String> {
    use chrono::NaiveDate;
    
    let mut expiries: Vec<String> = options.iter()
        .map(|opt| opt.expiry.clone())
        .collect();
    
    expiries.sort();
    expiries.dedup();
    
    // Parse and find nearest future expiry
    let today = chrono::Utc::now().date_naive();
    
    for expiry_str in &expiries {
        if let Ok(expiry_date) = NaiveDate::parse_from_str(expiry_str, "%d%b%Y") {
            if expiry_date >= today {
                return Some(expiry_str.clone());
            }
        }
    }
    
    None
}
