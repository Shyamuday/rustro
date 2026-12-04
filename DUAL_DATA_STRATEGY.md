# Dual Data Strategy - WebSocket + REST API

> Historical design notes. For the current implementation, see [Kotak Neo setup and workflow](README.md).

## Why Use Both?

Your system uses **both WebSocket and REST API** - this is actually the **best practice**! Here's why:

---

## Data Flow Architecture

### 1. WebSocket (Real-time Streaming)
**Purpose:** Continuous data for bar aggregation and signal detection

```
WebSocket Connection
    ↓
Receives ticks every second for subscribed symbols
    ↓
MultiBarAggregator processes ticks
    ↓
Converts to bars (1min, 5min, 15min, 1hour)
    ↓
Stores in ConcurrentBarStore
    ↓
Used for: Hourly crossover detection
```

**What it's used for:**
- ✅ Building hourly bars from live ticks
- ✅ Detecting crossover signals
- ✅ Real-time market monitoring
- ✅ Chart data

**Subscribed to:**
- All F&O stock tokens (underlying)
- Continuously streaming during market hours

---

### 2. REST API (On-demand Polling)
**Purpose:** Get specific data when needed

```
Every minute during trading:
    ↓
For each open position:
    ↓
Call broker.get_ltp(option_token)
    ↓
Get current option premium
    ↓
Update position P&L
    ↓
Check stop loss/target
```

**What it's used for:**
- ✅ Getting option LTP for position updates
- ✅ Historical data download (pre-market)
- ✅ Specific price queries
- ✅ Order placement

**Called for:**
- Option tokens (CE/PE) when positions are open
- On-demand, every minute

---

## Why Not Just WebSocket for Everything?

### Problem 1: Subscription Limits
```
WebSocket has limits on number of subscriptions:
- You have: 200+ F&O stocks + their options

If you open 5 positions:
- 5 stocks (underlying) ✅ Already subscribed
- 5 options (CE/PE) ❌ Need to subscribe

Total: 205+ subscriptions → May hit limits!
```

### Problem 2: Dynamic Subscriptions
```
Options change based on positions:
- Position opened → Need to subscribe to option
- Position closed → Can unsubscribe
- New signal → Subscribe to new option

Managing dynamic subscriptions is complex!
```

### Problem 3: Data Volume
```
WebSocket sends ticks every second:
- 200 stocks × 1 tick/sec = 200 ticks/sec
- 5 options × 1 tick/sec = 5 ticks/sec
- Total: 205 ticks/sec × 6.5 hours = ~4.8 million ticks/day

Processing overhead is high!
```

---

## Optimal Strategy (What You're Doing)

### WebSocket: For Stocks (Underlying)
```
Subscribe to: All F&O stock tokens
Purpose: Build hourly bars for signal detection
Frequency: Continuous streaming
Volume: ~200 stocks
```

**Advantages:**
- ✅ Real-time bar building
- ✅ Accurate crossover detection
- ✅ No API rate limits
- ✅ Low latency

### REST API: For Options (Positions)
```
Call get_ltp(): Only for open positions
Purpose: Update position P&L
Frequency: Every minute
Volume: 5-10 API calls/minute (max positions)
```

**Advantages:**
- ✅ No subscription management
- ✅ Only query what you need
- ✅ Simple implementation
- ✅ Low API usage

---

## Data Flow During Trading

### 9:15 AM - Market Open
```
1. Connect WebSocket
2. Subscribe to 200 F&O stock tokens
3. Start receiving ticks
4. MultiBarAggregator builds bars
```

### 9:30 AM - First Signal
```
1. Hourly bar completes (from WebSocket data)
2. Check for crossover
3. Signal generated: RELIANCE CE
4. Call REST API: get_ltp("RELIANCE_CE_TOKEN")
5. Place order
6. Create position
```

