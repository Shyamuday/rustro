# Hourly Candle Strategy - Optimal Data Management

## The Challenge

**Signal Generation:** Uses 1-hour candles (hourly ADX/DMI crossovers)
**Position Management:** Needs real-time updates (stop loss, target)

**Problem:** How to balance both?

---

## Optimal Strategy: Dual Data Approach

### 1. Hourly Candles → Signal Generation
**Purpose:** Detect crossover signals
**Frequency:** Check every hour at :15 minutes
**Data Source:** Historical API (get_candles)

### 2. Real-Time Ticks → Position Management
**Purpose:** Monitor open positions
**Frequency:** Every minute (or real-time via WebSocket)
**Data Source:** LTP API or WebSocket ticks

---

## Implementation in Your Bot

### Current Flow (Already Implemented)

```
9:30 AM, 10:15 AM, 11:15 AM, etc. (Hourly)
    ↓
Check Hourly Candles
    ↓
Calculate ADX/DMI
    ↓
Detect Crossover?
    ↓
Generate Signal
    ↓
Execute Order
    ↓
Create Position

Every Minute (9:16 AM, 9:17 AM, 9:18 AM, etc.)
    ↓
Get Real-Time LTP for Open Positions
    ↓
Update P&L
    ↓
Check Stop Loss / Target
    ↓
Exit if Conditions Met
```

**This is already optimal!** ✅

---

## Why This Works

### Hourly Signals (Low Frequency)
- **Reduces noise** - Filters out intraday volatility
- **Confirms trend** - ADX needs time to develop
- **Reduces false signals** - Hourly crossovers are more reliable
- **Less API calls** - Only check 6-7 times per day

### Minute-by-Minute Position Updates (High Frequency)
- **Protects capital** - Quick stop loss execution
- **Captures profits** - Quick target execution
- **Real-time P&L** - Always know your position
- **Risk management** - Immediate response to price changes

---

## Detailed Timing Strategy

### Pre-Market (8:00 AM - 9:15 AM)
```
8:00 AM - Download Data
  ├─ Daily candles (90 days) for all F&O stocks
  ├─ Calculate daily bias
  ├─ Extract option tokens
  ├─ Download hourly candles (30 days) for stocks + options
  └─ Find opposite trend candidates

Status: ✅ Automated in main.rs
```

### Market Open (9:15 AM)
```
9:15 AM - Initialize
  ├─ Connect WebSocket
  ├─ Subscribe to stock tokens
  └─ Start tick processing

Status: ✅ Automated in main.rs
```

### First Signal Check (9:30 AM)
```
9:30 AM - Check Signals
  ├─ Load hourly bars (from pre-market download)
  ├─ Calculate current hourly ADX/DMI
  ├─ Check for crossovers
  ├─ Generate signals
  └─ Execute orders

Why 9:30? 
  - First hourly candle completes at 9:15
  - Wait 15 minutes for candle to stabilize
  - Reduces false signals from opening volatility

Status: ✅ Automated in main.rs
```

### Position Monitoring (9:31 AM - 3:20 PM)
```
Every Minute:
  For each open position:
    ├─ Get current LTP (REST API)
    ├─ Calculate P&L
    ├─ Check stop loss (exit if hit)
    ├─ Check target (exit if hit)
    └─ Update position file

Why Every Minute?
  - Options can move fast
  - Stop loss needs quick execution
  - Balance between responsiveness and API limits

Status: ✅ Fixed in main.rs (now uses real LTP)
```

### Hourly Signal Checks (10:15, 11:15, 12:15, 1:15, 2:15, 3:15)
```
Every Hour at :15:
  ├─ Fetch latest hourly candle
  ├─ Calculate ADX/DMI
  ├─ Check for new crossovers
  ├─ Generate new signals
  └─ Execute new orders

Why :15 minutes?
  - Hourly candle completes at :00
  - Wait 15 minutes for price to stabilize
  - Reduces whipsaws

Status: ✅ Automated in main.rs
```

### EOD Exit (3:20 PM)
```
3:20 PM - Close All
  ├─ Get final LTP for all positions
  ├─ Close all open positions
  ├─ Save trade records
  └─ Generate daily report

Why 3:20?
  - Market closes at 3:30
  - 10 minutes buffer for order execution
  - Avoid last-minute liquidity issues

Status: ✅ Automated in main.rs
```

---

## Optimization Options

### Option 1: Current Strategy (Recommended) ✅
```
Hourly Signals: Check every hour at :15
Position Updates: Every minute via REST API

Pros:
  ✅ Simple and reliable
  ✅ Low API usage
  ✅ Fast enough for options
  ✅ Already implemented

Cons:
  ⚠️ 1-minute delay in position updates
  ⚠️ ~400 API calls per day per position
```

### Option 2: WebSocket for Positions (Advanced)
```
Hourly Signals: Check every hour at :15
Position Updates: Real-time via WebSocket

Pros:
  ✅ Instant position updates
  ✅ No API call limits
  ✅ Sub-second stop loss execution

Cons:
  ⚠️ More complex
  ⚠️ Need to subscribe to option tokens
  ⚠️ WebSocket can disconnect

Implementation:
  When position opens:
    websocket.subscribe(vec![option_token], "NFO")
  
  In tick processing:
    if tick.token == position.option_token:
      update_position(tick.ltp)
```

