#[path = "kotak_stream/mod.rs"]
mod stream;

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Asia::Kolkata;
use hmac::{Hmac, Mac};
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Sha1;
use tokio::sync::Mutex;

use crate::utils::RateLimiter;
use crate::{Bar, Config, Instrument, Result, Side, TradingError};

const LOGIN_URL: &str = "https://mis.kotaksecurities.com/login/1.0";
const FIN_KEY: &str = "neotradeapi";

struct Credentials {
    access_token: String,
    mobile: String,
    ucc: String,
    mpin: String,
    secret: Vec<u8>,
}

impl Credentials {
    fn from_env() -> Result<Self> {
        let access_token = required_env("KOTAK_ACCESS_TOKEN")?;
        let mobile = required_env("KOTAK_MOBILE_NUMBER")?;
        let ucc = required_env("KOTAK_UCC")?;
        let mpin = required_env("KOTAK_MPIN")?;
        let seed: String = required_env("KOTAK_TOTP_SECRET")?
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .collect::<String>()
            .to_ascii_uppercase();
        let secret = base32::decode(
            base32::Alphabet::RFC4648 { padding: false },
            seed.trim_end_matches('='),
        )
        .filter(|bytes| bytes.len() >= 10)
        .ok_or_else(|| {
            TradingError::ConfigError("KOTAK_TOTP_SECRET must be a registered Base32 seed".into())
        })?;
        if mpin.len() != 6 || !mpin.bytes().all(|b| b.is_ascii_digit()) {
            return Err(TradingError::ConfigError(
                "KOTAK_MPIN must contain six digits".into(),
            ));
        }
        Ok(Self {
            access_token,
            mobile,
            ucc,
            mpin,
            secret,
        })
    }
}

fn required_env(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| TradingError::ConfigError(format!("Set {name} in the environment")))
}

fn totp(secret: &[u8], timestamp: i64) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts arbitrary key lengths");
    mac.update(&(timestamp / 30).to_be_bytes());
    let hash = mac.finalize().into_bytes();
    let offset = usize::from(hash[19] & 0x0f);
    let value =
        u32::from_be_bytes(hash[offset..offset + 4].try_into().expect("four bytes")) & 0x7fff_ffff;
    format!("{:06}", value % 1_000_000)
}

