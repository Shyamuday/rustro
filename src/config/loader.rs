use crate::error::{Result, TradingError};
use crate::types::Config;
/// Configuration loading from TOML file
use std::path::Path;

pub fn load_config<P: AsRef<Path>>(path: P) -> Result<Config> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| TradingError::ConfigError(format!("Failed to read config file: {}", e)))?;

    let config: Config = toml::from_str(&content)
        .map_err(|e| TradingError::ConfigError(format!("Failed to parse config: {}", e)))?;

    // Validate config
    validate_config(&config)?;

    Ok(config)
}

fn validate_config(config: &Config) -> Result<()> {
    let parse_time = |value: &str| {
        chrono::NaiveTime::parse_from_str(value, "%H:%M:%S").map_err(|_| {
            TradingError::ConfigError(format!("Invalid market time {value:?}, expected HH:MM:SS"))
        })
    };
    let start = parse_time(&config.entry_window_start)?;
    let end = parse_time(&config.entry_window_end)?;
    let exit = parse_time(&config.eod_exit_time)?;
    let close = parse_time(&config.market_close_time)?;
    let open = chrono::NaiveTime::from_hms_opt(9, 15, 0).unwrap();
    if start < open || start >= end || end > exit || exit >= close {
        return Err(TradingError::ConfigError(
            "Expected market open <= entry start < entry end <= EOD exit < market close".into(),
        ));
    }
    if !config.capital.is_finite()
        || config.capital <= 0.0
        || config.max_positions == 0
        || config.rate_limit_historical == 0
        || config.rate_limit_market_data == 0
        || config.rate_limit_orders == 0
    {
        return Err(TradingError::ConfigError(
            "Capital, max positions and API rate limits must be positive".into(),
        ));
    }
    if !(0.0..=config.price_band_pct).contains(&config.execution_slippage_pct) {
        return Err(TradingError::ConfigError(
            "Execution slippage must be within the configured price band".into(),
        ));
    }
    for holiday in &config.extra_market_holidays {
        chrono::NaiveDate::parse_from_str(holiday, "%Y-%m-%d").map_err(|_| {
            TradingError::ConfigError(format!("Invalid holiday {holiday:?}, expected YYYY-MM-DD"))
        })?;
    }

    // Validate risk parameters
    if !(0.0 < config.option_stop_loss_pct && config.option_stop_loss_pct < 1.0) {
        return Err(TradingError::ConfigError(format!(
            "Invalid option_stop_loss_pct: {}",
            config.option_stop_loss_pct
        )));
    }

    if !(0.0 < config.daily_loss_limit_pct && config.daily_loss_limit_pct <= 100.0) {
        return Err(TradingError::ConfigError(format!(
            "Invalid daily_loss_limit_pct: {}",
            config.daily_loss_limit_pct
        )));
    }

    if !(0.0 < config.base_position_size_pct && config.base_position_size_pct <= 100.0)
        || !(0.0 < config.trail_gap_pct && config.trail_gap_pct < 1.0)
        || !(0.0 < config.trail_activate_pnl_pct && config.trail_activate_pnl_pct < 1.0)
        || !(0.0 < config.price_band_pct && config.price_band_pct < 1.0)
    {
        return Err(TradingError::ConfigError(
            "Invalid position sizing, trailing stop or price-band settings".into(),
        ));
    }

    // Validate VIX thresholds
    if config.vix_spike_threshold <= config.vix_resume_threshold {
        return Err(TradingError::ConfigError(
            "vix_spike_threshold must be > vix_resume_threshold".to_string(),
        ));
    }

    // Validate periods
    if config.daily_adx_period < 2 || config.hourly_adx_period < 2 {
        return Err(TradingError::ConfigError(
            "ADX periods must be >= 2".to_string(),
        ));
    }

    Ok(())
}
