mod auth;
mod chat;
mod client_addr;
mod clients;
mod emotes;
mod identity;
mod invites;
mod login_limit;
mod media;
mod passkey;
mod playback;
mod schedule;
mod sessions;
mod socket;
mod uploads;

use crate::auth::{
    guest_join, invite, login, logout, origin_ok, role, update_host_username, whoami,
};
use crate::chat::{MovieChat, chat_history, initialize_chat, read_chat};
use crate::client_addr::ClientAddresses;
use crate::clients::{ClientDiagnostics, connected_clients};
use crate::login_limit::LoginLimiter;
use crate::media::{
    add_playlist, delete_media, library_entries, list_media, media, movie_metadata_list,
    movie_metadata_save, upload, web_video_delete, web_video_save,
};
use crate::passkey::Passkeys;
use crate::playback::{Playback, SavedPlayback};
use crate::schedule::{Plan, now_ms, read_queue_durations};
use crate::sessions::HostSessions;
use crate::socket::ws_route;
use axum::extract::ws::Utf8Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CACHE_CONTROL};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::serve::ListenerExt;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify, Semaphore, mpsc};
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
struct AppState {
    root: PathBuf,
    host_sessions: Arc<HostSessions>,
    guest_token: Arc<str>,
    host_username: Arc<str>,
    host_password_salt: Arc<[u8]>,
    host_password_hash: [u8; 32],
    viewer_cookie_key: [u8; 32],
    client_addresses: Arc<ClientAddresses>,
    login_limiter: Arc<LoginLimiter>,
    passkeys: Arc<Passkeys>,
    host_login_gate: Arc<Semaphore>,
    viewer_login_gate: Arc<Semaphore>,
    room: Arc<Mutex<Room>>,
    // Keep the writer open and serialize chat with moderation through publication.
    chat_lock: Arc<Mutex<Option<rusqlite::Connection>>>,
    media_lock: Arc<Mutex<()>>,
    upload_lock: Arc<Mutex<()>>,
    resumable_upload_lock: Arc<Mutex<()>>,
    metadata_lock: Arc<Mutex<()>>,
    dailymotion_player: Arc<str>,
}
struct Member {
    diagnostics: ClientDiagnostics,
    compact_seeks: bool,
    wants_library: bool,
    tx: mpsc::Sender<Utf8Bytes>,
    chat_overflow: Arc<Notify>,
    client_id: String,
    name: String,
    host: bool,
    viewer: Option<String>,
    moderation: Option<String>,
    color: String,
}

impl Member {
    fn send_chat(&self, frame: Utf8Bytes) {
        if self.tx.try_send(frame).is_err() {
            self.chat_overflow.notify_one();
        }
    }
}
#[derive(Clone, Copy)]
enum RoomChange {
    Full,
    Seek,
}

struct Room {
    playback: Playback,
    playback_changed: Arc<Notify>,
    revision: u64,
    history: Vec<Value>,
    next_id: u64,
    members: HashMap<u64, Member>,
}
fn monotonic_ms(now: Instant) -> f64 {
    static ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);
    now.saturating_duration_since(*ORIGIN).as_secs_f64() * 1000.0
}

impl Room {
    fn snapshot(&self) -> Value {
        self.state(RoomChange::Full)
    }