#[derive(Deserialize)]
struct LoginResponse {
    data: LoginData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginData {
    token: String,
    sid: String,
    base_url: Option<String>,
    feed_url: Option<String>,
    rt_url: Option<String>,
    status: Option<String>,
    k_type: Option<String>,
}

#[derive(Clone)]
struct Session {
    auth: String,
    sid: String,
    base: Url,
    feed_url: Option<String>,
    order_feed_url: Option<String>,
    day: NaiveDate,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BrokerOrder {
    pub id: String,
    pub quantity: i32,
    pub average_price: Option<f64>,
    pub terminal: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Quote {
    pub price: f64,
    pub bid: Option<BookLevel>,
    pub ask: Option<BookLevel>,
}

#[derive(Debug, Clone, Copy)]
pub struct BookLevel {
    pub price: f64,
    pub quantity: i32,
}

#[derive(Default)]
struct SessionCache {
    session: Option<Session>,
    retry_after: Option<tokio::time::Instant>,
}

pub struct KotakClient {
    credentials: Credentials,
    http: Client,
    session: Mutex<SessionCache>,
    market_limit: RateLimiter,
    history_limit: RateLimiter,
    order_limit: RateLimiter,
    streams: stream::Streams,
}

impl KotakClient {
    pub fn from_env(config: &Config) -> Result<Self> {
        Ok(Self {
            credentials: Credentials::from_env()?,
            http: Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            session: Mutex::new(SessionCache::default()),
            market_limit: RateLimiter::new(config.rate_limit_market_data.min(25)),
            history_limit: RateLimiter::new(config.rate_limit_historical.min(25)),
            order_limit: RateLimiter::new(config.rate_limit_orders),
            streams: stream::Streams::default(),
        })
    }

    pub fn account_key(&self) -> String {
        use sha2::{Digest, Sha256};
        format!(
            "{:x}",
            Sha256::digest(self.credentials.ucc.to_ascii_uppercase().as_bytes())
        )
    }

    pub async fn authenticate(&self) -> Result<()> {
        self.session().await.map(|_| ())
    }

    pub(crate) fn start_streams(self: &std::sync::Arc<Self>, live: bool) -> stream::StreamTasks {
        stream::start(self, live)
    }

    /// Checks both WebSocket handshakes and waits for an update on the supplied instrument.
    /// This operation only reads account and market data.
    pub async fn check_websockets(
        self: &std::sync::Arc<Self>,
        exchange: &str,
        key: &str,
    ) -> Result<Quote> {
        let exchange = segment(exchange)?;
        let streams = self.start_streams(true);
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let quote = self.streams.market.quote(exchange, key, 300).await;
                if let Some(quote) = quote.filter(|_| self.streams.orders.connected()) {
                    return quote;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .map_err(|_| TradingError::WebSocketError(
            "Kotak stream check timed out waiting for an order-feed acknowledgement and a fresh market quote".into()
        ));
        streams.stop().await;
        self.streams.clear().await;
        result
    }

    pub(crate) async fn wait_for_order_update(&self) {
        self.streams.orders.changed.notified().await;
    }

    async fn stream_session_current(&self, session: &Session) -> bool {
        let cache = self.session.lock().await;
        let day = Utc::now().with_timezone(&Kolkata).date_naive();
        cache
            .session
            .as_ref()
            .is_some_and(|current| current.day == day && current.sid == session.sid)
    }

    async fn session(&self) -> Result<Session> {
        let mut cache = self.session.lock().await;
        let day = Utc::now().with_timezone(&Kolkata).date_naive();
        if let Some(session) = cache.session.as_ref().filter(|session| session.day == day) {
            return Ok(session.clone());
        }

        if cache
            .retry_after
            .is_some_and(|until| until > tokio::time::Instant::now())
        {
            return Err(TradingError::AuthenticationFailed(
                "Kotak login cooling down after a failed attempt".into(),
            ));
        }
        let remaining = 30 - Utc::now().timestamp().rem_euclid(30);
        if remaining <= 3 {
            tokio::time::sleep(Duration::from_secs(remaining as u64)).await;
        }
        let code = totp(&self.credentials.secret, Utc::now().timestamp());
        match self.direct_login(LOGIN_URL, &code, day).await {
            Ok(session) => {
                cache.retry_after = None;
                cache.session = Some(session.clone());
                Ok(session)
            }
            Err(error) => {
                cache.retry_after = Some(tokio::time::Instant::now() + Duration::from_secs(30));
                Err(error)
            }
        }
    }

    async fn direct_login(&self, login_url: &str, code: &str, day: NaiveDate) -> Result<Session> {
        let view = self
            .login_step(
                login_url,
                "tradeApiLogin",
                None,
                json!({
                    "mobileNumber": self.credentials.mobile,
                    "ucc": self.credentials.ucc,
                    "totp": code,
                }),
            )
            .await?;
        let trade = self
            .login_step(
                login_url,
                "tradeApiValidate",
                Some(&view),
                json!({
                    "mpin": self.credentials.mpin,
                }),
            )
            .await?;
        let base = trusted_url(trade.base_url.as_deref().unwrap_or_default())?;
        Ok(Session {
            auth: trade.token,
            sid: trade.sid,
            base,
            feed_url: trade.feed_url,
            order_feed_url: trade.rt_url,
            day,
        })
    }

    async fn login_step(
        &self,
        login_url: &str,
        step: &str,
        view: Option<&LoginData>,
        body: Value,
    ) -> Result<LoginData> {
        let mut request = self
            .http
            .post(format!("{login_url}/{step}"))
            .header("Authorization", &self.credentials.access_token)
            .header("neo-fin-key", FIN_KEY)
            .json(&body);
        if let Some(view) = view {
            request = request.header("Auth", &view.token).header("Sid", &view.sid);
        }
        let response = send(request).await.map_err(|error| {
            TradingError::AuthenticationFailed(format!("Kotak {step}: {error}"))
        })?;
        let data = serde_json::from_value::<LoginResponse>(response)
            .map_err(|_| {
                TradingError::AuthenticationFailed(format!("Kotak {step} rejected the login"))
            })?
            .data;
        let kind = if view.is_some() { "Trade" } else { "View" };
        if data.token.is_empty()
            || data.sid.is_empty()
            || data
                .status
                .as_deref()
                .is_some_and(|status| !status.eq_ignore_ascii_case("success"))
            || data
                .k_type
                .as_deref()
                .is_some_and(|value| !value.eq_ignore_ascii_case(kind))
        {
            return Err(TradingError::AuthenticationFailed(format!(
                "Incomplete Kotak {step} session"
            )));
        }
        Ok(data)
    }

    async fn invalidate(&self, session: &Session) {
        let mut cache = self.session.lock().await;
        if cache
            .session
            .as_ref()
            .is_some_and(|cached| cached.sid == session.sid)
        {
            cache.session = None;
        }
    }

    async fn market_get(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Value> {
        let session = self.session().await?;
        let result = send(
            self.http
                .get(endpoint(&session.base, path)?)
                .header("Authorization", &self.credentials.access_token)
                .query(query),
        )
        .await;
        if matches!(result, Err(TradingError::TokenExpired(_))) {
            self.invalidate(&session).await;
        }
        result
    }

    pub async fn get_candles(
        &self,
        token: &str,
        interval: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Bar>> {
        self.get_candles_with_exchange(token, "NSE", interval, from, to)
            .await
    }

    pub async fn get_candles_with_exchange(
        &self,
        token: &str,
        exchange: &str,
        interval: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Bar>> {
        let (wire_interval, max_days) = match interval {
            "ONE_DAY" | "D" => ("D", 180),
            "ONE_HOUR" | "60min" => ("60min", 90),
            "ONE_MINUTE" | "1min" => ("1min", 30),
            "FIVE_MINUTE" | "5min" => ("5min", 30),
            "FIFTEEN_MINUTE" | "15min" => ("15min", 60),
            _ => {
                return Err(TradingError::InvalidParameter(format!(
                    "Invalid candle interval {interval}"
                )))
            }
        };
        if from > to {
            return Err(TradingError::InvalidParameter(
                "Invalid candle date range".into(),
            ));
        }
        let key = format!("{}|{token}", segment(exchange)?);
        let mut start = from.with_timezone(&Kolkata).date_naive();
        let end = to.with_timezone(&Kolkata).date_naive();
        let mut bars = BTreeMap::new();
        while start <= end {
            let through = (start + chrono::Duration::days(max_days - 1)).min(end);
            self.history_limit.acquire().await;
            let response = self
                .market_get(
                    &["market-data", "1.0", "historical", "details"],
                    &[
                        ("neosymbol", &key),
                        ("fromdate", &start.to_string()),
                        ("todate", &through.to_string()),
                        ("interval", wire_interval),
                    ],
                )
                .await?;
            for bar in parse_candles(&response, wire_interval, to)? {
                if bar.timestamp >= from {
                    bars.insert(bar.timestamp, bar);
                }
            }
            start = through
                .succ_opt()
                .expect("broker dates are within the supported calendar");
        }
        Ok(bars.into_values().collect())
    }

    pub async fn get_ltp(&self, exchange: &str, key: &str) -> Result<f64> {
        self.quote(exchange, key, None)
            .await
            .map(|quote| quote.price)
    }

    pub async fn get_fresh_ltp(
        &self,
        exchange: &str,
        key: &str,
        max_age_seconds: u64,
    ) -> Result<f64> {
        self.get_fresh_quote(exchange, key, max_age_seconds)
            .await
            .map(|quote| quote.price)
    }

    pub async fn get_fresh_quote(
        &self,
        exchange: &str,
        key: &str,
        max_age_seconds: u64,
    ) -> Result<Quote> {
        if let Some(quote) = self
            .streams
            .market
            .quote(segment(exchange)?, key, max_age_seconds)
            .await
        {
            return Ok(quote);
        }
        self.quote(exchange, key, Some(max_age_seconds)).await
    }

    async fn quote(
        &self,
        exchange: &str,
        key: &str,
        max_age_seconds: Option<u64>,
    ) -> Result<Quote> {
        self.market_limit.acquire().await;
        let symbol = format!("{}|{key}", segment(exchange)?);
        let value = self
            .market_get(
                &[
                    "script-details",
                    "1.0",
                    "quotes",
                    "neosymbol",
                    &symbol,
                    "all",
                ],
                &[],
            )
            .await?;
        let quote = value
            .as_array()
            .and_then(|rows| rows.first())
            .ok_or_else(|| TradingError::MissingData(format!("No Kotak quote for {symbol}")))?;
        if let Some(max_age_seconds) = max_age_seconds {
            let stamp = &quote["lstup_time"];
            let time = number(stamp).map(|stamp| stamp as i64).or_else(|| {
                let timestamp = stamp.as_str()?.split_once(" (")?.0;
                DateTime::parse_from_str(timestamp, "%a %b %d %Y %H:%M:%S GMT%z")
                    .ok()
                    .map(|stamp| stamp.timestamp())
            });
            let age = time.map(|stamp| Utc::now().timestamp().saturating_sub(stamp));
            if !age.is_some_and(|age| age >= -5 && age <= max_age_seconds as i64) {
                return Err(TradingError::DataGap(format!(
                    "Missing or stale Kotak quote for {symbol}"
                )));
            }
        }
        let price = number(&quote["ltp"])
            .filter(|price| *price > 0.0)
            .ok_or_else(|| TradingError::MissingData(format!("No Kotak quote for {symbol}")))?;
        Ok(Quote {
            price,
            bid: best_level(&quote["depth"]["buy"]),
            ask: best_level(&quote["depth"]["sell"]),
        })
    }

    pub async fn download_instrument_master(&self) -> Result<Vec<Instrument>> {
        let response = self
            .market_get(&["script-details", "1.0", "masterscrip", "file-paths"], &[])
            .await?;
        let paths = response["data"]["filesPaths"]
            .as_array()
            .or_else(|| response["filesPaths"].as_array())
            .ok_or_else(|| TradingError::MissingData("Missing Kotak instrument files".into()))?;
        let mut instruments = Vec::new();
        for (segment, filenames) in [
            ("NSE", &["nse_cm-v1.csv", "nse_cm.csv"][..]),
            ("NFO", &["nse_fo.csv"][..]),
        ] {
            let path = paths
                .iter()
                .filter_map(Value::as_str)
                .find(|path| filenames.iter().any(|filename| path.ends_with(filename)))
                .ok_or_else(|| {
                    TradingError::MissingData(format!("Missing Kotak {segment} instrument file"))
                })?;
            let response = self
                .http
                .get(trusted_url(path)?)
                .send()
                .await
                .map_err(|error| error.without_url())?
                .error_for_status()
                .map_err(|error| error.without_url())?;
            let bytes = response
                .bytes()
                .await
                .map_err(|error| error.without_url())?;
            instruments.extend(parse_instruments(&bytes, segment)?);
        }
        Ok(instruments)
    }

    async fn order_request(&self, path: &[&str], body: Option<Value>) -> Result<Value> {
        self.order_limit.acquire().await;
        let session = self.session().await?;
        let url = endpoint(&session.base, path)?;
        let mut request = match body {
            Some(body) => self.http.post(url).form(&[("jData", body.to_string())]),
            None => self.http.get(url),
        };
        request = request
            .header("Auth", &session.auth)
            .header("Sid", &session.sid)
            .header("neo-fin-key", FIN_KEY)
            .header("Accept", "application/json");
        let result = send(request).await.and_then(|response| {
            if number(&response["stCode"]) == Some(1003.0) {
                Err(TradingError::TokenExpired(
                    "Kotak trading session expired".into(),
                ))
            } else {
                Ok(response)
            }
        });
        if matches!(result, Err(TradingError::TokenExpired(_))) {
            self.invalidate(&session).await;
        }
        result
    }

    pub async fn submit_order(
        &self,
        instrument: &Instrument,
        side: Side,
        quantity: i32,
        price: f64,
        tag: &str,
    ) -> Result<String> {
        let response = self
            .order_request(
                &["quick", "order", "rule", "ms", "place"],
                Some(json!({
                    "am": "NO", "dq": "0", "es": segment(&instrument.exch_seg)?,
                    "mp": "0", "pc": "NRML", "pr": format!("{price:.4}"), "pt": "L",
                    "qt": quantity.to_string(), "rt": "IOC", "tp": "0", "ts": instrument.symbol,
                    "tt": if side == Side::Buy { "B" } else { "S" }, "ig": tag, "os": "NEOTRADEAPI"
                })),
            )
            .await
            .map_err(|error| match error {
                TradingError::BrokerApiError { ref code, .. } if code == "400" => {
                    TradingError::OrderRejected("Kotak rejected the order parameters".into())
                }
                other => other,
            })?;
        response["nOrdNo"].as_str().filter(|id| !id.is_empty())
            .filter(|_| broker_ok(&response))
            .map(str::to_owned)
            .ok_or_else(|| TradingError::OrderPlacementFailed("Kotak did not return an order number. Reconcile the order book before retrying.".into()))
    }

    pub async fn net_position(&self, instrument: &Instrument) -> Result<i64> {
        let response = self
            .order_request(&["quick", "user", "positions"], None)
            .await?;
        parse_position(
            &response,
            segment(&instrument.exch_seg)?,
            &instrument.symbol,
        )
    }

    pub async fn find_order(&self, id: Option<&str>, tag: &str) -> Result<Option<BrokerOrder>> {
        if let Some(id) = id {
            if let Some(order) = self.streams.orders.completed(id).await {
                return Ok(Some(order));
            }
            match self
                .order_request(&["quick", "user", "orders", id], None)
                .await
            {
                Ok(response) => {
                    if number(&response["stCode"]) != Some(5203.0) {
                        if let Some(order) = parse_order(&response, Some(id), tag)? {
                            return Ok(Some(order));
                        }
                    }
                }
                Err(TradingError::BrokerApiError { code, .. }) if code == "404" => {}
                Err(error) => return Err(error),
            }
        }
        let response = self
            .order_request(&["quick", "user", "orders"], None)
            .await?;
        if number(&response["stCode"]) == Some(5203.0) {
            return Ok(None);
        }
        parse_order(&response, id, tag)
    }
}

fn trusted_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)
        .map_err(|_| TradingError::AuthenticationFailed("Invalid Kotak URL".into()))?;
    let trusted = url.host_str().is_some_and(|host| {
        host == "kotaksecurities.com"
            || host.ends_with(".kotaksecurities.com")
            || host == "kotakneo.com"
            || host.ends_with(".kotakneo.com")
    });
    if url.scheme() != "https" || !trusted || !url.username().is_empty() || url.password().is_some()
    {
        return Err(TradingError::AuthenticationFailed(
            "Untrusted Kotak URL".into(),
        ));
    }
    Ok(url)
}

fn endpoint(base: &Url, path: &[&str]) -> Result<Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| TradingError::InternalError("Invalid Kotak API base URL".into()))?
        .pop_if_empty()
        .extend(path.iter().copied());
    Ok(url)
}

async fn send(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await.map_err(|error| error.without_url())?;
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err(TradingError::TokenExpired(
                "Kotak session or access token was declined".into(),
            ));
        }
        StatusCode::TOO_MANY_REQUESTS => {
            return Err(TradingError::RateLimitExceeded("Kotak".into()))
        }
        status if !status.is_success() => {
            return Err(TradingError::BrokerApiError {
                code: status.as_u16().to_string(),
                message: "Kotak request failed".into(),
            });
        }
        _ => {}
    }
    Ok(response.json().await.map_err(|error| error.without_url())?)
}

fn segment(exchange: &str) -> Result<&'static str> {
    match exchange {
        "NSE" | "nse_cm" => Ok("nse_cm"),
        "NFO" | "nse_fo" => Ok("nse_fo"),
        _ => Err(TradingError::InvalidParameter(format!(
            "Unsupported Kotak exchange {exchange}"
        ))),
    }
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite())
}

