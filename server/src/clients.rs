use crate::{AppState, Member, auth::role, schedule::now_ms};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use std::net::SocketAddr;

const SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "Client",
        &[
            ("name", "Name"),
            ("role", "Role"),
            ("view", "View"),
            ("color", "Name color"),
            ("client_id", "Browser ID"),
            ("connection_id", "Connection ID"),
        ],
    ),
    (
        "Connection",
        &[
            ("peer", "Socket peer"),
            ("connected_at", "Connected at"),
            ("last_sync_at", "Last sync"),
            ("last_pong_at", "Last heartbeat"),
            ("socket_rtt", "WebSocket RTT (ms)"),
            ("clock_sync", "Clock sync"),
            ("compact_seeks", "Compact seeks"),
            ("revision", "Room revision seen"),
            ("network", "Effective network type"),
            ("downlink", "Estimated downlink (Mbps)"),
            ("network_rtt", "Estimated network RTT (ms)"),
            ("save_data", "Data saver"),
        ],
    ),
    (
        "Browser and device",
        &[
            ("user_agent", "User agent"),
            ("platform", "Platform"),
            ("languages", "Browser languages"),
            ("accept_language", "HTTP languages"),
            ("timezone", "Time zone"),
            ("cpu", "Logical processors"),
            ("memory", "Approx. memory (GiB)"),
            ("touch", "Touch points"),
            ("screen", "Screen (CSS px)"),
            ("viewport", "Viewport (CSS px)"),
            ("pixel_ratio", "Pixel ratio"),
            ("visibility", "Page visibility"),
            ("online", "Browser online"),
        ],
    ),
    (
        "Playback",
        &[
            ("media", "Media seen"),
            ("player", "Player state"),
            ("position", "Position (s)"),
            ("duration", "Duration (s)"),
            ("buffer", "Buffered ahead (s)"),
            ("rate", "Playback rate"),
            ("resolution", "Video resolution"),
            ("volume", "Volume (%)"),
            ("muted", "Muted"),
            ("ready", "Media readiness"),
            ("media_network", "Media network state"),
            ("media_error", "Media error code"),
        ],
    ),
];

// Only browser-reported fields from these lists are stored. Connection metadata is server-owned.
const PROFILE: &[&str] = &[
    "view",
    "platform",
    "languages",
    "timezone",
    "cpu",
    "memory",
    "touch",
    "screen",
    "pixel_ratio",
];
const STATUS: &[&str] = &[
    "viewport",
    "visibility",
    "online",
    "network",
    "downlink",
    "network_rtt",
    "save_data",
    "player",
    "media",
    "position",
    "duration",
    "buffer",
    "rate",
    "resolution",
    "volume",
    "muted",
    "ready",
    "media_network",
    "media_error",
];

fn report(value: &Value, fields: &[&str]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|&key| {
            let value = match &value[key] {
                Value::String(text) => {
                    Value::String(text.chars().filter(|c| !c.is_control()).take(240).collect())
                }
                Value::Bool(_) | Value::Number(_) => value[key].clone(),
                _ => return None,
            };
            Some((key.to_owned(), value))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct ClientDiagnostics {
    connected_at: i64,
    peer: Option<SocketAddr>,
    user_agent: String,
    accept_language: String,
    clock_sync: bool,
    last_sync_at: Option<i64>,
    last_pong_at: Option<i64>,
    socket_rtt: Option<f64>,
    revision: Option<u64>,
    profile: Map<String, Value>,
    status: Map<String, Value>,
}

impl ClientDiagnostics {
    pub(crate) fn new(headers: &HeaderMap, peer: SocketAddr) -> Self {
        let header_text = |name| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect()
        };
        Self {
            peer: Some(peer),
            user_agent: header_text(header::USER_AGENT),
            accept_language: header_text(header::ACCEPT_LANGUAGE),
            ..Self::default()
        }
    }

    pub(crate) fn joined(&mut self, clock_sync: bool, profile: &Value) {
        self.connected_at = now_ms();
        self.clock_sync = clock_sync;
        self.profile = report(profile, PROFILE);
    }

    pub(crate) fn sync(&mut self, revision: Option<u64>, status: &Value) {
        self.last_sync_at = Some(now_ms());
        self.revision = revision;
        self.status = report(status, STATUS);
    }

    pub(crate) fn pong(&mut self, rtt: Option<f64>) {
        self.last_pong_at = Some(now_ms());
        self.socket_rtt = rtt;
    }
}

fn row(id: u64, member: &Member) -> Value {
    let details = &member.diagnostics;
    let mut values = json!({
        "connection_id": id,
        "client_id": member.client_id,
        "name": member.name,
        "role": if member.host { "Host" } else { "Viewer" },
        "color": member.color,
        "clock_sync": details.clock_sync,
        "compact_seeks": member.compact_seeks,
        "connected_at": details.connected_at,
        "last_sync_at": details.last_sync_at,
        "last_pong_at": details.last_pong_at,
        "revision": details.revision,
        "socket_rtt": details.socket_rtt,
        "peer": details.peer.map(|peer| peer.to_string()),
        "user_agent": details.user_agent,
        "accept_language": details.accept_language,
    });
    if let Some(values) = values.as_object_mut() {
        values.extend(details.profile.clone());
        values.extend(details.status.clone());
    }
    values
}

pub(crate) async fn connected_clients(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let cache = [(header::CACHE_CONTROL, "private, no-store")];
    if role(&headers, &s) != Some(true) {
        return (StatusCode::FORBIDDEN, cache).into_response();
    }
    let mut rows = {
        let room = s.room.lock().await;
        room.members
            .iter()
            .map(|(&id, member)| (id, row(id, member)))
            .collect::<Vec<_>>()
    };
    rows.sort_unstable_by_key(|(id, _)| *id);
    let rows = rows
        .into_iter()
        .map(|(_, fields)| fields)
        .collect::<Vec<_>>();
    let sections = SECTIONS.iter().map(|(title, columns)| {
        json!({"title":title, "columns":columns.iter().map(|(key, label)| json!({"key":key, "label":label})).collect::<Vec<_>>()})
    }).collect::<Vec<_>>();
    (
        cache,
        axum::Json(json!({"sections":sections,"clients":rows})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_cannot_override_server_owned_fields() {
        let fields = report(
            &json!({"name":"Forged","connection_id":9,"peer":"fake","player":"Paused","position":3.5,"media":{"invalid":true}}),
            STATUS,
        );
        assert_eq!(
            fields,
            json!({"player":"Paused","position":3.5})
                .as_object()
                .unwrap()
                .clone()
        );
    }
}
