# Trading Bot Automation TODO

## ✅ Already Automated
- Event-driven architecture (EventBus)
- Main loop with time-based triggers
- Holiday/weekend detection
- Market hours detection
- Broker authentication

## 🔴 Critical - Needs Implementation

### 1. Pre-Market Workflow (8:00 AM - 9:15 AM)
**File:** `src/bin/automated_trading_bot.rs` → `run_premarket_workflow()`

**Current Status:** Placeholder functions only

**Needs:**
```rust
// Step 1: Download daily data for all F&O stocks
// Call logic from: src/bin/download_daily_data.rs
// OR: Integrate directly into function

// Step 2: Calculate daily bias (ADX/DMI)
// Call logic from: src/bin/calculate_bias_from_files.rs
// Output: data/daily_bias_tradeable.json

// Step 3: Extract option tokens (ATM CE/PE)
// Call logic from: src/bin/extract_option_tokens.rs
// Output: data/daily_bias_complete_options.json

// Step 4: Download hourly data for stocks + options
// Call logic from: src/bin/download_bias_options_data.rs
// Output: data/bias_trading/stocks/*.jsonl
//         data/bias_trading/options/*.jsonl

// Step 5: Find opposite trend candidates
// Call logic from: src/bin/find_opposite_trends.rs
// Output: data/opposite_trend_candidates.json
```

**Solution Options:**
- **Option A:** Convert bin files to library functions, call them
- **Option B:** Use `std::process::Command` to run binaries
- **Option C:** Copy logic directly into automated_trading_bot.rs

---

### 2. Hourly Signal Detection (Every hour at :15 minutes)
**File:** `src/bin/automated_trading_bot.rs` → `check_hourly_signals()`

**Current Status:** Loads candidates but doesn't check crossovers

**Needs:**
```rust
// For each candidate in opposite_trend_candidates.json:
// 1. Fetch latest hourly bar from broker
// 2. Calculate current hourly ADX/DMI
// 3. Check if direction has reversed:
//    - Daily CE + Hourly was PE → Now Hourly turns CE (SIGNAL!)
//    - Daily PE + Hourly was CE → Now Hourly turns PE (SIGNAL!)
// 4. Generate TradingSignal with:
//    - underlying, option_token, strike
//    - entry reason, timestamp
// 5. Save to: data/signals_YYYYMMDD_HHMMSS.json
```

**Dependencies:**
- `rustro::strategy::indicators::calculate_adx()`
- Hourly bar data from `data/bias_trading/stocks/*.jsonl`
- Option tokens from `data/daily_bias_complete_options.json`

---

### 3. Order Execution (When signal is generated)
**File:** New module needed or integrate into automated_trading_bot.rs

**Current Status:** Not implemented

**Needs:**
```rust
// When TradingSignal is generated:
// 1. Validate signal (risk checks, position limits)
// 2. Get option LTP from broker
// 3. Calculate quantity based on risk
// 4. Place order via broker.place_order()
// 5. Track order status
// 6. Handle rejections/retries
// 7. Create Position object when filled
// 8. Save to: data/positions.json
```

**Dependencies:**
- `OrderManager` (already exists in main.rs)
- `RiskManager` (already exists in main.rs)
- `PositionManager` (already exists in main.rs)

---

### 4. Position Management (Continuous during market hours)
**File:** Integrate into automated_trading_bot.rs main loop

**Current Status:** Not implemented

**Needs:**
```rust
// Every minute during market hours:
// 1. Load open positions from data/positions.json
// 2. For each position:
//    - Fetch current option LTP
//    - Calculate current P&L
//    - Check stop loss (exit if hit)
//    - Check target (exit if hit)
//    - Check trailing stop (update if needed)
// 3. If exit condition met:
//    - Place exit order
//    - Update position status to CLOSED
//    - Save trade to data/trades.json
```

**Dependencies:**
- `PositionManager` (already exists)
- Broker API for LTP

---

### 5. EOD Exit (3:20 PM)
**File:** `src/bin/automated_trading_bot.rs` (already has placeholder)

**Current Status:** Placeholder only

**Needs:**
```rust
// At 3:20 PM:
// 1. Load all open positions
// 2. For each position:
//    - Place market exit order
//    - Wait for fill
//    - Update position status
//    - Save trade record
// 3. Generate EOD summary
```

---

### 6. Token Auto-Refresh
**File:** Integrate into main loop

**Current Status:** Manual login only

**Needs:**
```rust
// Every 30 minutes:
// 1. Check token expiry time
// 2. If < 30 minutes remaining:
//    - Call broker.login() to refresh
//    - Update token_manager
// 3. Log token refresh events
```

---

### 7. Daily Report Generation
**File:** `src/bin/automated_trading_bot.rs` → `generate_daily_report()`

**Current Status:** Placeholder only

**Needs:**
```rust
// After market close (3:30 PM):
// 1. Load all trades from data/trades.json
// 2. Calculate:
//    - Total P&L
//    - Win rate
//    - Max drawdown
//    - Number of trades
// 3. Generate report with:
//    - Summary statistics
//    - Trade list
//    - Performance metrics
// 4. Save to: data/reports/daily_report_YYYYMMDD.txt
// 5. Optional: Send email/notification
```

---

## 🟡 Nice to Have (Lower Priority)

### 8. Error Recovery
- Auto-restart on crashes
- Reconnect WebSocket on disconnect
- Retry failed API calls
- Log all errors to file

### 9. Monitoring & Alerts
- Send notifications on signals
- Alert on position exits
- Daily P&L notifications
- System health checks

### 10. Backtesting Integration
- Run strategy on historical data
- Compare with live results
- Optimize parameters

---

## 📋 Implementation Priority

**Phase 1 (Critical):**
1. Pre-market workflow integration
2. Hourly signal detection
3. Token auto-refresh

**Phase 2 (Important):**
4. Order execution
5. Position management
6. EOD exit

**Phase 3 (Polish):**
7. Daily reports
8. Error recovery
9. Monitoring

---

## 🚀 Quick Start Guide

### Current State:
```bash
# Manual workflow (what you do now):
cargo run --bin download_daily_data
cargo run --bin calculate_bias_from_files
cargo run --bin extract_option_tokens
cargo run --bin download_bias_options_data
cargo run --bin find_opposite_trends
# Then manually monitor for signals
```

### Target State (After automation):
```bash
# Just run once:
cargo run --bin automated_trading_bot

# Bot will:
# - Run pre-market workflow automatically at 8 AM
# - Monitor for signals during market hours
# - Execute trades automatically
# - Exit positions at EOD
# - Generate reports
# - Repeat next day
```

---

## 📝 Notes

- The main.rs already has most of the infrastructure (EventBus, managers, etc.)
- The automated_trading_bot.rs is a simpler, standalone version
- You can either:
  - Complete automated_trading_bot.rs (simpler, faster)
  - OR integrate into main.rs (more features, complex)
- Recommend: Start with automated_trading_bot.rs, migrate to main.rs later
