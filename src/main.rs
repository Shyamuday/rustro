use tracing::info;

use rustro::app::TradingApp;
use rustro::config::load_config;
use rustro::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let config_path = std::env::var("CONFIG_PATH").unwrap_or_else(|_| "config.toml".into());
    let config = load_config(config_path)?;
    tracing_subscriber::fmt()
        .with_env_filter(&config.log_level)
        .init();
    info!(
        paper = config.enable_paper_trading,
        "Starting Rustro with Kotak Neo"
    );
    TradingApp::new(config).await?.run().await
}
