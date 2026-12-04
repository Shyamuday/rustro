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

pub(crate) fn validate_config(config: &Config) -> Result<()> {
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
    let regular_close = chrono::NaiveTime::from_hms_opt(15, 30, 0).unwrap();
    if start < open || start >= end || end > exit || exit >= close || close > regular_close {
        return Err(TradingError::ConfigError(
            "Expected market open <= entry start < entry end <= EOD exit < market close <= 15:30 IST".into(),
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

    if config.bar_ready_grace_sec >= 3600
        || !(1..=3600).contains(&config.data_gap_threshold_sec)
        || !(1..=600).contains(&config.recovery_timeout_sec)
    {
        return Err(TradingError::ConfigError(
            "Invalid candle grace, quote freshness interval, or shutdown recovery timeout".into(),
        ));
    }

    let multipliers = [
        config.vix_mult_anchors.vix_12_or_below,
        config.vix_mult_anchors.vix_20,
        config.vix_mult_anchors.vix_30,
        config.vix_mult_anchors.vix_30_or_above,
        config.dte_mult.gte_5_days,
        config.dte_mult.days_2_to_4,
        config.dte_mult.day_1,
    ];
    if multipliers
        .into_iter()
        .any(|value| !value.is_finite() || value <= 0.0)
    {
        return Err(TradingError::ConfigError(
            "VIX and expiry sizing multipliers must be finite and positive".into(),
        ));
    }

    // Validate VIX thresholds
    if !config.vix_spike_threshold.is_finite()
        || !(0.0 < config.vix_resume_threshold
            && config.vix_resume_threshold <= config.vix_threshold
            && config.vix_threshold <= config.vix_spike_threshold
            && config.vix_resume_threshold < config.vix_spike_threshold)
    {
        return Err(TradingError::ConfigError(
            "Expected 0 < VIX resume <= entry ceiling <= spike, with resume below spike"
                .to_string(),
        ));
    }

    // Validate periods
    if !(2..=60).contains(&config.daily_adx_period)
        || !(2..=120).contains(&config.hourly_adx_period)
        || !(0.0..=100.0).contains(&config.daily_adx_threshold)
        || !(0.0..=100.0).contains(&config.hourly_adx_threshold)
    {
        return Err(TradingError::ConfigError(
            "ADX periods must fit the candle history and thresholds must be 0?100".to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_market_and_risk_settings() {
        let mut config: Config = toml::from_str(include_str!("../../config.toml")).unwrap();
        assert!(validate_config(&config).is_ok());
        config.vix_spike_threshold = f64::NAN;
        assert!(validate_config(&config).is_err());
        config.vix_spike_threshold = 30.0;
        config.market_close_time = "16:00:00".into();
        assert!(validate_config(&config).is_err());
    }
}
