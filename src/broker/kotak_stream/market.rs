use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{Mutex, Notify};
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info};

use super::{
    authentication_message, connect, flush_pong, market_url, receive, send, token_expired,
    websocket_error, Socket, HEARTBEAT, IDLE_LIMIT, IO_TIMEOUT, SESSION_CHECK,
};
use crate::broker::kotak::{number, BookLevel, KotakClient, Quote, Session};
use crate::Result;

const MAX_SUBSCRIPTIONS: usize = 256;
const MAX_CACHE_AGE: Duration = Duration::from_secs(15);
const HEADER_LEN: usize = 9;
const INDEX_CODE: u16 = 7207;
const PICTURE_CODE: u16 = 7208;

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct Key {
    exchange: &'static str,
    token: String,
    index: bool,
}

impl Key {
    fn requested(exchange: &'static str, token: &str) -> Option<Self> {
        if let Ok(number) = token.parse::<u32>() {
            return Some(Self {
                exchange,
                token: number.to_string(),
                index: false,
            });
        }
        // Rustro currently requests a named index only for the VIX risk check.
        (exchange == "nse_cm" && token.eq_ignore_ascii_case("INDIA VIX")).then(|| Self {
            exchange,
            token: "INDIA VIX".into(),
            index: true,
        })
    }
}

struct CachedQuote {
    quote: Quote,
    exchange_timestamp: i64,
    received: Instant,
}

#[derive(Default)]
struct State {
    desired: BTreeMap<Key, Instant>,
    quotes: BTreeMap<Key, CachedQuote>,
}

#[derive(Default)]
pub(in crate::broker::kotak) struct MarketFeed {
    state: Mutex<State>,
    changed: Notify,
}

impl MarketFeed {
    pub(in crate::broker::kotak) async fn quote(
        &self,
        exchange: &'static str,
        token: &str,
        max_age_seconds: u64,
    ) -> Option<Quote> {
        let key = Key::requested(exchange, token)?;
        let mut state = self.state.lock().await;
        if state.desired.insert(key.clone(), Instant::now()).is_none() {
            if state.desired.len() > MAX_SUBSCRIPTIONS {
                if let Some(oldest) = state
                    .desired
                    .iter()
                    .filter(|(existing, _)| **existing != key)
                    .min_by_key(|(_, last_access)| **last_access)
                    .map(|(oldest, _)| oldest.clone())
                {
                    state.desired.remove(&oldest);
                    state.quotes.remove(&oldest);
                }
            }
            self.changed.notify_one();
        }
        let cached = state.quotes.get(&key)?;
        let age = Utc::now()
            .timestamp()
            .saturating_sub(cached.exchange_timestamp);
        let age_limit = i64::try_from(max_age_seconds).unwrap_or(i64::MAX);
        (cached.received.elapsed() <= MAX_CACHE_AGE && (-5..=age_limit).contains(&age))
            .then_some(cached.quote)
    }

    async fn desired(&self) -> BTreeSet<Key> {
        self.state.lock().await.desired.keys().cloned().collect()
    }

    pub(super) async fn disconnect(&self) {
        self.state.lock().await.quotes.clear();
    }

    async fn accept(&self, frame: &[u8], dividers: Dividers) {
        let mut state = self.state.lock().await;
        let received = Instant::now();
        for (key, quote, exchange_timestamp) in
            packets(frame).filter_map(|packet| decode(packet, dividers))
        {
            if state.desired.contains_key(&key)
                && state
                    .quotes
                    .get(&key)
                    .is_none_or(|prior| exchange_timestamp >= prior.exchange_timestamp)
            {
                state.quotes.insert(
                    key,
                    CachedQuote {
                        quote,
                        exchange_timestamp,
                        received,
                    },
                );
            }
        }
    }
}

pub(super) async fn run(client: &KotakClient, session: &Session) -> Result<()> {
    let socket = connect(&market_url(session)?).await?;
    run_connected(client, session, socket).await
}

