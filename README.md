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

## References

- [Kotak Neo authentication](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/authentication.md)
- [Kotak Neo market data APIs](https://github.com/Kotak-Neo/Kotak-Neo/tree/main/docs/market-data-apis)
- [Kotak Neo order reports](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/order-report-apis.md)
- [NSE F&O 2026 holiday circular](https://nsearchives.nseindia.com/content/circulars/FAOP71777.pdf)
- [NSE supplemental 2026 holiday circular](https://nsearchives.nseindia.com/content/circulars/FAOP72262.pdf)
\n- [Kotak Neo market data WebSocket](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/market-data-apis/websocket.md)\n- [Kotak Neo order and position WebSocket](https://github.com/Kotak-Neo/Kotak-Neo/blob/main/docs/order-position-streaming-api.md)\n