    fn state(&self, change: RoomChange) -> Value {
        let playback = &self.playback;
        let now = Instant::now();
        let position = playback.position_at(now);
        let mut state = json!({"type":"state", "playing":playback.playing, "stopped":playback.stopped,
            "position":position, "revision":self.revision, "server_time":monotonic_ms(now),
            "position_revision":playback.position_revision, "media_id":playback.media_id,
            "break_remaining_ms":playback.plan.break_until_ms.map(|t| (t-now_ms()).max(0)),
            "current":playback.current(), "current_index":playback.current_index});
        if matches!(change, RoomChange::Seek)
            && !playback.plan.enabled
            && self.members.values().all(|member| member.compact_seeks)
        {
            state["partial"] = true.into();
            return state;
        }
        state["queue"] = json!(playback.queue);
        // Hide finished or canceled timed lineups from the public schedule.
        let show_timeline =
            !playback.plan.preview && (playback.plan.enabled || playback.plan.start_ms.is_none());
        state["schedule"] = json!({
                "start_ms":playback.plan.start_ms,
                "enabled":playback.plan.enabled,
                "started":playback.plan.started,
                "pending_index":playback.plan.pending_index,
                "night_id":playback.plan.night_id, "name":playback.plan.night_name,
                "active_night":playback.has_active_night(),
                "queue":playback.queue,
                "nights":playback.nights.iter().map(schedule::PlannedNight::snapshot).collect::<Vec<_>>(),
                "breaks_after":playback.plan.breaks_after,
                "break_remaining_seconds":playback.plan.break_until_ms.map(|t| (t-now_ms()).max(0) / 1000),
                "timeline":if show_timeline {
                    playback.plan.timeline(&playback.queue, &playback.durations_ms, playback.current_index, playback.playing, position)
                } else { Vec::new() }
        });
        state
    }
    fn broadcast(&self, value: &Value) {
        let wire: Utf8Bytes = value.to_string().into();
        let library = value["type"] == "library";
        for m in self
            .members
            .values()
            .filter(|member| !library || member.wants_library)
        {
            let _ = m.tx.try_send(wire.clone());
        }
    }
    fn presence(&self) -> Value {
        // Multiple browser windows with the same client ID count as one viewer.
        let mut by_client: HashMap<String, (String, bool, String)> = HashMap::new();
        for member in self.members.values() {
            let entry = by_client
                .entry(member.client_id.clone())
                .or_insert_with(|| (member.name.clone(), member.host, member.color.clone()));
            if member.host {
                *entry = (member.name.clone(), true, member.color.clone());
            }
        }
        let mut people: Vec<(String, bool, String)> = by_client.into_values().collect();
        people.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
        });
        let count = people.len();
        let users = people
            .into_iter()
            .map(|(name, host, color)| json!({"name":name,"host":host,"color":color}))
            .collect::<Vec<_>>();
        json!({"type":"presence", "count":count, "users":users})
    }
    fn last_chat_id(&self) -> i64 {
        self.history
            .last()
            .and_then(|line| line["id"].as_i64())
            .unwrap_or(0)
    }

    fn publish_chat(&mut self, line: Value) {
        self.publish_chat_with_receipt(line, None);
    }

    fn publish_chat_with_receipt(&mut self, line: Value, receipt: Option<(u64, u32)>) {
        if line["id"]
            .as_i64()
            .is_some_and(|id| id > self.last_chat_id())
        {
            let wire: Utf8Bytes = line.to_string().into();
            for (&id, member) in &self.members {
                if let Some((sender, request_id)) = receipt
                    && id == sender
                {
                    let mut echo = line.clone();
                    echo["request_id"] = request_id.into();
                    member.send_chat(echo.to_string().into());
                } else {
                    member.send_chat(wire.clone());
                }
            }
            self.history.push(line);
            if self.history.len() > 100 {
                self.history.remove(0);
            }
        } else if let Some((sender, request_id)) = receipt
            && let Some(member) = self.members.get(&sender)
        {
            // A movie transition can publish the saved row while its sender waits for the room.
            member.send_chat(
                json!({"type":"chat_receipt", "request_id":request_id})
                    .to_string()
                    .into(),
            );
        }
    }

    fn deliver_movie_chat(&mut self, root: &FsPath) -> rusqlite::Result<()> {
        for line in self
            .playback
            .movie_chat
            .deliver(root, self.last_chat_id())?
        {
            self.publish_chat(line);
        }
        Ok(())
    }

    fn save_playback(&self, next: &mut Playback, root: &FsPath) -> std::io::Result<()> {
        next.update_movie_chat(self.playback.media_id, root)?;
        next.persist(root)
    }

    fn apply_saved(&mut self, next: Playback, root: &FsPath, change: RoomChange) {
        self.playback = next;
        self.revision += 1;
        self.playback_changed.notify_one();
        self.broadcast(&self.state(change));
        if let Err(error) = self.deliver_movie_chat(root) {
            eprintln!("Could not deliver movie chat: {error}");
        }
    }

    fn commit(
        &mut self,
        mut next: Playback,
        root: &FsPath,
        change: RoomChange,
    ) -> std::io::Result<()> {
        self.save_playback(&mut next, root)?;
        self.apply_saved(next, root, change);
        Ok(())
    }
}

const DEFAULT_ROOM_NAME: &str = "Rudelguck";

