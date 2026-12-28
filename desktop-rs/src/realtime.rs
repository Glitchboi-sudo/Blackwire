//! Clientes de tiempo real: WebSocket /ws y SSE /api/console/stream.
//! Ambos son tareas permanentes con reconexión (backoff fijo, como el frontend web).

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::time::{Instant, sleep, sleep_until};

use crate::api::ApiClient;
use crate::bridge::{EventSink, UiEvent};
use crate::models::{LogEntry, WsMessage};

const RECONNECT_DELAY: Duration = Duration::from_millis(1500);
/// Ping periódico; sin tráfico (ni pong) en PING + PONG_GRACE la conexión está
/// muerta aunque el socket siga abierto.
const PING_EVERY: Duration = Duration::from_secs(20);
const PONG_GRACE: Duration = Duration::from_secs(10);

pub fn spawn_ws_task(api: ApiClient, sink: EventSink) {
    tokio::spawn(async move {
        loop {
            match run_ws(&api, &sink).await {
                Ok(()) => sink.send(UiEvent::SidecarLog("WS /ws cerrado, reconectando...".into())),
                Err(e) => sink.send(UiEvent::SidecarLog(format!("WS /ws error: {e}"))),
            }
            sink.send(UiEvent::WsConnected(false));
            sleep(RECONNECT_DELAY).await;
        }
    });
}

async fn run_ws(api: &ApiClient, sink: &EventSink) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::Message;

    let (stream, _) = tokio_tungstenite::connect_async(api.ws_request()?).await?;
    sink.send(UiEvent::WsConnected(true));
    let (mut write, mut read) = stream.split();
    let mut next_ping = Instant::now() + PING_EVERY;
    let mut last_seen = Instant::now();

    loop {
        tokio::select! {
            msg = read.next() => {
                last_seen = Instant::now();
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Some(parsed) = WsMessage::parse(&text) {
                            sink.send(UiEvent::Ws(parsed));
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e.into()),
                }
            }
            () = sleep_until(next_ping) => {
                if last_seen.elapsed() > PING_EVERY + PONG_GRACE {
                    anyhow::bail!("sin respuesta al ping");
                }
                write.send(Message::Ping(Default::default())).await?;
                next_ping = Instant::now() + PING_EVERY;
            }
        }
    }
}

pub fn spawn_sse_task(api: ApiClient, sink: EventSink) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = run_sse(&api, &sink).await {
                sink.send(UiEvent::SidecarLog(format!("SSE console error: {e}")));
            }
            sink.send(UiEvent::SseConnected(false));
            sleep(RECONNECT_DELAY).await;
        }
    });
}

/// Poll permanente de /api/proxy/status: 500 ms hasta que el backend responde
/// (BackendReady), luego cada 2 s.
pub fn spawn_status_poll(api: ApiClient, sink: EventSink) {
    tokio::spawn(async move {
        let mut ready = false;
        loop {
            let res = api
                .get::<crate::models::ProxyStatus>("/api/proxy/status")
                .await
                .map_err(|e| e.to_string());
            if res.is_ok() && !ready {
                ready = true;
                sink.send(UiEvent::BackendReady);
            }
            sink.send(UiEvent::ProxyStatus(res));
            sleep(if ready {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(500)
            })
            .await;
        }
    });
}

async fn run_sse(api: &ApiClient, sink: &EventSink) -> anyhow::Result<()> {
    let resp = api
        .raw()
        .get(format!("{}/api/console/stream", api.base()))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }

    sink.send(UiEvent::SseConnected(true));
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        // Se acumulan bytes: un carácter UTF-8 puede venir partido en dos chunks.
        buf.extend_from_slice(&chunk?);
        // Eventos SSE separados por línea en blanco; solo nos interesan las
        // líneas "data: {...}" (los ": keepalive" se ignoran).
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw);
            if let Some(payload) = line.trim_end().strip_prefix("data: ") {
                if let Ok(entry) = serde_json::from_str::<LogEntry>(payload) {
                    sink.send(UiEvent::ConsoleLog(entry));
                }
            }
        }
    }
    anyhow::bail!("stream cerrado")
}
