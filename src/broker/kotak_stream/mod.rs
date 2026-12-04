mod market;
mod orders;

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};
use tracing::warn;

use crate::{Result, TradingError};

use super::{KotakClient, Session};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(15);
const IDLE_LIMIT: Duration = Duration::from_secs(45);
const SESSION_CHECK: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Streams {
    pub(super) market: market::MarketFeed,
    pub(super) orders: orders::OrderFeed,
}

impl Streams {
    pub(super) async fn clear(&self) {
        self.market.disconnect().await;
        self.orders.disconnect().await;
    }
}

pub(crate) struct StreamTasks(Vec<JoinHandle<()>>);

impl StreamTasks {
    pub(super) async fn stop(mut self) {
        for task in &self.0 {
            task.abort();
        }
        for task in self.0.drain(..) {
            let _ = task.await;
        }
    }
}

impl Drop for StreamTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

#[derive(Clone, Copy)]
enum Feed {
    Market,
    Orders,
}

impl Feed {
    fn name(self) -> &'static str {
        match self {
            Self::Market => "market data",
            Self::Orders => "orders and positions",
        }
    }
}

pub(super) fn start(client: &Arc<KotakClient>, live: bool) -> StreamTasks {
    let mut tasks = vec![tokio::spawn(supervise(Arc::clone(client), Feed::Market))];
    if live {
        tasks.push(tokio::spawn(supervise(Arc::clone(client), Feed::Orders)));
    }
    StreamTasks(tasks)
}

async fn supervise(client: Arc<KotakClient>, feed: Feed) {
    let mut delay = Duration::from_secs(1);
    loop {
        let started = Instant::now();
        let result = async {
            let session = client.session().await?;
            let result = match feed {
                Feed::Market => market::run(&client, &session).await,
                Feed::Orders => orders::run(&client, &session).await,
            };
            if matches!(result, Err(TradingError::TokenExpired(_))) {
                client.invalidate(&session).await;
            }
            result
        }
        .await;
        match feed {
            Feed::Market => client.streams.market.disconnect().await,
            Feed::Orders => client.streams.orders.disconnect().await,
        }
        if let Err(error) = &result {
            warn!(
                feed = feed.name(),
                "Kotak WebSocket unavailable; REST remains active: {error}"
            );
        }
        if started.elapsed() >= IDLE_LIMIT || result.is_ok() {
            delay = Duration::from_secs(1);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

fn websocket_url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).map_err(|_| websocket_error("Invalid Kotak stream URL"))?;
    if url.scheme() == "wss" {
        url.set_scheme("https")
            .map_err(|_| websocket_error("Invalid Kotak stream URL"))?;
    }
    let mut url = super::trusted_url(url.as_str())?;
    if url.fragment().is_some() {
        return Err(websocket_error("Invalid Kotak stream URL fragment"));
    }
    url.set_scheme("wss")
        .map_err(|_| websocket_error("Invalid Kotak stream URL"))?;
    Ok(url)
}

fn market_url(session: &Session) -> Result<Url> {
    let raw = session
        .feed_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .unwrap_or("wss://sfeed.kotaksecurities.com/wsfeed");
    websocket_url(raw)
}

fn order_url(session: &Session) -> Result<Url> {
    let address = session
        .order_feed_url
        .as_deref()
        .filter(|url| !url.is_empty());
    let mut url = websocket_url(address.unwrap_or(session.base.as_str()))?;
    if address.is_none() || url.path() == "/" {
        url.set_path("/realtime");
    }
    Ok(url)
}

async fn connect(url: &Url) -> Result<Socket> {
    let config = WebSocketConfig {
        max_message_size: Some(2 * 1024 * 1024),
        max_frame_size: Some(1024 * 1024),
        ..WebSocketConfig::default()
    };
    let (socket, _) = timeout(
        IO_TIMEOUT,
        connect_async_with_config(url.as_str(), Some(config), false),
    )
    .await
    .map_err(|_| websocket_error("Kotak WebSocket connection timed out"))?
    .map_err(|_| websocket_error("Kotak WebSocket handshake failed"))?;
    Ok(socket)
}

async fn send(socket: &mut Socket, message: Message) -> Result<()> {
    timeout(IO_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| websocket_error("Kotak WebSocket write timed out"))?
        .map_err(|_| websocket_error("Kotak WebSocket write failed"))
}

async fn receive(socket: &mut Socket) -> Result<Message> {
    match socket.next().await {
        Some(Ok(Message::Close(_))) | None => Err(websocket_error("Kotak WebSocket closed")),
        Some(Ok(message)) => Ok(message),
        Some(Err(_)) => Err(websocket_error("Kotak WebSocket read failed")),
    }
}

async fn authentication_message(socket: &mut Socket) -> Result<Message> {
    timeout(IO_TIMEOUT, receive(socket))
        .await
        .map_err(|_| websocket_error("Kotak WebSocket authentication timed out"))?
}

async fn flush_pong(socket: &mut Socket) -> Result<()> {
    timeout(IO_TIMEOUT, socket.flush())
        .await
        .map_err(|_| websocket_error("Kotak WebSocket heartbeat timed out"))?
        .map_err(|_| websocket_error("Kotak WebSocket heartbeat failed"))
}

fn websocket_error(message: &str) -> TradingError {
    TradingError::WebSocketError(message.into())
}

fn token_expired() -> TradingError {
    TradingError::TokenExpired("Kotak WebSocket session was rejected".into())
}

#[cfg(test)]
mod tests {
    use super::super::{Credentials, SessionCache};
    use super::*;
    use crate::utils::RateLimiter;
    use chrono_tz::Asia::Kolkata;
    use tokio::sync::Mutex;

    pub(super) fn client_and_session() -> (KotakClient, Session) {
        let client = KotakClient {
            credentials: Credentials {
                access_token: "fake".into(),
                mobile: "+910000000000".into(),
                ucc: "UCC".into(),
                mpin: "012345".into(),
                secret: Vec::new(),
            },
            http: reqwest::Client::new(),
            session: Mutex::new(SessionCache::default()),
            market_limit: RateLimiter::new(1),
            history_limit: RateLimiter::new(1),
            order_limit: RateLimiter::new(1),
            streams: Streams::default(),
        };
        let session = Session {
            auth: "trade-auth".into(),
            sid: "trade-sid".into(),
            base: Url::parse("https://neo-gw.kotaksecurities.com/api-prefix").unwrap(),
            feed_url: Some("https://sfeed.kotaksecurities.com/apifeed".into()),
            order_feed_url: Some("wss://neo-gw.kotaksecurities.com/realtime".into()),
            day: chrono::Utc::now().with_timezone(&Kolkata).date_naive(),
        };
        (client, session)
    }

    #[test]
    fn account_endpoints_only_allow_secure_kotak_hosts() {
        let (_, mut session) = client_and_session();
        assert_eq!(
            market_url(&session).unwrap().as_str(),
            "wss://sfeed.kotaksecurities.com/apifeed"
        );
        assert_eq!(order_url(&session).unwrap().path(), "/realtime");
        session.order_feed_url = None;
        assert_eq!(order_url(&session).unwrap().path(), "/realtime");
        assert!(websocket_url("ws://sfeed.kotaksecurities.com/wsfeed").is_err());
        assert!(websocket_url("wss://kotaksecurities.com.evil.test/wsfeed").is_err());
    }
}
