# Rustro

Rustro is a Rust/Tokio NSE options bot using Kotak Neo. It streams live quotes over the market WebSocket and uses the order and position WebSocket in live mode. REST provides instruments, historical candles, and fallback quotes and order reports. It defaults to paper execution. Both modes use Kotak market data. Paper IOC orders use the recorded top bid or ask and available lot quantity. An empty book or a price outside the limit produces no fill.

## Direct Kotak login

Create a Trade API application in Neo and register for TOTP. Supply these values through the environment of the process that starts Rustro.

| Variable | Value |
| --- | --- |
| KOTAK_ACCESS_TOKEN | Access token from the Kotak Neo Trade API application |
| KOTAK_UCC | Kotak Neo client code |
| KOTAK_MOBILE_NUMBER | Registered number with country code, for example +91 |
| KOTAK_MPIN | Six-digit Kotak Neo MPIN |
| KOTAK_TOTP_SECRET | Base32 seed enrolled for Kotak TOTP |

Rustro generates the six-digit SHA-1 TOTP with a 30-second period, as supported by the authenticator interface in otplib. It calls tradeApiLogin, sends the returned view token and SID to tradeApiValidate with the MPIN, and keeps the resulting trade session in memory. Keep your system clock synchronized. Store credentials in your secret manager or process environment. The project does not store login response bodies.

Use Rust 1.89 or newer. Set CONFIG_PATH to load an alternate TOML file.

~~~powershell
cargo run --locked --bin kotak_check -- RELIANCE
cargo run --locked --release --bin rustro
~~~

The first command checks direct login, the instrument master, a quote, and daily candles. It does not place an order. The second command runs the bot in the mode selected in config.toml. Set trading_symbols to a shortlist for the initial paper run. An empty list scans all NSE spot symbols with listed options in the Kotak master.

## WebSocket verification

Once the credentials are set, run this during the regular market session to verify both Kotak WebSocket handshakes and receive a live equity quote. This command does not place orders.

~~~powershell
cargo run --locked --bin kotak_check -- --websocket RELIANCE
~~~

Rustro subscribes to VIX and the contracts it quotes, and restores subscriptions after reconnecting. A stale or unavailable streaming quote falls back to REST. Live order updates wake the trading loop and confirmed fills for known broker order IDs can be reconciled from the stream. REST still checks broker positions before order placement and recovers orders if their updates were missed.

## Trading workflow

Rustro polls Kotak for the latest completed 60-minute candle and compares its directional indicators with the previous candle. It checks the crossover against completed daily candles, then picks the nearest listed expiry and strike in the direction of the crossover. Position size uses the option premium, contract lot size, configured capital, and risk limits.

Position monitoring continues when entry signals are unavailable. Kotak receives immediate-or-cancel limit orders in live mode. Rustro records each intent before submitting, checks the broker order report, and applies the confirmed terminal fill quantity and average price. Before a live order, Rustro checks the Kotak position against the journal. During a stale quote or unresolved exit, Rustro pauses new entries. A daily loss halt persists across restarts for the remainder of the IST trading day. A partial exit leaves the rest open. Stop-loss, daily loss, VIX, end-of-day, and shutdown exits use the same process.

The account-specific journal under data/ holds positions, pending intents, and realized gross P&L. Only one process can write to a journal. Paper and live modes use separate journals. If a submission is uncertain, Rustro looks for its tag in the order report and keeps the intent pending if it cannot establish the outcome. New entries stay paused while any intent is unresolved. If an unresolved order is absent from the next day's report, reconcile directly in Neo before attempting recovery. The journal tracks orders submitted by this process. If external trades change a tracked contract, reconcile the journal with Neo before continuing.

The built-in 2026 NSE calendar covers regular sessions. For a later year, update market_calendar_year and add that year's official closures to extra_market_holidays before enabling live mode. The configured capital is a local risk ceiling. Kotak applies the account's actual funding, permission, and exchange checks.

~~~powershell
cargo test --locked --all-targets
~~~

## Top movers backtest