fn best_level(value: &Value) -> Option<BookLevel> {
    let row = value.as_array()?.first()?;
    let price = number(&row["price"]).filter(|value| *value > 0.0)?;
    let quantity = number(&row["quantity"])
        .filter(|value| *value > 0.0 && *value <= f64::from(i32::MAX) && value.fract() == 0.0)?;
    Some(BookLevel {
        price,
        quantity: quantity as i32,
    })
}

fn broker_ok(value: &Value) -> bool {
    matches!(value["stat"].as_str(), Some("Ok"))
}

fn parse_position(value: &Value, segment: &str, symbol: &str) -> Result<i64> {
    if number(&value["stCode"]) == Some(5203.0) {
        return Ok(0);
    }
    let rows = value["data"]
        .as_array()
        .filter(|_| broker_ok(value))
        .ok_or_else(|| TradingError::MissingData("Kotak position report unavailable".into()))?;
    let mut positions = rows.iter().filter(|row| {
        row["exSeg"].as_str() == Some(segment)
            && row["trdSym"].as_str() == Some(symbol)
            && row["prod"].as_str() == Some("NRML")
    });
    let Some(row) = positions.next() else {
        return Ok(0);
    };
    if positions.next().is_some() {
        return Err(TradingError::RecoveryFailed(format!(
            "Multiple Kotak positions matched {symbol}"
        )));
    }
    let shares = |key| {
        number(&row[key])
            .filter(|qty| *qty >= 0.0 && *qty <= i32::MAX as f64 && qty.fract() == 0.0)
            .map(|qty| qty as i64)
            .ok_or_else(|| {
                TradingError::MissingData(format!("Invalid Kotak quantity {key} for {symbol}"))
            })
    };
    Ok(shares("flBuyQty")? + shares("cfBuyQty")? - shares("flSellQty")? - shares("cfSellQty")?)
}

