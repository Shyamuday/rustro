use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Mutex, Notify};
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info};

use super::{
    authentication_message, connect, flush_pong, order_url, receive, send, token_expired,
    websocket_error, Socket, HEARTBEAT, IDLE_LIMIT, IO_TIMEOUT, SESSION_CHECK,
};
use crate::broker::kotak::{parse_order_row, BrokerOrder, KotakClient, Session};
use crate::Result;

const MAX_TERMINAL_ORDERS: usize = 1024;
const ORDER_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(in crate::broker::kotak) struct OrderFeed {
    terminal: Mutex<HashMap<String, (Instant, BrokerOrder)>>,
    connected: AtomicBool,
    pub(in crate::broker::kotak) changed: Notify,
}

impl OrderFeed {
    pub(in crate::broker::kotak) fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub(in crate::broker::kotak) async fn completed(&self, id: &str) -> Option<BrokerOrder> {
        let cache = self.terminal.lock().await;
        let (received, order) = cache.get(id)?;
        (received.elapsed() <= ORDER_CACHE_TTL).then(|| order.clone())
    }

    pub(super) async fn disconnect(&self) {
        self.connected.store(false, Ordering::Release);
        self.terminal.lock().await.clear();
        self.changed.notify_one();
    }

    async fn accept(&self, event: &Value) {
        match event["type"].as_str() {
            Some("order") if event["data"].is_object() => {
                if let Ok(order) = parse_order_row(&event["data"]) {
                    if order.terminal {
                        let mut cache = self.terminal.lock().await;
                        if cache.len() >= MAX_TERMINAL_ORDERS && !cache.contains_key(&order.id) {
                            let oldest = cache
                                .iter()
                                .min_by_key(|(_, (received, _))| *received)
                                .map(|(id, _)| id.clone());
                            if let Some(id) = oldest {
                                cache.remove(&id);
                            }
                        }
                        cache.insert(order.id.clone(), (Instant::now(), order));
                    }
                }
                self.changed.notify_one();
            }
            Some("position") if event["data"].is_object() => {
                // Position frames may omit the trading symbol or carry units for only today's
                // fills. Wake reconciliation and retain the complete REST position check.
                debug!("Kotak position update received");
                self.changed.notify_one();
            }
            _ => {}
        }
    }
}

pub(super) async fn run(client: &KotakClient, session: &Session) -> Result<()> {
    let socket = connect(&order_url(session)?).await?;
    run_connected(client, session, socket).await
}

async fn run_connected(client: &KotakClient, session: &Session, mut socket: Socket) -> Result<()> {
    let auth = format!(
        "{{type:cn,Authorization:{},Sid:{},src:WEB}}",
        session.auth, session.sid
    );
    send(&mut socket, Message::Text(auth)).await?;
    timeout(IO_TIMEOUT, authenticate(&mut socket))
        .await
        .map_err(|_| websocket_error("Kotak order feed authentication timed out"))??;
    info!("Kotak orders and positions WebSocket connected");
    client
        .streams
        .orders
        .connected
        .store(true, Ordering::Release);
    client.streams.orders.changed.notify_one();
    stream(client, session, &mut socket).await
}

async fn authenticate(socket: &mut Socket) -> Result<()> {
    loop {
        match authentication_message(socket).await? {
            Message::Text(text) => {
                let Ok(event) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(accepted) = auth_ack(&event) {
                    return if accepted {
                        Ok(())
                    } else {
                        Err(token_expired())
                    };
                }
            }
            Message::Ping(_) => flush_pong(socket).await?,
            _ => {}
        }
    }
}

fn auth_ack(event: &Value) -> Option<bool> {
    (event["type"].as_str() == Some("cn") || event["task"].as_str() == Some("cn")).then(|| {
        event["ak"]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case("ok"))
    })
}

async fn stream(client: &KotakClient, session: &Session, socket: &mut Socket) -> Result<()> {
    let mut last_seen = Instant::now();
    let mut last_session_check = last_seen;
    let mut heartbeat = tokio::time::interval_at(last_seen + HEARTBEAT, HEARTBEAT);
    loop {
        tokio::select! {
            frame = receive(socket) => {
                last_seen = Instant::now();
                match frame? {
                    Message::Text(text) => {
                        if let Ok(event) = serde_json::from_str::<Value>(&text) {
                            if auth_ack(&event) == Some(false) {
                                return Err(token_expired());
                            }
                            client.streams.orders.accept(&event).await;
                        }
                    }
                    Message::Ping(_) => flush_pong(socket).await?,
                    _ => {}
                }
            }
            _ = heartbeat.tick() => {
                if last_seen.elapsed() >= IDLE_LIMIT {
                    return Err(websocket_error("Kotak order feed heartbeat was missed"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::kotak::stream::tests::client_and_session;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn authenticates_and_exposes_only_terminal_fills_for_reconciliation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = reqwest::Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
        let (client, session) = client_and_session();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            let handshake = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                handshake,
                "{type:cn,Authorization:trade-auth,Sid:trade-sid,src:WEB}"
            );
            for event in [
                json!({"type":"cn","ak":"ok"}),
                json!({"type":"order","data":{"nOrdNo":"21","ordSt":"open","fldQty":0,"avgPrc":"0"}}),
                json!({"type":"order","data":{"nOrdNo":"22","ordSt":"cancelled","fldQty":25,"avgPrc":"125.0"}}),
                json!({"type":"position","data":{"sym":"RELIANCE","flBuyQty":"25"}}),
            ] {
                socket.send(Message::Text(event.to_string())).await.unwrap();
            }
            socket.close(None).await.unwrap();
        });
        timeout(Duration::from_secs(5), async {
            let socket = connect(&url).await.unwrap();
            assert!(run_connected(&client, &session, socket).await.is_err());
            assert!(client.streams.orders.completed("21").await.is_none());
            let fill = client
                .find_order(Some("22"), "unused")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(fill.quantity, 25);
            assert_eq!(fill.average_price, Some(125.0));
            client.streams.orders.disconnect().await;
            assert!(!client.streams.orders.connected());
            assert!(client.streams.orders.completed("22").await.is_none());
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}
