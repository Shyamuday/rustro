use std::sync::Arc;

use chrono::{Duration, Utc};
use rustro::{broker::KotakClient, config::load_config, Result, TradingError};

#[tokio::main]
async fn main() -> Result<()> {
    let config_path = std::env::var("CONFIG_PATH").unwrap_or_else(|_| "config.toml".into());
    let broker = Arc::new(KotakClient::from_env(&load_config(config_path)?)?);
    broker.authenticate().await?;
    println!("Kotak Neo direct login succeeded.");

    let mut args = std::env::args().skip(1);
    let first = args.next();
    let stream_check = first.as_deref() == Some("--websocket");
    let symbol = if stream_check { args.next() } else { first }
        .unwrap_or_else(|| "RELIANCE".into())
        .to_uppercase();
    let instruments = broker.download_instrument_master().await?;
    let instrument = instruments
        .iter()
        .find(|item| item.exch_seg == "NSE" && item.symbol == format!("{symbol}-EQ"))
        .ok_or_else(|| TradingError::InstrumentNotFound(symbol.clone()))?;
    if stream_check {
        let quote = broker.check_websockets("NSE", &instrument.token).await?;
        println!(
            "Kotak market and order WebSockets connected. {symbol} streamed at {:.2}.",
            quote.price
        );
        return Ok(());
    }
    let now = Utc::now();
    let price = broker.get_ltp("NSE", &instrument.token).await?;
    let bars = broker
        .get_candles(&instrument.token, "D", now - Duration::days(30), now)
        .await?;
    if bars.is_empty() {
        return Err(TradingError::MissingData(format!(
            "No daily Kotak candles for {symbol}"
        )));
    }
    println!(
        "{symbol} last traded price {price:.2}, {} completed daily candles.",
        bars.len()
    );
    Ok(())
}