fn parse_order(value: &Value, id: Option<&str>, tag: &str) -> Result<Option<BrokerOrder>> {
    let data = &value["data"];
    let rows = if broker_ok(value) {
        data.as_array()
            .map(Vec::as_slice)
            .or_else(|| data.is_object().then(|| std::slice::from_ref(data)))
    } else {
        None
    }
    .ok_or_else(|| TradingError::MissingData("Kotak order report unavailable".into()))?;
    let mut matches = rows.iter().filter(|row| match id {
        Some(id) => row["nOrdNo"].as_str() == Some(id),
        None => row["GuiOrdId"].as_str() == Some(tag),
    });
    let Some(row) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(TradingError::RecoveryFailed(
            "Multiple Kotak orders match the same order intent".into(),
        ));
    }
    parse_order_row(row).map(Some)
}

fn parse_order_row(row: &Value) -> Result<BrokerOrder> {
    let id = row["nOrdNo"].as_str().filter(|id| !id.is_empty());
    let quantity =
        number(&row["fldQty"]).filter(|n| *n >= 0.0 && *n <= i32::MAX as f64 && n.fract() == 0.0);
    let status = row["ordSt"].as_str().map(str::to_ascii_lowercase);
    let (Some(id), Some(quantity), Some(status)) = (id, quantity, status) else {
        return Err(TradingError::MissingData(
            "Incomplete Kotak order status".into(),
        ));
    };
    let average_price = number(&row["avgPrc"]).filter(|price| *price > 0.0);
    let terminal = matches!(
        status.as_str(),
        "complete" | "rejected" | "cancelled" | "canceled"
    );
    if (quantity > 0.0 && average_price.is_none()) || (status == "complete" && quantity == 0.0) {
        return Err(TradingError::MissingData(
            "Incomplete Kotak execution details".into(),
        ));
    }
    Ok(BrokerOrder {
        id: id.to_owned(),
        quantity: quantity as i32,
        average_price,
        terminal,
    })
}