### 9:31 AM - 3:20 PM (Every Minute)
```
For each open position:
    1. Call REST API: get_ltp(option_token)
    2. Update position with current price
    3. Check stop loss/target
    4. Exit if needed

Meanwhile:
    - WebSocket continues streaming stock ticks
    - Bars are being built in background
    - Ready for next hourly check
```

### 10:15 AM - Hourly Check
```
1. Hourly bar completes (from WebSocket)
2. Check for new crossovers
3. If signal: Call REST API for option LTP
4. Execute new trades
```

### 3:20 PM - EOD Exit
```
For each open position:
    1. Call REST API: get_ltp(option_token)
    2. Get final price
    3. Close position
    4. Save trade
```

---

## API Usage Comparison

### Scenario: 5 Open Positions

#### If Using Only REST API (No WebSocket)
```
Stocks (for bars): 200 stocks × 60 calls/hour = 12,000 calls/hour
Options (for positions): 5 options × 60 calls/hour = 300 calls/hour
Total: 12,300 calls/hour × 6.5 hours = ~80,000 API calls/day
```
**Result:** ❌ Will hit rate limits!

#### If Using Only WebSocket
```
Subscriptions: 200 stocks + 5 options = 205 subscriptions
Ticks: 205 × 1/sec × 23,400 sec = ~4.8 million ticks/day
Processing: High CPU usage
Management: Complex subscription handling
```
**Result:** ⚠️ Complex and resource-intensive

#### Using Both (Current Strategy)
```
WebSocket: 200 stocks (continuous)
REST API: 5 options × 60 calls/hour = 300 calls/hour
Total API calls: 300 × 6.5 = ~2,000 calls/day
```
**Result:** ✅ Optimal! Low API usage, simple, efficient

---

## Benefits of Dual Strategy

### 1. Efficiency
- WebSocket handles high-frequency data (stocks)
- REST API handles low-frequency data (positions)
- Minimal API calls
- No rate limit issues

### 2. Simplicity
- No dynamic subscription management
- No complex WebSocket state handling
- Simple position updates
- Easy to debug

### 3. Reliability
- WebSocket disconnect? Bars still available from REST API
- REST API slow? WebSocket data continues
- Redundancy built-in

### 4. Cost-Effective
- WebSocket: Free continuous data
- REST API: Only ~2,000 calls/day (well within limits)
- No additional subscriptions needed

---

## Code Implementation

### WebSocket Setup (Once at Market Open)
```rust
// In main.rs - initialize_session()
let tokens: Vec<String> = trading_symbols.iter()
    .map(|(_, token)| token.clone())
    .collect();

ws.subscribe(tokens, "NSE").await?; // Subscribe to all stocks
self.start_tick_processing().await; // Start processing ticks
```

### REST API Usage (Every Minute)
```rust
// In main.rs - update_positions()
for position in positions {
    // Get current option price via REST API
    let current_price = self.broker_client.get_ltp(&position.symbol).await?;
    
    // Update position
    self.position_manager.update_position(
        &position.position_id,
        current_price,
    ).await?;
}
```

---

## When to Use What

### Use WebSocket For:
- ✅ Continuous data streams (stocks)
- ✅ Building bars (1min, 5min, 1hour)
- ✅ Signal detection
- ✅ Market monitoring
- ✅ Chart data

### Use REST API For:
- ✅ Specific price queries (options)
- ✅ Historical data download
- ✅ Order placement
- ✅ Position updates
- ✅ Account info

---

## Summary

Your dual strategy is **optimal**:

**WebSocket:**
- Handles 200 F&O stocks
- Builds hourly bars
- Detects crossover signals
- Continuous streaming

**REST API:**
- Updates 5-10 option positions
- ~2,000 calls/day
- Simple and reliable
- No rate limit issues

**Result:**
- ✅ Best of both worlds
- ✅ Efficient and scalable
- ✅ Simple to maintain
- ✅ Production-ready

**This is exactly how professional trading systems work!** 🎯