async fn run_connected(client: &KotakClient, session: &Session, mut socket: Socket) -> Result<()> {
    let now = Utc::now();
    let auth = json!({
        "user": client.credentials.ucc,
        "auth": session.sid,
        "format": "native_batch",
        "source": "NEOTRADEAPI",
        "platform": "Web",
        "version": "1.2.3",
        "sdk_version": 2,
        "sdk_date": now.to_rfc3339(),
        "conn_req_time": now.timestamp_millis(),
        "sessionValidation": false,
    });
    send(&mut socket, Message::Text(auth.to_string())).await?;
    let dividers = timeout(IO_TIMEOUT, authenticate(&mut socket))
        .await
        .map_err(|_| websocket_error("Kotak market feed authentication timed out"))??;
    info!("Kotak market data WebSocket connected");
    stream(client, session, &mut socket, dividers).await
}

#[derive(Clone, Copy)]
struct Dividers {
    cash: f64,
    derivatives: f64,
}

impl Default for Dividers {
    fn default() -> Self {
        Self {
            cash: 100.0,
            derivatives: 100.0,
        }
    }
}

async fn authenticate(socket: &mut Socket) -> Result<Dividers> {
    let mut dividers = Dividers::default();
    loop {
        match authentication_message(socket).await? {
            Message::Text(text) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let code = value["message_code"].as_u64();
                match code {
                    Some(1120) => return Err(token_expired()),
                    Some(1117 | 1119) => {
                        let exchanges = &value["exchanges"];
                        let divider = |exchange: &str| {
                            number(&exchanges[exchange]["divider"]).filter(|d| *d > 0.0)
                        };
                        dividers.cash = divider("nse_cm").unwrap_or(dividers.cash);
                        dividers.derivatives = divider("nse_fo").unwrap_or(dividers.derivatives);
                        if code == Some(1117) {
                            return Ok(dividers);
                        }
                    }
                    _ => {}
                }
            }
            Message::Ping(_) => flush_pong(socket).await?,
            _ => {}
        }
    }
}

