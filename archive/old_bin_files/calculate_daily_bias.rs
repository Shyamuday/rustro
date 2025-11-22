/// Calculate daily bias for all F&O underlyings
/// Usage: cargo run --release --bin calculate_daily_bias

use rustro::broker::{AngelOneClient, InstrumentCache, TokenExtractor};
use rustro::config::load_config;
use rustro::strategy::{DailyBiasCalculator, DailyBiasToken, BiasDirection};
use rustro::types::Bar;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

/// Extended daily bias with option tokens
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyBiasWithTokens {
    pub underlying: String,
    pub spot_token: String,
    pub bias: String,
    pub adx: f64,
    pub plus_di: f64,
    pub minus_di: f64,
    pub close_price: f64,
    pub atm_strike: i32,
    pub ce_token: Option<String>,
    pub ce_symbol: Option<String>,
    pub pe_token: Option<String>,
    pub pe_symbol: Option<String>,
    pub timestamp: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .init();

    info!("📊 Daily Bias Calculator");
    info!("========================");

    // Step 1: Load token list from daily_bias_tokens.json
    info!("\n📋 Step 1: Loading token list...");
    
    // Check if daily_bias_tokens.json exists and has valid data
    let tokens = if tokio::fs::try_exists("data/daily_bias_tokens.json").await.unwrap_or(false) {
        let token_json = tokio::fs::read_to_string("data/daily_bias_tokens.json").await?;
        let loaded_tokens: Vec<DailyBiasToken> = serde_json::from_str(&token_json)?;
        
        // Validate: Need at least 10 entries (indices + some stocks)
        if loaded_tokens.len() < 10 {
            warn!("⚠️  daily_bias_tokens.json has only {} entries (expected 100+)", loaded_tokens.len());
            warn!("   This seems incomplete. Regenerating token list...");
            
            // Automatically prepare tokens
            info!("\n🔄 Auto-generating token list...");
            prepare_token_list_automatically().await?;
            
            // Reload
            let token_json = tokio::fs::read_to_string("data/daily_bias_tokens.json").await?;
            serde_json::from_str(&token_json)?
        } else {
            info!("✅ Loaded {} underlyings from daily_bias_tokens.json", loaded_tokens.len());
            loaded_tokens
        }
    } else {
        error!("❌ File not found: data/daily_bias_tokens.json");
        info!("\n🔄 Auto-generating token list...");
        
        // Automatically prepare tokens
        prepare_token_list_automatically().await?;
        
        // Reload
        let token_json = tokio::fs::read_to_string("data/daily_bias_tokens.json").await?;
        serde_json::from_str(&token_json)?
    };
    
    if tokens.is_empty() {
        return Err("No tokens found after preparation. Please check instrument cache.".into());
    }
    
    info!("✅ Ready to process {} underlyings", tokens.len());

    // Step 2: Login to broker (or use existing tokens)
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

    // Step 2.5: Initialize instrument cache for option token lookup
    info!("\n📥 Step 2.5: Loading instrument cache...");
    let instrument_cache = Arc::new(InstrumentCache::new(Arc::clone(&broker)));
    instrument_cache.initialize().await?;
    let instruments = instrument_cache.get_all_instruments().await;
    let token_extractor = TokenExtractor::new(instruments.clone());
    info!("✅ Loaded {} instruments", instruments.len());

    // Step 3: Download daily bars for all tokens (last 3 months)
    info!("\n📥 Step 3: Downloading daily bars (last 90 days)...");
    info!("   This will take ~{} minutes for {} stocks (with rate limiting)...", 
          (tokens.len() * 200) / 60000 + 1, tokens.len());
    
    let mut bars_map: HashMap<String, Vec<Bar>> = HashMap::new();
    let to_date = chrono::Utc::now();
    let from_date = to_date - chrono::Duration::days(90); // 3 months

    for (idx, token) in tokens.iter().enumerate() {
        info!("   [{}/{}] Downloading {} (token: {})...", 
              idx + 1, tokens.len(), token.underlying, token.spot_token);

        match broker.get_candles(&token.spot_token, "ONE_DAY", from_date, to_date).await {
            Ok(bars) => {
                if !bars.is_empty() {
                    info!("      ✅ Got {} bars", bars.len());
                    bars_map.insert(token.spot_token.clone(), bars);
                } else {
                    info!("      ⚠️  No bars returned (market closed or invalid token)");
                }
            }
            Err(e) => {
                error!("      ❌ Failed: {}", e);
            }
        }

        // Rate limiting
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
    }

    info!("✅ Downloaded bars for {}/{} underlyings", bars_map.len(), tokens.len());

    // Validate: Need bars for at least some stocks
    if bars_map.is_empty() {
        error!("❌ No daily bars downloaded. Cannot calculate bias.");
        error!("   Possible reasons:");
        error!("   - Market is closed");
        error!("   - Invalid tokens");
        error!("   - Network issues");
        return Err("No bars available for calculation".into());
    }

    if bars_map.len() < 5 {
        warn!("⚠️  Only {} stocks have bars. Results may be limited.", bars_map.len());
    }

    // Step 4: Calculate daily bias
    info!("\n🧮 Step 4: Calculating daily bias...");
    let calculator = DailyBiasCalculator::new(
        config.daily_adx_period,
        config.daily_adx_threshold,
    );

    let biases = calculator.calculate_all_bias(&tokens, &bars_map);
    
    // Validate: Need at least some results
    if biases.is_empty() {
        error!("❌ No biases calculated. All stocks may have insufficient data.");
        error!("   Need at least {} daily bars per stock for ADX calculation.", config.daily_adx_period);
        return Err("No valid biases calculated".into());
    }
    
    info!("✅ Calculated bias for {} underlyings", biases.len());
    
    // Step 4.5: Find ATM CE/PE tokens for each bias
    info!("\n🔍 Step 4.5: Finding ATM option tokens...");
    let mut biases_with_tokens = Vec::new();
    let mut tokens_found = 0;
    let mut tokens_missing = 0;
    
    // Helper function to get strike increment
    let get_strike_increment = |underlying: &str| -> i32 {
        match underlying {
            "NIFTY" | "FINNIFTY" => 50,
            "BANKNIFTY" => 100,
            _ => 50, // Default for stocks
        }
    };
    
    for bias in &biases {
        // Calculate ATM strike
        let strike_increment = get_strike_increment(&bias.underlying);
        let atm_strike = ((bias.close_price / strike_increment as f64).round() 
                         * strike_increment as f64) as i32;
        
        // Get nearest expiry options for this underlying
        let asset_tokens = token_extractor.extract_asset_tokens(&bias.underlying);
        
        // Find ATM CE and PE tokens
        let mut ce_token = None;
        let mut ce_symbol = None;
        let mut pe_token = None;
        let mut pe_symbol = None;
        
        // Get nearest expiry
        let nearest_expiry = asset_tokens.options
            .iter()
            .map(|o| o.expiry.as_str())
            .min()
            .map(|s| s.to_string());
        
        let nearest_expiry_str = nearest_expiry.as_ref().map(|s| s.as_str());
        
        if let Some(expiry) = &nearest_expiry {
            // Find CE option at ATM strike
            if let Some(ce_opt) = asset_tokens.options.iter().find(|o| 
                o.strike as i32 == atm_strike && 
                o.option_type == "CE" && 
                o.expiry == *expiry
            ) {
                ce_token = Some(ce_opt.token.clone());
                ce_symbol = Some(ce_opt.symbol.clone());
            }
            
            // Find PE option at ATM strike
            if let Some(pe_opt) = asset_tokens.options.iter().find(|o| 
                o.strike as i32 == atm_strike && 
                o.option_type == "PE" && 
                o.expiry == *expiry
            ) {
                pe_token = Some(pe_opt.token.clone());
                pe_symbol = Some(pe_opt.symbol.clone());
            }
        }
        
        // Only add if we have at least one option token (CE or PE)
        if ce_token.is_some() || pe_token.is_some() {
            tokens_found += 1;
        } else {
            tokens_missing += 1;
            if tokens_missing <= 5 {
                warn!("⚠️  {}: No ATM option tokens found (strike: {}, expiry: {:?})", 
                      bias.underlying, atm_strike, nearest_expiry_str);
            }
        }
        
        biases_with_tokens.push(DailyBiasWithTokens {
            underlying: bias.underlying.clone(),
            spot_token: bias.spot_token.clone(),
            bias: bias.bias.as_str().to_string(),
            adx: bias.adx,
            plus_di: bias.plus_di,
            minus_di: bias.minus_di,
            close_price: bias.close_price,
            atm_strike,
            ce_token,
            ce_symbol,
            pe_token,
            pe_symbol,
            timestamp: bias.timestamp.to_rfc3339(),
        });
    }
    
    info!("✅ Found option tokens for {}/{} underlyings", tokens_found, biases_with_tokens.len());
    if tokens_missing > 0 {
        warn!("⚠️  {} underlyings missing option tokens", tokens_missing);
    }
    
    // Validate: Need at least some entries with option tokens
    if biases_with_tokens.is_empty() {
        error!("❌ No entries with option tokens. Cannot save results.");
        return Err("No valid entries with option tokens".into());
    }
    
    let entries_with_both_tokens = biases_with_tokens.iter()
        .filter(|b| b.ce_token.is_some() && b.pe_token.is_some())
        .count();
    info!("   {} entries have both CE and PE tokens", entries_with_both_tokens);
    
    // Step 5: Generate summary
    info!("\n📊 Step 5: Summary");
    info!("==================");
    
    let summary = DailyBiasCalculator::get_summary(&biases);
    info!("Total underlyings analyzed: {}", summary.total);
    info!("  CE (Bullish): {}", summary.ce_count);
    info!("  PE (Bearish): {}", summary.pe_count);
    info!("  NO_TRADE (Sideways): {}", summary.no_trade_count);

    // Step 6: Show tradeable underlyings
    info!("\n📈 CE Bias (Bullish - Trade Call Options):");
    info!("==========================================");
    let ce_biases = DailyBiasCalculator::filter_by_bias(&biases, BiasDirection::CE);
    for (idx, bias) in ce_biases.iter().take(10).enumerate() {
        info!("  [{}] {} - ADX: {:.2}, +DI: {:.2}, -DI: {:.2}, Close: {:.2}",
              idx + 1, bias.underlying, bias.adx, bias.plus_di, bias.minus_di, bias.close_price);
    }
    if ce_biases.len() > 10 {
        info!("  ... and {} more", ce_biases.len() - 10);
    }

    info!("\n📉 PE Bias (Bearish - Trade Put Options):");
    info!("==========================================");
    let pe_biases = DailyBiasCalculator::filter_by_bias(&biases, BiasDirection::PE);
    for (idx, bias) in pe_biases.iter().take(10).enumerate() {
        info!("  [{}] {} - ADX: {:.2}, +DI: {:.2}, -DI: {:.2}, Close: {:.2}",
              idx + 1, bias.underlying, bias.adx, bias.plus_di, bias.minus_di, bias.close_price);
    }
    if pe_biases.len() > 10 {
        info!("  ... and {} more", pe_biases.len() - 10);
    }

    // Step 7: Save results to JSON
    info!("\n💾 Step 6: Saving results...");
    tokio::fs::create_dir_all("data").await.ok();
    
    // Save complete results WITH option tokens (all stocks including NO_TRADE)
    let results_json = serde_json::to_string_pretty(&biases_with_tokens)?;
    tokio::fs::write("data/daily_bias_results.json", &results_json).await?;
    info!("✅ Saved complete results to: data/daily_bias_results.json");
    info!("   Total: {} underlyings (CE: {}, PE: {}, NO_TRADE: {})", 
          biases.len(), ce_biases.len(), pe_biases.len(), summary.no_trade_count);
    
    // Save TRADEABLE stocks only WITH option tokens (CE + PE, excluding NO_TRADE)
    let tradeable_biases: Vec<_> = biases_with_tokens.iter()
        .filter(|b| b.bias != "NO_TRADE")
        .cloned()
        .collect();
    
    let tradeable_json = serde_json::to_string_pretty(&tradeable_biases)?;
    tokio::fs::write("data/daily_bias_tradeable.json", &tradeable_json).await?;
    info!("✅ Saved tradeable stocks to: data/daily_bias_tradeable.json");
    info!("   Tradeable: {} underlyings (filtered out {} directionless)", 
          tradeable_biases.len(), summary.no_trade_count);
    
    // Also save separate CE and PE lists WITH option tokens for convenience
    let ce_biases_with_tokens: Vec<_> = biases_with_tokens.iter()
        .filter(|b| b.bias == "CE")
        .cloned()
        .collect();
    let ce_json = serde_json::to_string_pretty(&ce_biases_with_tokens)?;
    tokio::fs::write("data/daily_bias_ce.json", &ce_json).await?;
    
    let pe_biases_with_tokens: Vec<_> = biases_with_tokens.iter()
        .filter(|b| b.bias == "PE")
        .cloned()
        .collect();
    let pe_json = serde_json::to_string_pretty(&pe_biases_with_tokens)?;
    tokio::fs::write("data/daily_bias_pe.json", &pe_json).await?;
    
    info!("✅ Saved filtered lists:");
    info!("   - data/daily_bias_ce.json ({} bullish stocks - trade ATM CE)", ce_biases.len());
    info!("   - data/daily_bias_pe.json ({} bearish stocks - trade ATM PE)", pe_biases.len());

    info!("\n✅ Daily Bias Calculation Complete!");
    info!("===================================");
    info!("📁 Output Files:");
    info!("   1. data/daily_bias_tradeable.json - BOTH CE & PE (directionless filtered out)");
    info!("   2. data/daily_bias_ce.json - Bullish only (trade ATM CE options)");
    info!("   3. data/daily_bias_pe.json - Bearish only (trade ATM PE options)");
    info!("   4. data/daily_bias_results.json - Complete results (all stocks)");
    info!("\n📝 Next steps:");
    info!("   1. Review: data/daily_bias_tradeable.json");
    info!("   2. For each stock, trade ATM CE if bias=CE, ATM PE if bias=PE");
    info!("   3. Add selected stocks to config.toml trading_symbols");
    info!("   4. Run main bot to monitor hourly crossovers");

    Ok(())
}

