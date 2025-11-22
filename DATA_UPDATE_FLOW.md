# Real-Time Data Update Flow During Trading Hours

## Current Implementation Analysis

### ✅ What's Working

#### 1. WebSocket Real-Time Data
```rust
// In main.rs - start_tick_processing()
WebSocket → Tick Receiver → MultiBarAggregator → Bar Stores
```

**Flow:**
- WebSocket receives real-time ticks for subscribed symbols
- Ticks are processed by `MultiBarAggregator`
- Aggregator converts ticks to bars (1min, 5min, 15min, 1hour)
- Bars are stored in `ConcurrentBarStore`

**Status:** ✅ Implemented and working

#### 2. Hourly Bar Updates
```rust
// In main.rs - fetch_and_update_bars()
Every trading cycle:
  - Fetches last 2 hours of data from broker
  - Updates bar stores
```

**Status:** ✅ Implemented

---

### ⚠️ What Needs Fixing

#### 1. Position Price Updates (CRITICAL)

**Current Code (PLACEHOLDER):**
```rust
// In main.rs - update_positions()
let current_price = position.entry_price * 1.02; // ❌ PLACEHOLDER!
```

**Problem:** Not using real prices!

**Solution Needed:**
```rust
// Should be:
let current_price = self.broker_client.get_ltp(&position.option_token).await?;
```

---

## How Data Updates Should Work

### For Stocks (Underlying)

**Method 1: WebSocket (Real-time)**
```
1. Subscribe to stock token via WebSocket
2. Receive ticks every second
3. MultiBarAggregator converts to bars
4. Use latest tick price for position updates
```

**Method 2: REST API (Polling)**
```
1. Call broker.get_ltp(token) every minute
2. Get current market price
3. Update position with latest price
```

**Current Status:** WebSocket is set up but not used for position updates

---

### For Options (CE/PE)

**Method 1: WebSocket (Real-time)**
```
1. When position is opened, subscribe to option token
2. Receive real-time option prices
3. Update position continuously
```

**Method 2: REST API (Polling)**
```
1. Call broker.get_ltp(option_token) every minute
2. Get current option premium
3. Update position P&L
```

**Current Status:** ❌ Not implemented - using placeholder

---

## Fix Required in main.rs

### Current Code (Line ~990):
```rust
async fn update_positions(&self) -> Result<()> {
    let positions = self.position_manager.get_open_positions().await;
    
    for position in positions {
        // ❌ PLACEHOLDER - NOT REAL DATA
        let current_price = position.entry_price * 1.02;
        
        // Update position
        if let Some(exit_reason) = self.position_manager.update_position(
            &position.position_id,
            current_price,
        ).await? {
            // ... exit logic
        }
    }
    Ok(())
}
```

### Fixed Code (Should be):
```rust
async fn update_positions(&self) -> Result<()> {
    let positions = self.position_manager.get_open_positions().await;
    
    for position in positions {
        // ✅ GET REAL PRICE FROM BROKER
        let current_price = match self.broker_client.get_ltp(&position.symbol).await {
            Ok(price) => price,
            Err(e) => {
                warn!("Failed to get LTP for {}: {}", position.symbol, e);
                continue; // Skip this position if price fetch fails
            }
        };
        
        // Update position with real price
        if let Some(exit_reason) = self.position_manager.update_position(
            &position.position_id,
            current_price,
        ).await? {
            // ... exit logic
        }
    }
    Ok(())
}
```

---

## Complete Data Flow During Trading

### Pre-Market (8:00 AM - 9:15 AM)
```
1. Download daily data for all F&O stocks
2. Calculate daily bias (CE/PE)
3. Extract option tokens
4. Download hourly data for stocks + options
5. Find opposite trend candidates
```
**Data Source:** Historical API (REST)

---

### Market Open (9:15 AM)
```
1. Connect WebSocket
2. Subscribe to all trading symbols (stocks)
3. Start receiving real-time ticks
4. MultiBarAggregator processes ticks → bars
```
**Data Source:** WebSocket (real-time)

---

### 9:30 AM - First Signal Check
```
1. Check hourly crossovers
2. If signal generated:
   - Get option LTP via REST API
   - Place order
   - Create position
   - Subscribe to option token via WebSocket
```
**Data Source:** REST API for LTP, WebSocket for monitoring

---

### Every Minute (9:31 AM - 3:20 PM)
```
1. Update all open positions:
   - Get current option LTP (REST API or WebSocket)
   - Calculate P&L
   - Check stop loss
   - Check target
   - Exit if conditions met

2. Update hourly bars:
   - Fetch latest bars from broker
   - Store in bar stores
```
**Data Source:** REST API (get_ltp) or WebSocket ticks

---

### Every Hour (:15 minutes)
```
1. Check for new crossover signals
2. Execute new trades if signals found
3. Subscribe to new option tokens
```
**Data Source:** Historical bars + REST API

---

### 3:20 PM - EOD Exit
```
1. Get final LTP for all positions
2. Close all positions
3. Save trade records
```
**Data Source:** REST API (get_ltp)

---

## Implementation Priority

### 1. Fix update_positions() - CRITICAL ⚠️
**File:** `src/main.rs` line ~990
**Change:** Replace placeholder with `broker.get_ltp()`
**Impact:** Without this, positions won't have real prices!

### 2. Subscribe to Option Tokens When Position Opens
**File:** `src/main.rs` - after position is created
**Add:** `websocket.subscribe(vec![option_token], "NFO")`
**Impact:** Enables real-time option price updates

### 3. Use WebSocket Data for Position Updates (Optional)
**File:** `src/main.rs` - update_positions()
**Change:** Get price from WebSocket tick cache instead of REST API
**Impact:** Faster updates, less API calls

---

## Code Fix Needed

### File: src/main.rs

**Line ~990 - Replace:**
```rust
let current_price = position.entry_price * 1.02; // Placeholder
```

**With:**
```rust
// Get real-time price from broker
let current_price = match self.broker_client.get_ltp(&position.symbol).await {
    Ok(price) => price,
    Err(e) => {
        warn!("⚠️  Failed to get LTP for {}: {}", position.symbol, e);
        continue; // Skip this position
    }
};
```

---

## Testing

### Verify Real-Time Updates:
```bash
# Run bot
cargo run --release

# Watch positions file
watch -n 1 'cat data/positions.json | jq ".[] | {symbol, entry_price, current_price, pnl}"'

# Should see current_price updating every minute
```

### Check WebSocket Connection:
```bash
# Look for these logs:
✅ WebSocket connected and subscribed to X symbols
✅ Tick processing loop started
📊 Received tick for SYMBOL: ₹XXX.XX
```

---

## Summary

**Current Status:**
- ✅ WebSocket infrastructure exists
- ✅ Tick processing works
- ✅ Bar aggregation works
- ❌ Position updates use placeholder prices (NOT REAL!)

**Fix Required:**
1. Replace placeholder in `update_positions()` with `broker.get_ltp()`
2. Optionally: Subscribe to option tokens when positions open
3. Optionally: Use WebSocket tick cache for faster updates

**Impact:**
- Without fix: Positions show fake P&L
- With fix: Real-time P&L, proper stop loss/target execution

**Priority:** 🔴 CRITICAL - Must fix before live trading!