async fn stream(
    client: &KotakClient,
    session: &Session,
    socket: &mut Socket,
    dividers: Dividers,
) -> Result<()> {
    let feed = &client.streams.market;
    let mut active = BTreeSet::new();
    let mut last_seen = Instant::now();
    let mut last_session_check = last_seen;
    let mut heartbeat = tokio::time::interval_at(last_seen + HEARTBEAT, HEARTBEAT);
    sync_subscriptions(socket, &mut active, feed.desired().await).await?;
    loop {
        tokio::select! {
            frame = receive(socket) => {
                last_seen = Instant::now();
                match frame? {
                    Message::Binary(bytes) => feed.accept(&bytes, dividers).await,
                    Message::Ping(_) => flush_pong(socket).await?,
                    Message::Text(text) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            match value["message_code"].as_u64() {
                                Some(1120) => return Err(token_expired()),
                                Some(1109) if value["error_code"].as_i64().is_some_and(|code| code != 0) => {
                                    debug!("Kotak market feed rejected a subscription; affected quotes use REST");
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = feed.changed.notified() => {
                sync_subscriptions(socket, &mut active, feed.desired().await).await?;
            }
            _ = heartbeat.tick() => {
                if last_seen.elapsed() >= IDLE_LIMIT {
                    return Err(websocket_error("Kotak market feed heartbeat was missed"));
                }
                if last_session_check.elapsed() >= SESSION_CHECK {
                    if !client.stream_session_current(session).await {
                        return Ok(());
                    }
                    last_session_check = Instant::now();
                }
                send(socket, Message::Ping(Vec::new())).await?;
            }
        }
    }
}

async fn sync_subscriptions(
    socket: &mut Socket,
    active: &mut BTreeSet<Key>,
    desired: BTreeSet<Key>,
) -> Result<()> {
    for (keys, subscribe) in [
        (active.difference(&desired), false),
        (desired.difference(active), true),
    ] {
        let keys: Vec<_> = keys.collect();
        for index in [false, true] {
            let event = match (index, subscribe) {
                (false, true) => "subscribeScrips",
                (false, false) => "unsubscribeScrips",
                (true, true) => "subscribeIndices",
                (true, false) => "unsubscribeIndices",
            };
            let tokens: Vec<_> = keys
                .iter()
                .filter(|key| key.index == index)
                .map(|key| format!("{}|{}", key.exchange, key.token))
                .collect();
            for batch in tokens.chunks(50) {
                let request =
                    json!({"event": event, "inputtoken": batch.join(","), "ack_symbol": true});
                send(socket, Message::Text(request.to_string())).await?;
            }
        }
    }
    *active = desired;
    Ok(())
}

fn packets(frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut remainder = frame;
    std::iter::from_fn(move || {
        let length = usize::from(u16::from_le_bytes(read(remainder, 0)?));
        if length < HEADER_LEN || length > remainder.len() {
            remainder = &[];
            return None;
        }
        let (packet, next) = remainder.split_at(length);
        remainder = next;
        Some(packet)
    })
}

fn read<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn decode(packet: &[u8], dividers: Dividers) -> Option<(Key, Quote, i64)> {
    let (exchange, divider) = match *packet.get(4)? {
        1 => ("nse_cm", dividers.cash),
        2 => ("nse_fo", dividers.derivatives),
        _ => return None,
    };
    let code = u16::from_le_bytes(read(packet, 2)?);
    let level = *packet.get(5)?;
    if code == INDEX_CODE && exchange == "nse_cm" {
        let name = std::str::from_utf8(packet.get(66..87)?)
            .ok()?
            .split('\0')
            .next()?
            .trim();
        let key = Key::requested(exchange, name).filter(|key| key.index)?;
        let price = f64::from(i32::from_le_bytes(read(packet, 29)?)) / divider;
        let stamp = i64::from_le_bytes(read(packet, 33)?);
        return (price > 0.0 && stamp > 0).then_some((
            key,
            Quote {
                price,
                bid: None,
                ask: None,
            },
            stamp,
        ));
    }
    if code != PICTURE_CODE
        || !matches!(level, 2 | 4 | 8)
        || packet.len() < if level == 4 { 176 } else { 144 }
    {
        return None;
    }
    let token = u32::from_le_bytes(read(packet, 9)?);
    let price = f64::from(u32::from_le_bytes(read(packet, 69)?)) / divider;
    let stamp = i64::from_le_bytes(read(packet, 45)?);
    if price <= 0.0 || stamp <= 0 {
        return None;
    }
    let (bids, asks) = if level == 4 {
        (1, 1)
    } else {
        (
            u32::from_le_bytes(read(packet, 89)?) as usize,
            u32::from_le_bytes(read(packet, 93)?) as usize,
        )
    };
    let depth = |row: usize| {
        let offset = 144_usize.checked_add(row.checked_mul(16)?)?;
        let quantity = i32::try_from(i64::from_le_bytes(read(packet, offset)?)).ok()?;
        let price = f64::from(i32::from_le_bytes(read(packet, offset + 8)?)) / divider;
        (price > 0.0 && quantity > 0).then_some(BookLevel { price, quantity })
    };
    let bid = (bids > 0).then(|| depth(0)).flatten();
    let ask = (asks > 0).then(|| depth(bids)).flatten();
    Some((
        Key {
            exchange,
            token: token.to_string(),
            index: false,
        },
        Quote { price, bid, ask },
        stamp,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::kotak::stream::tests::client_and_session;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;

    fn touch_line(stamp: i64) -> Vec<u8> {
        let mut packet = vec![0; 176];
        packet[..2].copy_from_slice(&176_u16.to_le_bytes());
        packet[2..4].copy_from_slice(&PICTURE_CODE.to_le_bytes());
        packet[4] = 2;
        packet[5] = 4;
        packet[9..13].copy_from_slice(&123_u32.to_le_bytes());
        packet[45..53].copy_from_slice(&stamp.to_le_bytes());
        packet[69..73].copy_from_slice(&12500_u32.to_le_bytes());
        packet[144..152].copy_from_slice(&50_i64.to_le_bytes());
        packet[152..156].copy_from_slice(&12495_i32.to_le_bytes());
        packet[160..168].copy_from_slice(&75_i64.to_le_bytes());
        packet[168..172].copy_from_slice(&12505_i32.to_le_bytes());
        packet
    }

    #[test]
    fn decodes_batched_depth_and_ignores_truncated_tail() {
        let packet = touch_line(1_800_000_000);
        let mut batch = packet.clone();
        batch.extend_from_slice(&packet[..50]);
        let mut decoded = packets(&batch).filter_map(|packet| decode(packet, Dividers::default()));
        let (key, quote, _) = decoded.next().unwrap();
        assert_eq!(key.token, "123");
        assert_eq!(quote.price, 125.0);
        assert_eq!(quote.bid.unwrap().price, 124.95);
        assert_eq!(quote.ask.unwrap().quantity, 75);
        assert!(decoded.next().is_none());
        assert!(packets(&[0, 0]).next().is_none());
    }

    #[tokio::test]
    async fn uses_index_updates_only_when_the_exchange_timestamp_is_fresh() {
        let feed = MarketFeed::default();
        let now = Utc::now().timestamp();
        let mut packet = vec![0; 87];
        packet[..2].copy_from_slice(&87_u16.to_le_bytes());
        packet[2..4].copy_from_slice(&INDEX_CODE.to_le_bytes());
        packet[4] = 1;
        packet[29..33].copy_from_slice(&1450_i32.to_le_bytes());
        packet[66..75].copy_from_slice(b"INDIA VIX");

        assert!(feed.quote("nse_cm", "INDIA VIX", 30).await.is_none());
        packet[33..41].copy_from_slice(&(now - 60).to_le_bytes());
        feed.accept(&packet, Dividers::default()).await;
        assert!(feed.quote("nse_cm", "INDIA VIX", 30).await.is_none());
        packet[33..41].copy_from_slice(&now.to_le_bytes());
        feed.accept(&packet, Dividers::default()).await;
        assert_eq!(
            feed.quote("nse_cm", "INDIA VIX", 30).await.unwrap().price,
            14.5
        );
    }

    #[tokio::test]
    async fn subscribes_receives_quotes_and_replays_subscription_after_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = reqwest::Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
        let (client, session) = client_and_session();
        let feed = &client.streams.market;
        assert!(feed.quote("nse_fo", "123", 30).await.is_none());
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
                let login = socket.next().await.unwrap().unwrap().into_text().unwrap();
                let login: Value = serde_json::from_str(&login).unwrap();
                assert_eq!(login["auth"], "trade-sid");
                assert_eq!(login["user"], "UCC");
                assert_eq!(login["format"], "native_batch");
                let ack = json!({"message_code":1117,"exchanges":{"nse_fo":{"divider":100}}});
                socket.send(Message::Text(ack.to_string())).await.unwrap();
                let subscription = socket.next().await.unwrap().unwrap().into_text().unwrap();
                let subscription: Value = serde_json::from_str(&subscription).unwrap();
                assert_eq!(subscription["event"], "subscribeScrips");
                assert_eq!(subscription["inputtoken"], "nse_fo|123");
                socket
                    .send(Message::Binary(touch_line(Utc::now().timestamp())))
                    .await
                    .unwrap();
                socket.close(None).await.unwrap();
            }
        });
        timeout(Duration::from_secs(5), async {
            for _ in 0..2 {
                let socket = connect(&url).await.unwrap();
                assert!(run_connected(&client, &session, socket).await.is_err());
                assert_eq!(feed.quote("nse_fo", "123", 30).await.unwrap().price, 125.0);
                feed.disconnect().await;
                assert!(feed.quote("nse_fo", "123", 30).await.is_none());
            }
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}