/// Automatically prepare token list if missing or invalid
async fn prepare_token_list_automatically() -> Result<(), Box<dyn std::error::Error>> {
    use rustro::broker::{AngelOneClient, InstrumentCache, TokenExtractor};
    use rustro::config::load_config;
    use std::sync::Arc;
    
    info!("📥 Downloading instrument master...");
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

    // Try to use existing tokens
    match token_manager.load_from_file().await {
        Ok(_) => {
            if !token_manager.is_valid().await {
                info!("🔄 Tokens expired - logging in...");
                broker.login().await?;
            }
        }
        Err(_) => {
            info!("🆕 No tokens found - logging in...");
            broker.login().await?;
        }
    }

    let instrument_cache = Arc::new(InstrumentCache::new(broker.clone()));
    instrument_cache.initialize().await?;
    
    let instruments = instrument_cache.get_all_instruments().await;
    info!("✅ Loaded {} instruments", instruments.len());

    let extractor = TokenExtractor::new(instruments);

    let mut daily_bias_tokens = Vec::new();

    // Add indices
    info!("📈 Processing Indices...");
    let indices = vec!["NIFTY", "BANKNIFTY", "FINNIFTY"];
    for index in indices {
        let tokens = extractor.extract_asset_tokens(index);
        if let (Some(spot_token), Some(spot_symbol)) = (tokens.spot_token, tokens.spot_symbol) {
            daily_bias_tokens.push(DailyBiasToken {
                underlying: index.to_string(),
                spot_token,
                spot_symbol,
                asset_type: "INDEX".to_string(),
            });
            info!("  ✅ {}", index);
        }
    }

    // Add F&O stocks
    info!("📊 Processing F&O Stocks...");
    let all_stocks = extractor.get_all_fno_stocks();
    info!("  Found {} F&O stocks", all_stocks.len());
    
    let mut processed = 0;
    let mut failed = 0;
    
    for (idx, stock) in all_stocks.iter().enumerate() {
        if idx % 20 == 0 && idx > 0 {
            info!("  Progress: {}/{}", idx, all_stocks.len());
        }
        
        let tokens = extractor.extract_asset_tokens(stock);
        if let (Some(spot_token), Some(spot_symbol)) = (tokens.spot_token, tokens.spot_symbol) {
            daily_bias_tokens.push(DailyBiasToken {
                underlying: stock.clone(),
                spot_token,
                spot_symbol,
                asset_type: "STOCK".to_string(),
            });
            processed += 1;
        } else {
            failed += 1;
        }
    }

    info!("  ✅ Processed: {}", processed);
    if failed > 0 {
        info!("  ⚠️  Failed: {} (no spot token)", failed);
    }

    // Save to JSON
    info!("💾 Saving token list...");
    tokio::fs::create_dir_all("data").await.ok();
    
    let json = serde_json::to_string_pretty(&daily_bias_tokens)?;
    tokio::fs::write("data/daily_bias_tokens.json", &json).await?;
    
    info!("✅ Saved {} tokens to: data/daily_bias_tokens.json", daily_bias_tokens.len());
    
    Ok(())
}