fn parse_candles(value: &Value, interval: &str, now: DateTime<Utc>) -> Result<Vec<Bar>> {
    let rows = value["data"]["candles"]
        .as_array()
        .filter(|_| value["status"].as_str() == Some("success"))
        .ok_or_else(|| TradingError::MissingData("Kotak candles unavailable".into()))?;
    rows.iter()
        .filter_map(|row| {
            let parse = || {
                let timestamp = row[0].as_str()?;
                let timestamp = DateTime::parse_from_rfc3339(timestamp)
                    .or_else(|_| DateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%z"))
                    .ok()?
                    .with_timezone(&Utc);
                let (open, high, low, close, volume) = (
                    number(&row[1])?,
                    number(&row[2])?,
                    number(&row[3])?,
                    number(&row[4])?,
                    number(&row[5])?,
                );
                (low > 0.0 && high >= open.max(close) && low <= open.min(close) && volume >= 0.0)
                    .then_some(Bar {
                        timestamp,
                        timestamp_ms: timestamp.timestamp_millis(),
                        open,
                        high,
                        low,
                        close,
                        volume: volume as i64,
                        bar_complete: true,
                    })
            };
            match parse() {
                None => Some(Err(TradingError::InvalidBarData(
                    "Invalid Kotak candle row".into(),
                ))),
                Some(bar) => {
                    let complete = if interval == "D" {
                        bar.timestamp.with_timezone(&Kolkata).date_naive()
                            < now.with_timezone(&Kolkata).date_naive()
                    } else {
                        let minutes = interval
                            .trim_end_matches("min")
                            .parse::<i64>()
                            .expect("known interval");
                        bar.timestamp + chrono::Duration::minutes(minutes) <= now
                    };
                    complete.then_some(Ok(bar))
                }
            }
        })
        .collect()
}

fn parse_instruments(bytes: &[u8], segment: &str) -> Result<Vec<Instrument>> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let invalid = |error: csv::Error| {
        TradingError::MissingData(format!("Invalid Kotak {segment} CSV: {error}"))
    };
    let headers = reader.headers().map_err(invalid)?.clone();
    let column = |key: &str| {
        headers
            .iter()
            .position(|column| column.trim_start_matches('\u{feff}').trim_end_matches(';') == key)
    };
    let fields = [
        "pSymbol",
        "pTrdSymbol",
        "pSymbolName",
        "dTickSize",
        "lLotSize",
        "pInstType",
        "pOptionType",
        "lExpiryDate",
        "dStrikePrice",
        "lFreezeQty",
    ];
    let columns: Vec<_> = fields.iter().map(|key| column(key)).collect();
    if columns[..5].iter().any(Option::is_none)
        || (segment == "NFO" && columns[5..9].iter().any(Option::is_none))
    {
        return Err(TradingError::MissingData(format!(
            "Missing columns in Kotak {segment} instrument CSV"
        )));
    }
    let mut result = Vec::new();
    for row in reader.records() {
        let row = row.map_err(invalid)?;
        let get = |index: usize| columns[index].and_then(|i| row.get(i)).unwrap_or_default();
        let (token, symbol, name) = (get(0), get(1), get(2));
        let kind = get(5);
        let option = matches!(get(6), "CE" | "PE");
        let lotsize = get(4).parse::<i32>().unwrap_or(0);
        let tick_size = get(3).parse::<f64>().unwrap_or(0.0) / 100.0;
        if token.is_empty() || symbol.is_empty() || name.is_empty() || lotsize <= 0 {
            continue;
        }
        let (expiry, strike) = if segment == "NFO" {
            let expiry = get(7)
                .parse::<i64>()
                .ok()
                .filter(|seconds| *seconds > 0)
                .and_then(|seconds| seconds.checked_add(315_511_200))
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
            let strike = get(8).parse::<f64>().unwrap_or(-1.0) / 100.0;
            let Some(expiry) = expiry else { continue };
            if !tick_size.is_finite()
                || tick_size <= 0.0
                || (option && (!strike.is_finite() || strike <= 0.0))
            {
                continue;
            }
            (
                expiry
                    .with_timezone(&Kolkata)
                    .format("%d%b%Y")
                    .to_string()
                    .to_ascii_uppercase(),
                strike,
            )
        } else {
            (String::new(), 0.0)
        };
        result.push(Instrument {
            token: token.into(),
            symbol: symbol.into(),
            name: name.into(),
            expiry,
            strike,
            lotsize,
            instrument_type: if segment == "NSE" {
                "EQ".into()
            } else {
                kind.into()
            },
            exch_seg: segment.into(),
            tick_size,
            freeze_quantity: get(9).parse::<i32>().ok().filter(|qty| *qty > 0),
        });
    }
    if result.is_empty() {
        return Err(TradingError::MissingData(format!(
            "Empty Kotak {segment} instrument CSV"
        )));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_login_passes_view_auth_to_mpin_validation() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let exchange = tokio::spawn(async move {
            for stage in 0..2 {
                let (socket, _) = server.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    let count = socket.read_line(&mut line).await.unwrap();
                    assert!(count > 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains("\r\nauthorization: test-access-token\r\n"));
                assert!(headers.contains("\r\nneo-fin-key: neotradeapi\r\n"));
                let size: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .and_then(|size| size.parse().ok())
                    })
                    .unwrap();
                let mut body = vec![0; size];
                socket.read_exact(&mut body).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();

                let response = if stage == 0 {
                    assert!(headers.starts_with("post /login/1.0/tradeapilogin "));
                    assert!(!headers.contains("\r\nauth:"));
                    assert_eq!(body, json!({"mobileNumber":"+910000000000","ucc":"TEST","totp":"287082"}));
                    json!({"data":{"token":"view-token","sid":"view-id","status":"success","kType":"View"}})
                } else {
                    assert!(headers.starts_with("post /login/1.0/tradeapivalidate "));
                    assert!(headers.contains("\r\nauth: view-token\r\n"));
                    assert!(headers.contains("\r\nsid: view-id\r\n"));
                    assert_eq!(body, json!({"mpin":"012345"}));
                    json!({"data":{"token":"trade-token","sid":"trade-id","status":"success","kType":"Trade",
                        "baseUrl":"https://neo-gw.kotaksecurities.com/test-prefix"}})
                }.to_string();

                socket.get_mut().write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                ).as_bytes()).await.unwrap();
            }
        });

        let credentials = Credentials {
            access_token: "test-access-token".into(),
            mobile: "+910000000000".into(),
            ucc: "TEST".into(),
            mpin: "012345".into(),
            secret: b"12345678901234567890".to_vec(),
        };
        let client = KotakClient {
            credentials,
            http: Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            session: Mutex::new(SessionCache::default()),
            market_limit: RateLimiter::new(1),
            history_limit: RateLimiter::new(1),
            order_limit: RateLimiter::new(1),
            streams: stream::Streams::default(),
        };
        let day = NaiveDate::from_ymd_opt(2026, 8, 20).unwrap();
        let generated = totp(&client.credentials.secret, 59);
        let session = client
            .direct_login(&format!("http://{address}/login/1.0"), &generated, day)
            .await
            .unwrap();
        assert_eq!(session.auth, "trade-token");
        assert_eq!(session.sid, "trade-id");
        assert_eq!(session.base.path(), "/test-prefix");
        exchange.await.unwrap();
    }

    #[test]
    fn totp_matches_rfc6238_sha1_vectors_at_six_digits() {
        let secret = b"12345678901234567890";
        assert_eq!(totp(secret, 59), "287082");
        assert_eq!(totp(secret, 1_111_111_109), "081804");
        assert_eq!(totp(secret, 1_111_111_111), "050471");
    }

    #[test]
    fn kotak_positions_include_carried_units_and_filter_product() {
        let response = json!({"stat":"Ok","data":[{
            "exSeg":"nse_fo","trdSym":"XYZ26DEC100CE","prod":"NRML",
            "cfBuyQty":"75","cfSellQty":0,"flBuyQty":25,"flSellQty":"50"
        }, {
            "exSeg":"nse_fo","trdSym":"XYZ26DEC100CE","prod":"MIS",
            "flBuyQty":"100"
        }]});
        assert_eq!(
            parse_position(&response, "nse_fo", "XYZ26DEC100CE").unwrap(),
            50
        );
        assert_eq!(parse_position(&response, "nse_fo", "OTHER").unwrap(), 0);
    }

    #[test]
    fn kotak_order_report_preserves_terminal_partial_fills() {
        let response = json!({"stat":"Ok","data":[{
            "nOrdNo":"123","GuiOrdId":"test","fldQty":25,"avgPrc":"112.05","ordSt":"cancelled"
        }]});
        let fill = parse_order(&response, None, "test").unwrap().unwrap();
        assert!(fill.terminal);
        assert_eq!(fill.quantity, 25);
        assert_eq!(fill.average_price, Some(112.05));
        assert!(parse_order(&response, Some("456"), "test")
            .unwrap()
            .is_none());
    }

    #[test]
    fn order_lookup_accepts_a_single_documented_order_record() {
        let response = json!({"stat":"Ok","data":{
            "nOrdNo":"123","fldQty":"25","avgPrc":"112.05","ordSt":"complete"
        }});
        let fill = parse_order(&response, Some("123"), "test")
            .unwrap()
            .unwrap();
        assert!(fill.terminal);
        assert_eq!(fill.quantity, 25);
    }

    #[test]
    fn kotak_candles_filter_open_bars_and_parse_india_offset() {
        let wire = json!({"status":"success","data":{"candles":[
            ["2026-08-20T09:15:00+0530",10,12,9,11,25,0],
            ["2026-08-20T10:15:00+0530",11,12,9,10,8,0]
        ]}});
        let now = DateTime::parse_from_rfc3339("2026-08-20T04:50:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let bars = parse_candles(&wire, "60min", now).unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].timestamp.to_rfc3339(), "2026-08-20T03:45:00+00:00");
    }

    #[test]
    fn kotak_master_normalizes_contract_prices() {
        let csv = b"pSymbol,pTrdSymbol,pSymbolName,dTickSize ,lLotSize,pInstType,pOptionType,lExpiryDate ,dStrikePrice;\n11,TCS26FUTCE,TCS,5,25,OPTSTK,CE,1471848000,350000\n";
        let result = parse_instruments(csv, "NFO").unwrap();
        assert_eq!(result[0].token, "11");
        assert_eq!(result[0].strike, 3500.0);
        assert_eq!(result[0].tick_size, 0.05);
        assert!(result[0].expiry.ends_with("2026"));
    }
}
