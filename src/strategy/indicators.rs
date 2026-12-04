/// Calculate Wilder-smoothed ADX, +DI and -DI.
use crate::types::Bar;

pub fn calculate_adx(bars: &[Bar], period: usize) -> Option<(f64, f64, f64)> {
    if period == 0 || bars.len() < period.checked_mul(2)? {
        return None;
    }
    let mut tr = 0.0;
    let mut plus = 0.0;
    let mut minus = 0.0;
    let mut dx_sum = 0.0;
    let mut adx = 0.0;
    let mut plus_di = 0.0;
    let mut minus_di = 0.0;
    let smoothing = period as f64;

    for (index, pair) in bars.windows(2).enumerate() {
        let (previous, current) = (&pair[0], &pair[1]);
        let up = current.high - previous.high;
        let down = previous.low - current.low;
        let tr_sample = (current.high - current.low)
            .max((current.high - previous.close).abs())
            .max((current.low - previous.close).abs());
        let plus_sample = if up > down && up > 0.0 { up } else { 0.0 };
        let minus_sample = if down > up && down > 0.0 { down } else { 0.0 };
        if index >= period {
            tr -= tr / smoothing;
            plus -= plus / smoothing;
            minus -= minus / smoothing;
        }
        tr += tr_sample;
        plus += plus_sample;
        minus += minus_sample;

        if index + 1 < period {
            continue;
        }
        plus_di = if tr > 0.0 { 100.0 * plus / tr } else { 0.0 };
        minus_di = if tr > 0.0 { 100.0 * minus / tr } else { 0.0 };
        let di_sum = plus_di + minus_di;
        let dx = if di_sum > 0.0 { 100.0 * (plus_di - minus_di).abs() / di_sum } else { 0.0 };
        if index + 2 <= 2 * period {
            dx_sum += dx;
            adx = dx_sum / smoothing;
        } else {
            adx += (dx - adx) / smoothing;
        }
    }
    Some((adx, plus_di, minus_di))
}

/// Wilder's smoothing (EMA-like with 1/period factor)
fn wilder_smooth(values: &[f64], period: usize) -> Option<f64> {
    if values.len() < period {
        return None;
    }
    
    // Initial average
    let mut smoothed: f64 = values.iter().take(period).sum::<f64>() / period as f64;
    
    // Smooth the rest
    for i in period..values.len() {
        smoothed = ((period - 1) as f64 * smoothed + values[i]) / period as f64;
    }
    
    Some(smoothed)
}

/// Calculate RSI (Relative Strength Index)
pub fn calculate_rsi(bars: &[Bar], period: usize) -> Option<f64> {
    if bars.len() < period + 1 {
        return None;
    }
    
    let mut gains = Vec::new();
    let mut losses = Vec::new();
    
    for i in 1..bars.len() {
        let change = bars[i].close - bars[i - 1].close;
        if change > 0.0 {
            gains.push(change);
            losses.push(0.0);
        } else {
            gains.push(0.0);
            losses.push(change.abs());
        }
    }
    
    if gains.len() < period {
        return None;
    }
    
    // Calculate average gain and loss
    let avg_gain: f64 = gains.iter().rev().take(period).sum::<f64>() / period as f64;
    let avg_loss: f64 = losses.iter().rev().take(period).sum::<f64>() / period as f64;
    
    if avg_loss == 0.0 {
        return Some(100.0);
    }
    
    let rs = avg_gain / avg_loss;
    let rsi = 100.0 - (100.0 / (1.0 + rs));
    
    Some(rsi)
}

/// Calculate EMA (Exponential Moving Average)
pub fn calculate_ema(bars: &[Bar], period: usize) -> Option<f64> {
    if bars.len() < period {
        return None;
    }
    
    // Calculate initial SMA
    let sma: f64 = bars.iter()
        .rev()
        .take(period)
        .map(|b| b.close)
        .sum::<f64>() / period as f64;
    
    // Calculate multiplier
    let multiplier = 2.0 / (period as f64 + 1.0);
    
    // Calculate EMA starting from SMA
    let mut ema = sma;
    for bar in bars.iter().rev().take(period).skip(period) {
        ema = (bar.close - ema) * multiplier + ema;
    }
    
    Some(ema)
}

/// Calculate VWAP (Volume Weighted Average Price)
pub fn calculate_vwap(bars: &[Bar]) -> Option<f64> {
    if bars.is_empty() {
        return None;
    }
    
    let mut cumulative_tpv = 0.0;
    let mut cumulative_volume = 0i64;
    
    for bar in bars {
        let typical_price = (bar.high + bar.low + bar.close) / 3.0;
        cumulative_tpv += typical_price * bar.volume as f64;
        cumulative_volume += bar.volume;
    }
    
    if cumulative_volume == 0 {
        return None;
    }
    
    Some(cumulative_tpv / cumulative_volume as f64)
}

/// Calculate SMA (Simple Moving Average)
pub fn calculate_sma(bars: &[Bar], period: usize) -> Option<f64> {
    if bars.len() < period {
        return None;
    }
    
    let sum: f64 = bars.iter()
        .rev()
        .take(period)
        .map(|b| b.close)
        .sum();
    
    Some(sum / period as f64)
}

/// Calculate ATR (Average True Range)
pub fn calculate_atr(bars: &[Bar], period: usize) -> Option<f64> {
    if bars.len() < period + 1 {
        return None;
    }
    
    let mut tr_values = Vec::new();
    
    for i in 1..bars.len() {
        let high = bars[i].high;
        let low = bars[i].low;
        let prev_close = bars[i - 1].close;
        
        let tr = (high - low)
            .max(f64::abs(high - prev_close))
            .max(f64::abs(low - prev_close));
        
        tr_values.push(tr);
    }
    
    wilder_smooth(&tr_values, period)
}

/// Helper: Calculate percentage change
pub fn percentage_change(from: f64, to: f64) -> f64 {
    if from == 0.0 {
        return 0.0;
    }
    ((to - from) / from) * 100.0
}

/// Helper: Round to nearest strike (e.g., nearest 50)
pub fn round_to_strike(price: f64, strike_increment: i32) -> i32 {
    let inc = strike_increment as f64;
    (f64::floor(price / inc) * inc) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    
    fn create_test_bars(count: usize) -> Vec<Bar> {
        (0..count)
            .map(|i| Bar {
                timestamp: Utc::now(),
                timestamp_ms: Utc::now().timestamp_millis(),
                open: 19000.0 + i as f64 * 10.0,
                high: 19100.0 + i as f64 * 10.0,
                low: 18900.0 + i as f64 * 10.0,
                close: 19050.0 + i as f64 * 10.0,
                volume: 1000000,
                bar_complete: true,
            })
            .collect()
    }
    
    #[test]
    fn test_rsi() {
        let bars = create_test_bars(30);
        let rsi = calculate_rsi(&bars, 14);
        assert!(rsi.is_some());
        let rsi_val = rsi.unwrap();
        assert!(rsi_val >= 0.0 && rsi_val <= 100.0);
    }
    
    #[test]
    fn test_ema() {
        let bars = create_test_bars(30);
        let ema = calculate_ema(&bars, 20);
        assert!(ema.is_some());
    }
    
    #[test]
    fn test_round_to_strike() {
        assert_eq!(round_to_strike(19345.0, 50), 19300);
        assert_eq!(round_to_strike(19375.0, 50), 19350);
        assert_eq!(round_to_strike(19399.99, 50), 19350);
    }
}

