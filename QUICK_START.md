# Quick Start Guide

## TL;DR

```bash
# One-time setup
cargo run --bin prepare_daily_bias_tokens
cargo run --bin extract_fo_tokens

# Daily routine (before market)
cargo run --bin calculate_daily_bias
jq -r 'sort_by(-.adx) | .[:10] | .[] | "\(.underlying) - \(.bias)"' data/daily_bias_tradeable.json

# Update config.toml with selected symbols
# trading_symbols = ["RELIANCE", "TCS", "HDFCBANK"]

# Start trading
cargo run --release
```

## What You Need to Know

### 1. Two Token Files

| File | Purpose | Timeframe | Used By |
|------|---------|-----------|---------|
| `daily_bias_tokens.json` | Daily bias calculation | 1 Day | `calculate_daily_bias` |
| `hourly_data_tokens.json` | Hourly crossover | 1 Hour | Main bot |

### 2. Key Output File

**`data/daily_bias_tradeable.json`** ⭐
- Contains BOTH bullish (CE) and bearish (PE) stocks
- Directionless (NO_TRADE) stocks filtered out
- **This is your primary file for symbol selection**

### 3. Trading Logic

```
Stock has CE bias → Trade ATM Call (CE) options
Stock has PE bias → Trade ATM Put (PE) options
```

## Complete Setup (First Time)

### Step 1: Prepare Token Files

```bash
# Create daily bias token list (for daily timeframe)
cargo run --bin prepare_daily_bias_tokens

# Create hourly data token list (for hourly timeframe)
cargo run --bin extract_fo_tokens
```

### Step 2: Calculate Daily Bias

```bash
cargo run --bin calculate_daily_bias
```

**Output**:
- ✅ `data/daily_bias_tradeable.json` - **Use this file**
- `data/daily_bias_results.json` - Complete results
- `data/daily_bias_ce.json` - Bullish only
- `data/daily_bias_pe.json` - Bearish only

### Step 3: Select Symbols

```bash
# View top 10 tradeable stocks
jq -r 'sort_by(-.adx) | .[:10] | .[] | "\(.underlying) - \(.bias) - ADX: \(.adx)"' data/daily_bias_tradeable.json
```

**Example Output**:
```
RELIANCE - CE - ADX: 28.45    → Trade ATM CE
TCS - PE - ADX: 26.70         → Trade ATM PE
HDFCBANK - CE - ADX: 25.30    → Trade ATM CE
INFY - CE - ADX: 23.80        → Trade ATM CE
ICICIBANK - PE - ADX: 24.50   → Trade ATM PE
```

### Step 4: Update Config

Edit `config.toml`:

```toml
# Add selected symbols
trading_symbols = ["RELIANCE", "TCS", "HDFCBANK", "INFY", "ICICIBANK"]

# Adjust limits
max_positions = 3
```

### Step 5: Start Trading

```bash
cargo run --release
```

## Daily Routine

### Morning (8:00 AM - 9:00 AM)

```bash
# 1. Calculate bias
cargo run --bin calculate_daily_bias

# 2. Review tradeable stocks
cat data/daily_bias_tradeable.json | jq '.[:10]'

# 3. Update config.toml with selected symbols

# 4. Start bot
cargo run --release
```

### After Market (3:30 PM+)

```bash
# Review trades
cat data/trades_$(date +%Y%m%d).json | jq '.'

# Archive results
DATE=$(date +%Y%m%d)
mkdir -p data/archive
cp data/daily_bias_tradeable.json "data/archive/bias_${DATE}.json"
```

## Understanding the Output

### Bias Types

**CE (Call/Bullish)**:
- +DI > -DI
- ADX > threshold
- **Action**: Trade ATM Call options

**PE (Put/Bearish)**:
- -DI > +DI
- ADX > threshold
- **Action**: Trade ATM Put options

**NO_TRADE (Directionless)**:
- ADX < threshold
- **Action**: Skip (already filtered out)

### File Structure

```
data/
├── daily_bias_tradeable.json    ⭐ PRIMARY (Both CE & PE)
├── daily_bias_results.json      Complete (all stocks)
├── daily_bias_ce.json           Bullish only
└── daily_bias_pe.json           Bearish only
```

## Common Commands

### View tradeable stocks
```bash
jq '.' data/daily_bias_tradeable.json
```

### Top 10 by ADX strength
```bash
jq 'sort_by(-.adx) | .[:10]' data/daily_bias_tradeable.json
```

### Only CE bias stocks
```bash
jq '.[] | select(.bias == "CE")' data/daily_bias_tradeable.json
```

### Only PE bias stocks
```bash
jq '.[] | select(.bias == "PE")' data/daily_bias_tradeable.json
```

### Count by bias
```bash
jq 'group_by(.bias) | map({bias: .[0].bias, count: length})' data/daily_bias_tradeable.json
```

### Extract symbols for config
```bash
jq -r 'sort_by(-.adx) | .[:10] | .[].underlying' data/daily_bias_tradeable.json
```

## Troubleshooting

### "Missing daily_bias_tokens.json"
```bash
cargo run --bin prepare_daily_bias_tokens
```

### "No trading symbols found"
```bash
cargo run --bin extract_fo_tokens
```

### Empty tradeable.json
- Market is ranging (low ADX)
- Lower `daily_adx_threshold` in config.toml
- Check `daily_bias_results.json` for NO_TRADE count

### Bot not trading
- Verify symbols in config match hourly_data_tokens.json
- Check if within entry window (10:00 AM - 3:00 PM)
- Ensure hourly crossover conditions are met

## Documentation

- **[TRADING_WORKFLOW.md](TRADING_WORKFLOW.md)** - Complete workflow guide
- **[DATA_FILES_GUIDE.md](DATA_FILES_GUIDE.md)** - Detailed file documentation
- **[DAILY_BIAS_WORKFLOW.md](DAILY_BIAS_WORKFLOW.md)** - Daily bias process
- **[MULTI_SYMBOL_TRADING.md](MULTI_SYMBOL_TRADING.md)** - Multi-symbol configuration

## Key Takeaways

1. ✅ **Use `daily_bias_tradeable.json`** - Primary file with both CE and PE
2. ✅ **NO_TRADE filtered out** - Only tradeable stocks included
3. ✅ **CE = Call, PE = Put** - Trade ATM options based on bias
4. ✅ **Run daily before market** - Fresh bias calculation each day
5. ✅ **Select 5-10 symbols** - Don't overtrade
6. ✅ **Archive daily** - Track performance over time

## Next Steps

1. Run the one-time setup commands
2. Calculate daily bias tomorrow morning
3. Review the tradeable stocks
4. Select top 5-10 symbols
5. Update config.toml
6. Start the bot and monitor

Good luck! 🚀