The offline backtester compares 504 scenarios across Nifty 50, Nifty 100, and Nifty 500 at six IST signal times (09:15, 09:30, 09:45, 10:00, 10:15, and 10:30). The four fixed strategies buy gainers, buy losers, short gainers, or short losers. Twenty-four Nifty-bias policies independently choose any of those four actions or skip on bullish and bearish signals. They skip flat signals. The policy that skips in both directions is excluded.

Stocks and Nifty 50 are measured against their own previous trading session close at the open of the signal minute. The selected strategy opens up to five positions at the next minute's open and exits at the 15:00 IST open. A bullish Nifty signal means its opening print was above the previous close at that time. An absent Nifty print or previous close leaves bias scenarios unevaluated. Fixed strategies can run without the index data.

Each pick receives 20% of the basket, with unused slots held in cash. The default modeled cost is 10 basis points on each side. Short results use unlevered notional exposure and do not model borrow fees, margin calls, short-sale restrictions, or liquidity. The fill model assumes execution at the bar open. A modeled basket loss at or beyond total equity sets compounded equity to zero.

~~~powershell
cargo run --locked --bin backtest -- lists data/backtest/lists
cargo run --locked --bin backtest -- download data/backtest/lists FROM_DATE TO_DATE data/backtest/prices.csv
cargo run --locked --bin backtest -- run data/backtest/lists data/backtest/prices.csv data/backtest/report
~~~

List all valid combinations and run either the full matrix or a filtered subset.

~~~powershell
cargo run --locked --bin backtest -- scenarios
cargo run --locked --bin backtest -- run data/backtest/lists data/backtest/prices.csv data/backtest/nifty50-0930 --index nifty50 --time 09:30 --strategy bias-up-buy-gainers-down-sell-losers
~~~

Omit filters to run everything, or use only one or two filters to compare a subset. Each run writes its reports into the output directory supplied on the command line.

Use YYYY-MM-DD for both dates. The download command uses the existing Kotak credentials and requests one-minute cash and Nifty 50 index candles along with previous session closes. You can supply another source using the CSV header below. The run command requires no broker login. Its optional trailing arguments are cost per side in basis points and minimum percentage of the index with data at signal time. Coverage defaults to 100%. The daily report records coverage and reasons for skipped sessions. If a selected stock lacks an entry or exit price, the basket is unavailable and the original selection is kept.

~~~csv
date,symbol,time,open,previous_close
2026-11-02,RELIANCE,09:15:00,1410.00,1400.00
2026-11-02,NIFTY50,09:15:00,24050.00,23900.00
~~~

These rows illustrate the file format. If the broker has no index history, include benchmark rows with symbol NIFTY50 from your historical price export. Use consistently adjusted prices across corporate actions. Supply signal-minute, entry-minute, and 15:00 observations. Dates with zero rows cannot be identified from an imported price file, so compare the daily report's input-session count with the trading calendar.

The lists command saves current official constituent snapshots. Using those lists for earlier dates introduces survivorship bias. For historical membership, supply files such as lists/nifty50/2026-04-01.csv with a Symbol column and optional Series column. The filename is the effective date. Rustro uses the latest snapshot on or before each test date and skips dates before the first snapshot. For renamed, suspended, or delisted listings missing from the current Kotak master, supply a historical price export.

- summary.csv compares returns, drawdowns, win rates, and coverage for every scenario.
- daily.csv shows basket results and skipped sessions for each scenario.
- trades.csv shows the selected stocks, prices, weights, and per-trade returns.

## References

- [Kotak Neo authentication](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/authentication.md)
- [Kotak Neo market data APIs](https://github.com/Kotak-Neo/Kotak-Neo/tree/main/docs/market-data-apis)
- [Kotak Neo order reports](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/order-report-apis.md)
- [NSE F&O 2026 holiday circular](https://nsearchives.nseindia.com/content/circulars/FAOP71777.pdf)
- [NSE supplemental 2026 holiday circular](https://nsearchives.nseindia.com/content/circulars/FAOP72262.pdf)
\n- [Kotak Neo market data WebSocket](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/market-data-apis/websocket.md)\n- [Kotak Neo order and position WebSocket](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/order-position-streaming-api.md)\n