fn current_room_name(root: &FsPath) -> String {
    let raw = std::fs::read_to_string(root.join("config/room-name.txt")).unwrap_or_default();
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        DEFAULT_ROOM_NAME.to_string()
    } else {
        name.to_owned()
    }
}
#[derive(Deserialize)]
struct RoomNameUpdate {
    name: String,
}
async fn get_room_name(State(s): State<AppState>) -> Response {
    Json(json!({"name":current_room_name(&s.root)})).into_response()
}
async fn update_room_name(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<RoomNameUpdate>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return (StatusCode::BAD_REQUEST, "Room name must be 1-64 characters").into_response();
    }
    let final_path = s.root.join("config/room-name.txt");
    let temp_path = s.root.join("config/room-name.txt.tmp");
    let room = s.room.lock().await;
    if let Err(error) = std::fs::write(&temp_path, format!("{name}\n")) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = std::fs::rename(&temp_path, &final_path) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    room.broadcast(&json!({"type":"room_settings", "name":name}));
    Json(json!({"name":name})).into_response()
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        env::var("RUDELGUCK_ROOT").unwrap_or(env::current_dir()?.to_string_lossy().into_owned()),
    );
    let host_sessions = Arc::new(HostSessions::load(&root)?);
    let guest_token: Arc<str> = env::var("RUDELGUCK_GUEST_TOKEN")
        .expect("RUDELGUCK_GUEST_TOKEN missing")
        .into();
    let host_username: Arc<str> = env::var("RUDELGUCK_HOST_USERNAME")?.into();
    let host_password_salt: Arc<[u8]> =
        hex::decode(env::var("RUDELGUCK_HOST_PASSWORD_SALT")?)?.into();
    let host_password_hash: [u8; 32] = hex::decode(env::var("RUDELGUCK_HOST_PASSWORD_HASH")?)?
        .try_into()
        .map_err(|_| "Invalid host password hash length")?;
    let dailymotion_player: Arc<str> = env::var("RUDELGUCK_DAILYMOTION_PLAYER_ID")
        .unwrap_or_default()
        .trim()
        .into();
    if !dailymotion_player.is_empty()
        && (!dailymotion_player
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
            || dailymotion_player.len() > 32)
    {
        return Err("Invalid RUDELGUCK_DAILYMOTION_PLAYER_ID".into());
    }
    if guest_token.len() < 32
        || !guest_token.bytes().all(
            |byte| matches!(byte, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e),
        )
    {
        return Err("Invalid guest token".into());
    }
    std::fs::create_dir_all(root.join("config"))?;
    initialize_chat(&root)?;
    identity::initialize(&root)?;
    let viewer_cookie_key = identity::load_cookie_key(&root)?;
    let history = read_chat(&root, i64::MAX, 100)?;
    let saved = SavedPlayback::load(&root)?;
    let queue = saved.queue;
    let current_index = saved
        .current_index
        .filter(|&index| index < queue.len())
        .or_else(|| {
            saved
                .current
                .as_ref()
                .and_then(|name| queue.iter().position(|item| item == name))
        })
        .or_else(|| (saved.plan.is_none() && !queue.is_empty()).then_some(0));
    let mut plan = match saved.plan {
        Some(plan) => plan,
        None => Plan::load(&root, queue.len())?,
    };
    plan.normalize(queue.len());
    let (playing, stopped, position) = if let Some(clock) = saved.clock {
        (
            clock.playing && current_index.is_some(),
            clock.stopped,
            clock.restored_position(now_ms()),
        )
    } else {
        let playing = plan.enabled && plan.started && !plan.paused && plan.break_until_ms.is_none();
        let position = if playing {
            plan.current_started_ms
                .map(|start| now_ms().saturating_sub(start).max(0) as f64 / 1000.0)
                .unwrap_or(0.0)
        } else if plan.enabled && plan.started {
            plan.paused_position.max(0.0)
        } else {
            0.0
        };
        (playing, false, position)
    };
    let movie_chat = saved.movie_chat.unwrap_or_else(|| {
        let active = playing
            || (!stopped && plan.break_until_ms.is_none() && (plan.started || position > 0.0));
        let file = current_index.filter(|_| active).map(|i| queue[i].as_str());
        MovieChat::from_legacy(&root, file)
    });
    let mut playback = Playback {
        playing,
        stopped,
        position,
        changed: Instant::now(),
        queue,
        plan,
        nights: saved.nights,
        durations_ms: saved.durations_ms,
        position_revision: 0,
        media_id: 0,
        current_index,
        movie_chat,
    };
    if playback.queue.is_empty() && playback.nights.iter().all(|night| night.queue.is_empty()) {
        std::fs::create_dir_all(root.join("media"))?;
    }
    let files: HashSet<_> = library_entries(&root)?.into_iter().collect();
    let restored_media_id = playback.media_id;
    let cleared_finished_movie = playback.clear_saved_finished_movie();
    for index in (0..playback.queue.len()).rev() {
        if !files.contains(&playback.queue[index]) {
            playback.remove(index);
        }
    }
    for night in &mut playback.nights {
        night.breaks_after.resize(night.queue.len(), 0);
        let mut index = 0;
        night.queue.retain(|movie| {
            let keep = files.contains(movie);
            if keep {
                index += 1;
            } else {
                night.breaks_after.remove(index);
            }
            keep
        });
    }
    playback
        .nights
        .sort_by_key(|night| (night.start_ms.is_none(), night.start_ms));
    // Keep known lengths if the probe is unavailable, including ends reported by a browser.
    playback
        .durations_ms
        .retain(|name, ms| files.contains(name) && (1..=172_800_000).contains(ms));
    playback
        .durations_ms
        .extend(read_queue_durations(&root, &playback.queue).await);
    let migrated = playback.migrate_legacy_lineup();
    if playback.update_movie_chat(restored_media_id, &root)? || migrated || cleared_finished_movie {
        playback.persist(&root)?;
    }
    let playback_changed = Arc::new(Notify::new());
    let mut room = Room {
        playback,
        playback_changed: playback_changed.clone(),
        revision: 0,
        history,
        next_id: 0,
        members: HashMap::new(),
    };
    room.deliver_movie_chat(&root)?;
    let client_addresses = Arc::new(ClientAddresses::from_env()?);
    let passkeys = Arc::new(Passkeys::from_env(&root)?);
    let s = AppState {
        root: root.clone(),
        host_sessions,
        guest_token,
        host_username,
        host_password_salt,
        host_password_hash,
        viewer_cookie_key,
        client_addresses,
        login_limiter: Arc::new(LoginLimiter::default()),
        passkeys,
        host_login_gate: Arc::new(Semaphore::new(1)),
        viewer_login_gate: Arc::new(Semaphore::new(1)),
        room: Arc::new(Mutex::new(room)),
        chat_lock: Arc::default(),
        media_lock: Arc::new(Mutex::new(())),
        upload_lock: Arc::new(Mutex::new(())),
        resumable_upload_lock: Arc::default(),
        metadata_lock: Arc::new(Mutex::new(())),
        dailymotion_player,
    };
    // A server-owned timer runs whether or not the host browser remains connected.
    let timer_state = s.clone();
    tokio::spawn(async move {
        let mut previous_error = None;
        loop {
            let mut room = timer_state.room.lock().await;
            let chat_retry = room
                .deliver_movie_chat(&timer_state.root)
                .err()
                .map(|_| Duration::from_secs(1));
            let delay = room
                .playback
                .next_transition_in()
                .into_iter()
                .chain(chat_retry)
                .min();
            if delay != Some(Duration::ZERO) {
                drop(room);
                if let Some(delay) = delay {
                    let _ = tokio::time::timeout(delay, playback_changed.notified()).await;
                } else {
                    playback_changed.notified().await;
                }
                continue;
            }
            let mut next = room.playback.clone();
            if !next.advance() {
                continue;
            }
            match room.commit(next, &timer_state.root, RoomChange::Full) {
                Ok(()) => previous_error = None,
                Err(error) => {
                    let message = format!("Could not save scheduled playback: {error}");
                    if previous_error.as_ref() != Some(&message) {
                        eprintln!("{message}");
                        room.broadcast(&json!({"type":"error", "message":message}));
                        previous_error = Some(message);
                    }
                    drop(room);
                    let _ =
                        tokio::time::timeout(Duration::from_secs(1), playback_changed.notified())
                            .await;
                }
            }
        }
    });
    let client_dist = root.join("web/dist");
    let client = Router::new()
        .route_service("/admin", ServeFile::new(client_dist.join("index.html")))
        .route_service(
            "/night/{token}",
            ServeFile::new(client_dist.join("index.html")),
        )
        .fallback_service(ServeDir::new(client_dist))
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                response
            },
        ));
    let app = client
        .route("/api/health", get(|| async { "rudelguck-ok" }))
        .route(
            "/api/login",
            post(login).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route("/api/logout", post(logout))
        .route("/api/login/methods", get(passkey::methods))
        .route(
            "/api/login/passkey/options",
            post(passkey::login_options).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/login/passkey",
            post(passkey::login_finish).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/admin/passkeys",
            get(passkey::admin_list)
                .post(passkey::registration_finish)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/admin/passkeys/options",
            post(passkey::registration_options).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/admin/passkeys/{id}", delete(passkey::remove))
        .route(
            "/api/admin/passkey-policy",
            post(passkey::policy).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/admin/sessions/revoke-all", post(passkey::revoke_all))
        .route("/api/guest", post(guest_join))
        .route("/api/me", get(whoami))
        .route("/api/viewer/name", post(identity::reserve_name))
        .route(
            "/api/viewer/password",
            post(identity::set_password).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/api/admin/moderation",
            get(identity::moderation_list).post(identity::moderate),
        )
        .route("/api/admin/username", post(update_host_username))
        .route("/api/admin/viewer-role", post(identity::update_role))
        .route("/api/admin/clients", get(connected_clients))
        .route("/api/admin/users", get(identity::registered_users))
        .route("/api/room", get(get_room_name).post(update_room_name))
        .route("/api/chat/history", get(chat_history))
        .route("/api/emotes", get(emotes::list))
        .route(
            "/api/emotes/{code}",
            put(emotes::upload).layer(axum::extract::DefaultBodyLimit::max(emotes::MAX_BYTES)),
        )
        .route(
            "/api/emote-images/{id}",
            get(emotes::image_file).delete(emotes::remove),
        )
        .route("/api/invite", get(invite))
        .route(
            "/api/admin/movie-nights/{id}/invite",
            post(invites::create).delete(invites::revoke),
        )
        .route("/api/movie-night-invites/{token}", get(invites::details))
        .route("/api/library", get(list_media))
        .route(
            "/api/web-videos",
            post(web_video_save).delete(web_video_delete),
        )
        .route("/api/media/metadata", get(movie_metadata_list))
        .route("/api/media/metadata/{name}", post(movie_metadata_save))
        .route("/api/playlist/add", post(add_playlist))
        .route("/api/upload/{name}", put(upload))
        .route(
            "/api/uploads/{name}",
            post(uploads::begin)
                .patch(uploads::append)
                .delete(uploads::discard),
        )
        .route("/ws", get(ws_route))
        .route("/media/{name}", get(media).head(media).delete(delete_media))
        .with_state(s);
    let bind = env::var("RUDELGUCK_BIND").unwrap_or_else(|_| "127.0.0.1:3838".into());
    println!("Rudelguck listening on http://{bind}");
    let listener = tokio::net::TcpListener::bind(&bind)
        .await?
        .tap_io(|stream| {
            let _ = stream.set_nodelay(true);
        });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn scratch(label: &str) -> PathBuf {
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).unwrap();
        let root = std::env::temp_dir().join(format!("rudelguck-{label}-{}", hex::encode(nonce)));
        std::fs::create_dir_all(root.join("config")).unwrap();
        root
    }

    fn room_with_movie() -> Room {
        let playback = Playback {
            nights: Vec::new(),
            playing: false,
            stopped: false,
            position: 0.0,
            changed: Instant::now(),
            queue: vec!["first.mp4".into()],
            plan: Plan::default(),
            durations_ms: HashMap::new(),
            position_revision: 0,
            media_id: 0,
            current_index: Some(0),
            movie_chat: MovieChat::default(),
        };
        Room {
            playback,
            playback_changed: Arc::new(Notify::new()),
            revision: 0,
            history: vec![],
            next_id: 0,
            members: HashMap::new(),
        }
    }

    pub(crate) fn host_fixture(root: &FsPath) -> (AppState, HeaderMap) {
        std::fs::create_dir(root.join("media")).unwrap();
        let host_sessions = Arc::new(HostSessions::load(root).unwrap());
        let token = host_sessions.create().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            format!("rudelguck_session={token}").parse().unwrap(),
        );
        let state = AppState {
            root: root.into(),
            host_sessions,
            guest_token: "unused".into(),
            host_username: "Host".into(),
            host_password_salt: Arc::from([]),
            host_password_hash: [0; 32],
            viewer_cookie_key: [0; 32],
            client_addresses: Arc::default(),
            login_limiter: Arc::default(),
            passkeys: Arc::new(Passkeys::disabled()),
            host_login_gate: Arc::new(Semaphore::new(1)),
            viewer_login_gate: Arc::new(Semaphore::new(1)),
            room: Arc::new(Mutex::new(room_with_movie())),
            chat_lock: Arc::default(),
            media_lock: Arc::default(),
            upload_lock: Arc::default(),
            resumable_upload_lock: Arc::default(),
            metadata_lock: Arc::default(),
            dailymotion_player: Arc::from(""),
        };
        (state, headers)
    }

    #[tokio::test]
    async fn a_streaming_upload_allows_other_library_edits_and_cleans_up_on_cancel() {
        use axum::{
            body::{Body, Bytes},
            extract::Path,
        };
        let root = scratch("upload");
        let (state, headers) = host_fixture(&root);
        std::fs::write(root.join("media/spare.mp4"), b"spare").unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(futures_util::stream::once(async {
            started.send(()).unwrap();
            std::future::pending::<Result<Bytes, std::io::Error>>().await
        }));
        let task = tokio::spawn(upload(
            State(state.clone()),
            Path("new.mp4".into()),
            headers.clone(),
            body,
        ));
        ready.await.unwrap();
        assert!(!root.join("media/new.mp4").exists());
        let deleted = tokio::time::timeout(
            Duration::from_secs(2),
            delete_media(State(state), Path("spare.mp4".into()), headers),
        )
        .await
        .unwrap();
        assert_eq!(deleted.status(), StatusCode::OK);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            std::fs::read_dir(root.join("media/.incoming"))
                .unwrap()
                .count(),
            0
        );
        assert!(!root.join("media/new.mp4").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_unreadable_metadata_catalog_survives_an_edit() {
        let root = scratch("metadata");
        let (state, headers) = host_fixture(&root);
        std::fs::write(root.join("media/first.mp4"), b"first").unwrap();
        let path = root.join("config/movie-metadata.json");
        let original = b"{unfinished";
        std::fs::write(&path, original).unwrap();
        let response = movie_metadata_save(
            State(state),
            axum::extract::Path("first.mp4".into()),
            headers,
            Json(serde_json::from_value(json!({"title":"First"})).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(std::fs::read(path).unwrap(), original);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn web_videos_join_the_library_and_playlist_with_a_known_length() {
        let root = scratch("web-video");
        let (state, headers) = host_fixture(&root);
        let saved = web_video_save(
            State(state.clone()),
            headers.clone(),
            Json(
                serde_json::from_value(json!({
                    "url": "https://youtu.be/dQw4w9WgXcQ",
                    "title": "A web video",
                    "duration_seconds": 125,
                }))
                .unwrap(),
            ),
        )
        .await;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(
            crate::media::library_entries(&root).unwrap(),
            vec!["https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
        );
        assert!(
            crate::media::web_videos(&root)
                .unwrap()
                .contains(&"https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned())
        );
        {
            let mut room = state.room.lock().await;
            room.playback.queue.clear();
            room.playback.current_index = None;
        }

        let count = crate::media::append_movie(&state, "https://youtu.be/dQw4w9WgXcQ".into())
            .await
            .unwrap();
        assert_eq!(count, 1);
        {
            let room = state.room.lock().await;
            assert_eq!(
                room.playback.queue,
                vec!["https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
            );
            assert_eq!(
                room.playback
                    .durations_ms
                    .get("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                Some(&125_000)
            );
        }

        let removed = web_video_delete(
            State(state.clone()),
            headers,
            Json(
                serde_json::from_value(json!({
                    "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
                }))
                .unwrap(),
            ),
        )
        .await;
        assert_eq!(removed.status(), StatusCode::OK);
        {
            let room = state.room.lock().await;
            assert!(room.playback.queue.is_empty());
            assert!(
                !room
                    .playback
                    .durations_ms
                    .contains_key("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
            );
        }
        assert!(crate::media::web_videos(&root).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn dailymotion_is_refused_without_a_configured_player() {
        let root = scratch("web-video-dm");
        let (state, headers) = host_fixture(&root);
        let response = web_video_save(
            State(state),
            headers,
            Json(
                serde_json::from_value(json!({
                    "url": "https://www.dailymotion.com/video/x84sh87"
                }))
                .unwrap(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(crate::media::web_videos(&root).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn room_name_uses_rudelguck_by_default_and_preserves_custom_names() {
        let root = scratch("room-name");
        let path = root.join("config/room-name.txt");

        assert_eq!(current_room_name(&root), "Rudelguck");
        std::fs::write(&path, "Friday Movie Night\n").unwrap();
        assert_eq!(current_room_name(&root), "Friday Movie Night");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn seek_updates_preserve_schedules_and_legacy_clients() {
        let mut room = room_with_movie();
        let (tx, _rx) = mpsc::channel(1);
        room.members.insert(
            0,
            Member {
                diagnostics: ClientDiagnostics::default(),
                tx,
                chat_overflow: Arc::default(),
                compact_seeks: false,
                wants_library: true,
                client_id: "test".into(),
                name: "Guest".into(),
                host: false,
                viewer: None,
                moderation: None,
                color: "#abcdef".into(),
            },
        );
        assert!(room.state(RoomChange::Seek)["queue"].is_array());
        room.members.get_mut(&0).unwrap().compact_seeks = true;
        let seek = room.state(RoomChange::Seek);
        assert_eq!(seek["partial"], true);
        assert!(seek.get("queue").is_none() && seek.get("schedule").is_none());
        assert!(room.snapshot()["queue"].is_array());
        room.playback.plan.enabled = true;
        assert!(room.state(RoomChange::Seek)["schedule"]["timeline"].is_array());
    }

    #[test]
    fn finished_movie_night_disappears_from_the_schedule() {
        let mut room = room_with_movie();
        let now = now_ms();
        room.playback
            .arm(now - 10_000, HashMap::from([("first.mp4".into(), 5_000)]));
        room.playback.nights.push(schedule::PlannedNight {
            invite_token: None,
            id: "next".into(),
            name: "Next night".into(),
            start_ms: Some(now + 60_000),
            queue: vec!["next.mp4".into()],
            breaks_after: vec![0],
            durations_ms: HashMap::new(),
        });

        room.playback.advance();
        assert_eq!(
            room.snapshot()["schedule"]["timeline"][0]["name"],
            "first.mp4"
        );

        assert!(room.playback.transition_due());
        room.playback.advance();
        let snapshot = room.snapshot();
        assert_eq!(snapshot["current"], Value::Null);
        assert_eq!(snapshot["current_index"], Value::Null);
        assert_eq!(snapshot["position"], 0.0);
        assert_eq!(snapshot["schedule"]["timeline"], json!([]));
        assert_eq!(snapshot["schedule"]["nights"][0]["id"], "next");
        assert_eq!(snapshot["queue"], json!(["first.mp4"]));
    }

    fn change_playback(room: &mut Room, root: &FsPath, update: impl FnOnce(&mut Playback)) {
        let mut next = room.playback.clone();
        update(&mut next);
        room.commit(next, root, RoomChange::Full).unwrap();
    }

    #[test]
    fn movie_boundaries_keep_reactions_in_order_across_resumes_and_replays() {
        let root = scratch("movie-chat");
        initialize_chat(&root).unwrap();
        let mut room = room_with_movie();
        std::fs::write(
            root.join("config/movie-metadata.json"),
            r#"{"first.mp4":{"title":"First Cut"}}"#,
        )
        .unwrap();

        for action in ["seek", "pause", "stop"] {
            change_playback(&mut room, &root, |p| assert!(p.control(action, Some(0.0))));
        }
        assert!(room.history.is_empty());
        change_playback(&mut room, &root, |p| assert!(p.control("play", None)));
        for action in ["pause", "seek", "play", "play"] {
            change_playback(&mut room, &root, |p| assert!(p.control(action, Some(0.0))));
            if action == "seek" {
                assert!(!room.playback.migrate_legacy_lineup());
            }
        }
        assert_eq!(room.history.len(), 1);

        // A public message has committed, but its socket hasn't published it yet.
        let reaction = chat::store_chat(
            &mut chat::open_chat_db(&root).unwrap(),
            "Movie started",
            "Loved it!",
            "#abcdef",
            false,
        )
        .unwrap();
        std::fs::write(root.join("config/movie-metadata.json"), "{}").unwrap();
        change_playback(&mut room, &root, |p| {
            assert!(p.control("seek", Some(30.0)));
            assert!(p.finish_unmeasured(30.0));
        });
        room.publish_chat(reaction.clone());
        change_playback(&mut room, &root, |p| p.select(0));
        change_playback(&mut room, &root, |p| assert!(p.control("stop", None)));

        assert_eq!(
            room.history
                .iter()
                .map(|line| line["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "Movie started",
                "Movie started",
                "Movie ended",
                "Movie started",
                "Movie ended"
            ]
        );
        assert_eq!(room.history[1], reaction);
        assert!(reaction.get("movie_event").is_none());
        assert_eq!(
            room.history[0]["movie_event"],
            json!({"file":"first.mp4","title":"First Cut"})
        );
        assert_eq!(
            room.history[2]["movie_event"],
            room.history[0]["movie_event"]
        );
        assert_eq!(
            room.history[3]["movie_event"],
            json!({"file":"first.mp4","title":""})
        );
        assert_eq!(read_chat(&root, i64::MAX, 100).unwrap(), room.history);
        assert_eq!(
            read_chat(&root, room.history[2]["id"].as_i64().unwrap(), 2).unwrap(),
            room.history[..2]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn scheduled_repeats_and_breaks_get_one_pair_of_markers_per_showing() {
        let root = scratch("scheduled-chat");
        initialize_chat(&root).unwrap();
        let mut room = room_with_movie();
        change_playback(&mut room, &root, |p| {
            p.queue = vec!["first.mp4".into(), "first.mp4".into(), "last.mp4".into()];
            p.plan.breaks_after = vec![0, 60, 0];
            p.arm(
                now_ms() - 10,
                HashMap::from([("first.mp4".into(), 60_000), ("last.mp4".into(), 60_000)]),
            );
        });
        assert!(room.history.is_empty());
        change_playback(&mut room, &root, |p| assert!(p.advance()));
        for _ in 0..2 {
            change_playback(&mut room, &root, |p| {
                p.position = 60.0;
                assert!(p.advance());
            });
        }
        assert!(room.playback.plan.break_until_ms.is_some());
        assert_eq!(room.snapshot()["current"], Value::Null);
        assert_eq!(room.playback.plan.pending_index, Some(2));
        assert_eq!(room.history.len(), 4);
        change_playback(&mut room, &root, |p| {
            p.plan.break_until_ms = Some(now_ms() - 10);
            assert!(p.advance());
        });
        assert_eq!(room.snapshot()["current"], "last.mp4");
        change_playback(&mut room, &root, |p| {
            p.position = 60.0;
            assert!(p.advance());
        });
        assert_eq!(room.history.len(), 6);
        for (pair, file) in room
            .history
            .chunks_exact(2)
            .zip(["first.mp4", "first.mp4", "last.mp4"])
        {
            assert_eq!(pair[0]["name"], "Movie started");
            assert_eq!(pair[1]["name"], "Movie ended");
            assert_eq!(pair[0]["movie_event"]["file"], file);
            assert_eq!(pair[0]["movie_event"], pair[1]["movie_event"]);
        }

        // The last playlist save still contains its pending notice after SQLite
        // commits. Replaying that save on restart delivers it only once.
        room.playback.movie_chat = SavedPlayback::load(&root).unwrap().movie_chat.unwrap();
        room.deliver_movie_chat(&root).unwrap();
        assert_eq!(read_chat(&root, i64::MAX, 100).unwrap(), room.history);
        assert_eq!(room.history.len(), 6);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_atomic_save_preserves_room_state_and_previous_playlist() {
        let root = scratch("failed-save");
        let mut room = room_with_movie();
        room.playback.persist(&root).unwrap();
        std::fs::create_dir(root.join("config/playlist.json.tmp")).unwrap();
        let mut candidate = room.playback.clone();
        candidate.append("second.mp4".into(), Some(12));
        candidate.select(1);
        assert!(room.commit(candidate, &root, RoomChange::Full).is_err());
        assert_eq!(room.revision, 0);
        assert_eq!(room.playback.queue, vec!["first.mp4"]);
        assert!(room.history.is_empty());
        assert_eq!(SavedPlayback::load(&root).unwrap().queue, vec!["first.mp4"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
