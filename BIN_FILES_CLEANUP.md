# Bin Files Cleanup Guide

## ✅ KEEP - Main Production Bot

### `automated_trading_bot.rs` ⭐
**Status:** KEEP - This is the main production bot
**Purpose:** Fully automated trading bot with integrated workflow
**Features:**
- Pre-market data download & analysis
- Hourly signal detection
- Position management
- EOD exit
- Daily reports

---

## ✅ KEEP - Useful Utilities

### `test_option_data.rs`
**Status:** KEEP
**Purpose:** Test if option data is available for specific tokens
**Use case:** Debugging data availability issues

### `show_bias_status.rs`
**Status:** KEEP (if exists)
**Purpose:** Quick view of current bias status
**Use case:** Manual monitoring/debugging

---

## 🗑️ REMOVE - Now Redundant (Integrated into automated_trading_bot.rs)

### Data Download Scripts
- ❌ `download_all_fo_daily_data.rs` - Integrated into pre-market workflow
- ❌ `download_all_fo_daily.rs` - Duplicate/old version
- ❌ `download_bias_options_data.rs` - Integrated into pre-market workflow
- ❌ `download_fo_historical.rs` - Old version

### Bias Calculation Scripts
- ❌ `calculate_bias_from_files.rs` - Integrated into pre-market workflow
- ❌ `calculate_daily_bias.rs` - Duplicate/old version
- ❌ `prepare_daily_bias_tokens.rs` - Old version

### Token Extraction Scripts
- ❌ `extract_option_tokens.rs` - Integrated into pre-market workflow
- ❌ `extract_all_fno_stocks.rs` - One-time setup, not needed in production
- ❌ `extract_fno_stocks.rs` - Duplicate
- ❌ `extract_fo_tokens.rs` - Old version
- ❌ `extract_tokens.rs` - Old version

### Signal Generation Scripts
- ❌ `find_opposite_trends.rs` - Integrated into pre-market workflow
- ❌ `generate_hourly_signals.rs` - Integrated into hourly check
- ❌ `select_premarket_options.rs` - Integrated into pre-market workflow

### Test/Debug Scripts
- ❌ `test_json_storage.rs` - Development test, not needed
- ❌ `test_single_download.rs` - Development test, not needed
- ❌ `test_token_list.rs` - Development test, not needed

### Other
- ❌ `sync_multi_asset.rs` - Old version, functionality in main bot

---

## Summary

**Before Cleanup:** 22 bin files
**After Cleanup:** 2-3 bin files

**Keep:**
1. `automated_trading_bot.rs` (main bot)
2. `test_option_data.rs` (utility)
3. `show_bias_status.rs` (utility, if useful)

**Remove:** 19-20 redundant files

---

## Why Remove?

1. **Maintenance burden** - Each file needs updates when APIs change
2. **Confusion** - Multiple files doing similar things
3. **Redundancy** - All functionality now in automated_trading_bot.rs
4. **Simplicity** - One main bot is easier to understand and deploy

---

## Migration Path

If you want to keep old scripts for reference:

```bash
# Create archive folder
mkdir -p archive/old_bin_files

# Move old files
mv src/bin/calculate_bias_from_files.rs archive/old_bin_files/
mv src/bin/download_bias_options_data.rs archive/old_bin_files/
# ... etc
```

Or just delete them:

```bash
# They're in git history if you need them later
rm src/bin/calculate_bias_from_files.rs
rm src/bin/download_bias_options_data.rs
# ... etc
```

---

## What You Lose

**Nothing!** All functionality is preserved in `automated_trading_bot.rs`:

| Old Script | New Location |
|------------|--------------|
| `download_all_fo_daily.rs` | `run_premarket_workflow()` Step 1 |
| `calculate_bias_from_files.rs` | `run_premarket_workflow()` Step 2 |
| `extract_option_tokens.rs` | `run_premarket_workflow()` Step 3 |
| `download_bias_options_data.rs` | `run_premarket_workflow()` Step 4 |
| `find_opposite_trends.rs` | `run_premarket_workflow()` Step 5 |
| `generate_hourly_signals.rs` | `check_hourly_signals()` |

---

## Recommendation

**Phase 1 (Safe):** Move to archive folder
```bash
mkdir -p archive/old_bin_files
mv src/bin/calculate_bias_from_files.rs archive/old_bin_files/
mv src/bin/download_bias_options_data.rs archive/old_bin_files/
mv src/bin/extract_option_tokens.rs archive/old_bin_files/
mv src/bin/find_opposite_trends.rs archive/old_bin_files/
# ... move all redundant files
```

**Phase 2 (After testing):** Delete archive
```bash
# After confirming automated_trading_bot.rs works perfectly:
rm -rf archive/old_bin_files
```

This way you have a safety net during transition.