### Option 3: Hybrid (Best of Both)
```
Hourly Signals: Check every hour at :15
Position Updates: 
  - WebSocket for real-time monitoring
  - REST API as fallback if WebSocket fails

Pros:
  ✅ Best responsiveness
  ✅ Reliable fallback
  ✅ Optimal for fast-moving options

Cons:
  ⚠️ Most complex to implement
```

---

## Recommended Configuration

### For Your Current Setup (1-Hour Candles)

**Keep as is:** ✅ Already optimal!

```rust
// In main.rs - run_trading_cycle()

// Step 1: Fetch latest bars (every cycle)
self.fetch_and_update_bars().await?;

// Step 2: Daily analysis (once at 9:30 AM)
if hour == 9 && minute >= 30 && !daily_done {
    self.run_daily_analysis().await?;
}

// Step 3: Hourly analysis (every hour at :15)
if minute >= 15 && should_run_hourly {
    self.run_hourly_analysis().await?;
}

// Step 4: Update positions (every minute) ✅ NOW USING REAL DATA
self.update_positions().await?;

// Step 5: EOD exit (3:20 PM)
if hour == 15 && minute >= 20 {
    self.eod_exit_positions().await?;
}
```

**Timing:**
- Main loop runs every 60 seconds ✅
- Hourly checks at :15 minutes ✅
- Position updates every minute ✅

---

## Fine-Tuning Options

### If Options Move Too Fast (High Volatility)

**Option A: Increase Position Update Frequency**
```rust
// In main.rs - run_trading_cycle()
// Change sleep from 60 seconds to 30 seconds
tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
```

**Result:** Position updates every 30 seconds instead of 60

---

### If You Want Faster Stop Loss Execution

**Option B: Implement WebSocket Position Monitoring**

```rust
// In main.rs - after position is created
async fn open_position(&self, signal: &Signal) -> Result<Position> {
    // ... create position ...
    
    // Subscribe to option token for real-time updates
    if let Some(ws) = &self.websocket {
        ws.subscribe(vec![position.option_token.clone()], "NFO").await?;
    }
    
    Ok(position)
}

// In tick processing loop
async fn process_position_tick(&self, tick: Tick) {
    let positions = self.position_manager.get_open_positions().await;
    
    for position in positions {
        if position.symbol == tick.symbol {
            // Update position with real-time tick
            self.position_manager.update_position(
                &position.position_id,
                tick.ltp,
            ).await?;
        }
    }
}
```

**Result:** Sub-second position updates

---

### If You Want to Reduce API Calls

**Option C: Cache LTP for Short Duration**
```rust
// Cache LTP for 30 seconds
let mut ltp_cache: HashMap<String, (f64, Instant)> = HashMap::new();

async fn get_cached_ltp(&self, token: &str) -> Result<f64> {
    if let Some((price, time)) = ltp_cache.get(token) {
        if time.elapsed() < Duration::from_secs(30) {
            return Ok(*price);
        }
    }
    
    let ltp = self.broker_client.get_ltp(token).await?;
    ltp_cache.insert(token.to_string(), (ltp, Instant::now()));
    Ok(ltp)
}
```

**Result:** Fewer API calls, still responsive

---

## Current Status: Already Optimal! ✅

Your current implementation is **already well-designed** for hourly candle strategy:

### ✅ What's Working
1. **Hourly signals** - Checked at :15 minutes (optimal timing)
2. **Position updates** - Every minute with real LTP (good balance)
3. **Stop loss/target** - Checked every minute (fast enough)
4. **EOD exit** - At 3:20 PM (safe timing)
5. **WebSocket** - Running for real-time bar aggregation

### ✅ Why It's Good
- **Low API usage** - ~400 calls/day per position (well within limits)
- **Fast enough** - 1-minute updates catch most moves
- **Reliable** - REST API is more stable than WebSocket
- **Simple** - Easy to debug and maintain

### 🎯 Recommendation
**Keep current implementation!** It's already optimal for:
- Hourly candle signals
- Intraday position management
- Options trading (not ultra-high-frequency)

---

## When to Upgrade

### Upgrade to WebSocket Position Monitoring If:
- ❌ You're missing stop losses due to fast moves
- ❌ Options are too volatile for 1-minute updates
- ❌ You need sub-second execution
- ❌ You're hitting API rate limits

### Keep Current Implementation If:
- ✅ Stop losses are executing properly
- ✅ 1-minute updates are fast enough
- ✅ No API rate limit issues
- ✅ System is stable and reliable

**For most cases: Current implementation is perfect!** ✅

---

## Summary

**Your Strategy:**
- Hourly candles for signals ✅
- Minute-by-minute position updates ✅
- Real-time LTP from broker ✅

**This is the optimal balance for:**
- Reliability
- Responsiveness
- API efficiency
- Simplicity

**No changes needed!** Your bot is already well-designed for hourly candle trading with proper position management. 🎯
