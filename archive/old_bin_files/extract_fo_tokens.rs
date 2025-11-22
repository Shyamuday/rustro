/// Extract NSE tokens for all F&O stocks from instrument cache
use rustro::broker::{AngelOneClient, InstrumentCache, TokenManager};
use rustro::config::load_config;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;

#[derive(Debug, Serialize, Deserialize)]
struct FoStock {
    id: u32,
    name: String,
    symbol: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct FoStockWithToken {
    id: u32,
    name: String,
    symbol: String,
    nse_token: String,
    trading_symbol: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("rustro=info")
        .init();

    info!("🚀 Extracting F&O stock tokens...");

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

    // Initialize instrument cache
    let instrument_cache = Arc::new(InstrumentCache::new(Arc::clone(&broker_client)));
    instrument_cache.initialize().await?;

    // Load F&O stock list
    let fo_stocks_json = tokio::fs::read_to_string("data/future-option-stock.json").await?;
    let fo_stocks: Vec<FoStock> = serde_json::from_str(&fo_stocks_json)?;
    info!("📋 Loaded {} F&O stocks", fo_stocks.len());

    // Get all instruments
    let all_instruments = instrument_cache.get_all_instruments().await;
    info!("📦 Total instruments: {}", all_instruments.len());

    // Build NSE name map (using 'name' field which matches F&O symbols)
    let mut nse_map: HashMap<String, (String, String)> = HashMap::new();
    for inst in &all_instruments {
        if inst.exch_seg == "NSE" && inst.instrument_type == "" {
            // Store (token, trading_symbol) using 'name' as key
            nse_map.insert(inst.name.clone(), (inst.token.clone(), inst.symbol.clone()));
        }
    }
    info!("🔍 Found {} NSE equity instruments", nse_map.len());

    // Match F&O stocks with NSE tokens
    let mut fo_stocks_with_tokens = Vec::new();
    let mut not_found = Vec::new();

    for stock in fo_stocks {
        // Try matching by name field (which is the actual symbol like "RELIANCE")
        if let Some((token, trading_symbol)) = nse_map.get(&stock.symbol) {
            fo_stocks_with_tokens.push(FoStockWithToken {
                id: stock.id,
                name: stock.name.clone(),
                symbol: stock.symbol.clone(),
                nse_token: token.clone(),
                trading_symbol: trading_symbol.clone(),
            });
            info!("✅ {} -> token: {}, symbol: {}", stock.symbol, token, trading_symbol);
        } else {
            not_found.push(stock.symbol.clone());
            info!("❌ {} -> NOT FOUND in NSE", stock.symbol);
        }
    }

    info!("✅ Matched {} stocks", fo_stocks_with_tokens.len());
    if !not_found.is_empty() {
        info!("⚠️  Not found: {} stocks", not_found.len());
        info!("   Symbols: {:?}", not_found);
    }

    // Save to JSON
    let output_json = serde_json::to_string_pretty(&fo_stocks_with_tokens)?;
    tokio::fs::write("data/fo_stocks_with_tokens.json", output_json).await?;
    info!("💾 Saved to data/fo_stocks_with_tokens.json");

    Ok(())
}
