use crate::auth::{current_host_username, host_session_id, origin_ok, session_cookie};
use crate::chat::{color_for, color_identity, open_chat_db, save_color, store_chat, valid_color};
use crate::clients::ClientDiagnostics;
use crate::identity::{account, account_session};
use crate::media::{append_movie, library_entries, load_movie_metadata, web_videos};
use crate::playback::Playback;
use crate::schedule::{PlannedNight, now_ms, read_queue_durations};
use crate::sessions::{HostSession, wait_for_revocation};
use crate::{AppState, Member, Room, RoomChange, current_room_name, monotonic_ms};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use rudelguck_media::MediaLink;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, oneshot};

async fn arm_schedule(s: &AppState, start_ms: i64) -> Result<(), String> {
    let now = now_ms();
    if start_ms < now.saturating_sub(60_000) || start_ms > now.saturating_add(366 * 24 * 3_600_000)
    {
        return Err("Schedule start time is out of range".into());
    }
    let (queue, revision) = {
        let room = s.room.lock().await;
        if room.playback.queue.is_empty() || room.playback.playing {
            return Err("Pause playback and add at least one movie before scheduling".into());
        }
        (room.playback.queue.clone(), room.revision)
    };
    let mut durations = read_queue_durations(&s.root, &queue).await;
    let metadata = load_movie_metadata(&s.root).unwrap_or_default();
    for entry in &queue {
        if MediaLink::parse(entry).is_some()
            && let Some(duration) = metadata.get(entry).and_then(|item| item.duration_ms)
        {
            durations.insert(entry.clone(), duration);
        }
    }
    if let Some(entry) = queue.iter().find(|entry| !durations.contains_key(*entry)) {
        if let Some(link) = MediaLink::parse(entry) {
            return Err(format!(
                "Set a length for {} before scheduling.",
                link.fallback_title()
            ));
        }
        return Err(format!(
            "Could not schedule {entry}. Check the file and the server’s MediaInfo installation."
        ));
    }
    let mut room = s.room.lock().await;
    if room.revision != revision {
        return Err("Playlist or playback changed while reading durations. Try again.".into());
    }
    let mut next = room.playback.clone();
    next.arm(start_ms, durations);
    room.commit(next, &s.root, RoomChange::Full)
        .map_err(|error| format!("Could not save schedule: {error}"))
}

#[derive(serde::Deserialize)]
struct NightDraft {
    id: String,
    #[serde(default)]
    name: Option<String>,
    start_ms: Option<i64>,
    queue: Vec<String>,
    breaks_after: Vec<u64>,
}

fn valid_night_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn entry_available(root: &FsPath, entry: &str) -> bool {
    if MediaLink::parse(entry).is_some() {
        return web_videos(root).is_ok_and(|videos| videos.iter().any(|video| video == entry));
    }
    std::fs::symlink_metadata(root.join("media").join(entry))
        .is_ok_and(|metadata| metadata.file_type().is_file())
}

fn validate_night_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("Movie night names can have up to 64 characters.".into());
    }
    Ok(name)
}

async fn save_night(s: &AppState, draft: NightDraft) -> Result<(), String> {
    let now = now_ms();
    let name = draft.name.as_deref().map(validate_night_name).transpose()?;
    if draft.start_ms.is_some_and(|start| {
        start < now.saturating_sub(60_000) || start > now.saturating_add(366 * 24 * 3_600_000)
    }) {
        return Err("Schedule start time is out of range".into());
    }
    if !valid_night_id(&draft.id)
        || draft.queue.len() > 100
        || draft.breaks_after.len() != draft.queue.len()
        || draft.breaks_after.iter().any(|&seconds| seconds > 6 * 3600)
    {
        return Err("Invalid movie night".into());
    }
    let _media_guard = s.media_lock.lock().await;
    let files: HashSet<_> = library_entries(&s.root)
        .map_err(|_| "Could not read the media library")?
        .into_iter()
        .collect();
    if draft.queue.iter().any(|movie| !files.contains(movie)) {
        return Err("A movie is no longer in the library".into());
    }
    let metadata = load_movie_metadata(&s.root).unwrap_or_default();
    let known = {
        let room = s.room.lock().await;
        let mut known = room.playback.durations_ms.clone();
        for night in &room.playback.nights {
            known.extend(night.durations_ms.clone());
        }
        for (entry, item) in &metadata {
            if MediaLink::parse(entry).is_some()
                && let Some(duration) = item.duration_ms
            {
                known.entry(entry.clone()).or_insert(duration);
            }
        }
        known
    };
    let missing: Vec<_> = draft
        .queue
        .iter()
        .filter(|movie| !known.contains_key(*movie))
        .cloned()
        .collect();
    let measured = read_queue_durations(&s.root, &missing).await;
    if draft.start_ms.is_some()
        && let Some(entry) = missing.iter().find(|entry| !measured.contains_key(*entry))
    {
        if let Some(link) = MediaLink::parse(entry) {
            return Err(format!(
                "Set a length for {} before scheduling this movie night.",
                link.fallback_title()
            ));
        }
        return Err(format!(
            "Could not schedule {entry}. Check the file and the server’s MediaInfo installation."
        ));
    }
    let durations_ms = draft
        .queue
        .iter()
        .filter_map(|movie| {
            known
                .get(movie)
                .or_else(|| measured.get(movie))
                .map(|&duration| (movie.clone(), duration))
        })
        .collect();
    let mut room = s.room.lock().await;
    let mut next = room.playback.clone();
    if next.plan.night_id.as_deref() == Some(&draft.id) {
        return Err("This movie night has already started".into());
    }
    if draft.start_ms.is_some()
        && ((next.plan.enabled && next.plan.start_ms == draft.start_ms)
            || next
                .nights
                .iter()
                .any(|night| night.id != draft.id && night.start_ms == draft.start_ms))
    {
        return Err("Another movie night already starts at that time".into());
    }
    if next.nights.len() >= 50 && !next.nights.iter().any(|night| night.id == draft.id) {
        return Err("You can save up to 50 movie nights".into());
    }
    let saved_name = next
        .nights
        .iter()
        .find(|night| night.id == draft.id)
        .map(|night| night.name.as_str())
        .filter(|name| !name.is_empty());
    let name = saved_name.or(name).unwrap_or_default().to_owned();
    let invite_token = if draft.start_ms.is_some() && !draft.queue.is_empty() {
        next.nights
            .iter()
            .find(|night| night.id == draft.id)
            .and_then(|night| night.invite_token.clone())
    } else {
        None
    };
    next.nights.retain(|night| night.id != draft.id);
    next.nights.push(PlannedNight {
        id: draft.id,
        name,
        invite_token,
        start_ms: draft.start_ms,
        queue: draft.queue,
        breaks_after: draft.breaks_after,
        durations_ms,
    });
    next.nights
        .sort_by_key(|night| (night.start_ms.is_none(), night.start_ms));
    room.commit(next, &s.root, RoomChange::Full)
        .map_err(|error| format!("Could not save movie night: {error}"))
}

fn playlist_index(value: &Value, key: &str, len: usize) -> Option<usize> {
    value[key]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .filter(|&index| index < len)
}

fn report_error(tx: &mpsc::Sender<Utf8Bytes>, message: &str) {
    let _ = tx.try_send(
        json!({"type":"error", "message":message})
            .to_string()
            .into(),
    );
}

fn report_chat_error(tx: &mpsc::Sender<Utf8Bytes>, request_id: Option<u32>, message: &str) -> bool {
    let response = if let Some(request_id) = request_id {
        json!({"type":"chat_receipt", "request_id":request_id, "error":message})
    } else {
        json!({"type":"error", "message":message})
    };
    tx.try_send(response.to_string().into()).is_ok()
}

fn commit_or_report(
    room: &mut Room,
    next: Playback,
    root: &FsPath,
    change: RoomChange,
    tx: &mpsc::Sender<Utf8Bytes>,
) {
    if let Err(error) = room.commit(next, root, change) {
        report_error(tx, &format!("Could not save playback changes: {error}"));
    }
}

pub(crate) async fn ws_route(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(token) = session_cookie(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let host = if token == s.guest_token.as_ref() {
        None
    } else if let Some(id) = host_session_id(token, &s) {
        Some(s.host_sessions.watch(id))
    } else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !headers.contains_key(header::ORIGIN) || !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let viewer = crate::identity::viewer_id(&headers, &s);
    let account_session = account_session(&headers);
    let diagnostics = ClientDiagnostics::new(&headers, peer);
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| session(socket, s, host, viewer, account_session, diagnostics))
        .into_response()
}
async fn session(
    socket: WebSocket,
    s: AppState,
    mut host: Option<HostSession>,
    viewer: Option<String>,
    account_session: Option<String>,
    mut diagnostics: ClientDiagnostics,
) {
    let is_host = host.is_some();
    let viewer = viewer.filter(|_| !is_host);
    let account_identity = viewer.as_deref().zip(account_session.as_deref());
    let signed_in_account = || {
        account_identity
            .and_then(|(viewer, session)| account(&s.root, viewer, session).ok().flatten())
    };
    let initial_account = signed_in_account();
    let mut cohost = initial_account
        .as_ref()
        .is_some_and(|account| account.cohost);
    let (mut writer, mut reader) = socket.split();
    let first = tokio::select! {
        first = tokio::time::timeout(Duration::from_secs(10), reader.next()) => first,
        _ = wait_for_revocation(host.as_mut()) => return,
    };
    let (name, client_id, clock_sync, compact_seeks, wants_library) = match first {
        Ok(Some(Ok(Message::Text(text)))) => {
            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
                return;
            };
            if v["type"] != "join" {
                return;
            }
            let name: String = v["name"]
                .as_str()
                .unwrap_or("Guest")
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(24)
                .collect();
            let id: String = v["client_id"]
                .as_str()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(64)
                .collect();
            diagnostics.joined(v["clock_sync"] == true, &v["profile"]);
            (
                if is_host {
                    current_host_username(&s)
                } else if name.is_empty() {
                    "Guest".into()
                } else {
                    name
                },
                if id.is_empty() { "unknown".into() } else { id },
                v["clock_sync"] == true,
                v["compact_seeks"] == true,
                is_host || v["host_library_only"] != true,
            )
        }
        _ => return,
    };
    let color_key = color_identity(is_host, &client_id);
    let chosen_color = color_for(&s.root, &color_key, is_host);
    let (tx, mut rx) = mpsc::channel::<Utf8Bytes>(64);
    let chat_overflow = Arc::new(Notify::new());
    let id = {
        let mut room = s.room.lock().await;
        let moderation = if is_host {
            None
        } else {
            use crate::identity::{action, name_key, name_owner};
            let result = (|| {
                let Some(viewer) = viewer.as_deref() else {
                    return Err((4004, "Reload the room to refresh your viewer session."));
                };
                let moderation =
                    action(&s.root, viewer).map_err(|_| (4004, "Viewer session unavailable."))?;
                if moderation.as_deref() == Some("ban") {
                    return Err((4003, "This viewer is banned from the room."));
                }
                let key = name_key(&name);
                let reserved = name_owner(&s.root, &name)
                    .map_err(|_| (4004, "Viewer session unavailable."))?;
                if key == name_key(&current_host_username(&s))
                    || reserved.is_some_and(|owner| owner != viewer)
                    || (key != "guest"
                        && room.members.values().any(|member| {
                            name_key(&member.name) == key
                                && member.viewer.as_deref() != Some(viewer)
                        }))
                {
                    return Err((4002, "That nickname is taken. Choose another."));
                }
                Ok(moderation)
            })();
            match result {
                Ok(moderation) => moderation,
                Err((code, reason)) => {
                    drop(room);
                    let _ = writer
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: reason.into(),
                        })))
                        .await;
                    return;
                }
            }
        };
        room.next_id += 1;
        let id = room.next_id;
        room.members.insert(
            id,
            Member {
                diagnostics,
                compact_seeks,
                wants_library,
                tx: tx.clone(),
                chat_overflow: chat_overflow.clone(),
                client_id: client_id.clone(),
                name: name.clone(),
                host: is_host,
                viewer: viewer.clone(),
                moderation,
                color: chosen_color.clone(),
            },
        );
        let welcome = json!({"type":"welcome", "role":if is_host {"host"} else if cohost {"cohost"} else {"viewer"},
            "state":room.snapshot(), "history":room.history, "library":if wants_library { library_entries(&s.root).unwrap_or_default() } else { Vec::new() },
            "room_name":current_room_name(&s.root), "color":chosen_color, "metadata":load_movie_metadata(&s.root).unwrap_or_default(), "chat_receipts":true,
            "dailymotion_player":(!s.dailymotion_player.is_empty()).then(|| s.dailymotion_player.to_string())});
        let _ = tx.try_send(welcome.to_string().into());
        room.broadcast(&room.presence());
        id
    };
    // Send native WebSocket pings so dead tabs cannot stay in the participant list.
    let (disconnect, mut disconnected) = oneshot::channel();
    let mut sender = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        ping.tick().await;
        loop {
            tokio::select! {
                biased;
                reason = &mut disconnected => {
                    if let Ok(Some(frame)) = reason {
                        let _ = writer.send(Message::Close(Some(frame))).await;
                    }
                    break;
                }
                _ = ping.tick() => {
                    let stamp = monotonic_ms(Instant::now()).to_le_bytes();
                    if writer.send(Message::Ping(stamp.to_vec().into())).await.is_err() { break; }
                }
                message = rx.recv() => {
                    let Some(text) = message else { break; };
                    if writer.send(Message::Text(text)).await.is_err() { break; }
                }
            }
        }
    });
    let mut banned = false;
    let mut account_ended = false;
    let mut private_chat_id = -1_i64;
    let mut last_pong = Instant::now();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(3));
    heartbeat.tick().await;
    loop {
        tokio::select! {
            // Rejoining reloads saved history if the client couldn't keep up with chat.
            _ = chat_overflow.notified() => break,
            _ = wait_for_revocation(host.as_mut()) => break,
            incoming = reader.next() => {
                if host.as_ref().is_some_and(|session| !session.valid()) { break; }
                let raw = match incoming {
                    Some(Ok(Message::Text(raw))) => raw,
                    Some(Ok(Message::Pong(payload))) => {
                        last_pong = Instant::now();
                        let rtt = <[u8; 8]>::try_from(payload.as_ref()).ok()
                            .map(|stamp| monotonic_ms(last_pong) - f64::from_le_bytes(stamp))
                            .filter(|rtt| (0.0..=55_000.0).contains(rtt));
                        if let Some(member) = s.room.lock().await.members.get_mut(&id) {
                            member.diagnostics.pong(rtt);
                        }
                        continue;
                    }
                    Some(Ok(Message::Ping(_))) => continue,
                    _ => break,
                };
                let Ok(v) = serde_json::from_str::<Value>(raw.as_str()) else { continue; };
                match v["type"].as_str().unwrap_or("") {
                    "sync" => {
                        let Some(client_time) = v["client_time"].as_f64() else { continue; };
                        let mut room = s.room.lock().await;
                        let revision = v["revision"].as_u64();
                        if let Some(member) = room.members.get_mut(&id) {
                            member.diagnostics.sync(revision, &v["diagnostics"]);
                        }
                        let mut reply = json!({"type":"sync", "client_time":client_time,
                            "server_time":monotonic_ms(Instant::now())});
                        if revision.is_some_and(|revision| revision != room.revision) {
                            reply["state"] = room.snapshot();
                        }
                        if tx.try_send(reply.to_string().into()).is_err() { break; }
                    }
                    "chat" => {
                        let request_id = v["request_id"].as_u64().and_then(|id| u32::try_from(id).ok());
                        let msg: String = v["text"].as_str().unwrap_or("").trim().chars().take(500).collect();
                        if msg.is_empty() {
                            if request_id.is_some() && !report_chat_error(&tx, request_id, "Message is empty") {
                                break;
                            }
                            continue;
                        }
                        let root = s.root.clone();
                        let sender_name = name.clone();
                        let mut chat = s.chat_lock.clone().lock_owned().await;
                        let mut room = s.room.lock().await;
                        let Some(member) = room.members.get(&id) else { break; };
                        if member.moderation.as_deref() == Some("ban") {
                            banned = true;
                            break;
                        }
                        let private = member.moderation.as_deref() == Some("shadowban");
                        let sender_color = member.color.clone();
                        if !private && room.deliver_movie_chat(&root).is_err() {
                            if !report_chat_error(&tx, request_id, "Message could not be saved") { break; }
                            continue;
                        }
                        // Keep message order and moderation atomic while playback can proceed.
                        drop(room);
                        if private {
                            let images = if msg.contains(':') {
                                let text = msg.clone();
                                tokio::task::spawn_blocking(move || {
                                    open_chat_db(&root).and_then(|db| crate::emotes::message_images(&db, &text, false))
                                }).await.ok().and_then(Result::ok).unwrap_or_default()
                            } else {
                                json!({})
                            };
                            let mut line = json!({"type":"chat", "id":private_chat_id, "emotes":images, "name":name,
                                "text":msg, "color":sender_color, "host":false});
                            if let Some(request_id) = request_id {
                                line["request_id"] = request_id.into();
                            }
                            private_chat_id -= 1;
                            if tx.try_send(line.to_string().into()).is_err() { break; }
                            continue;
                        }
                        let saved = tokio::task::spawn_blocking(move || {
                            let result = (|| {
                                if chat.is_none() {
                                    *chat = Some(open_chat_db(&root)?);
                                }
                                let db = chat.as_mut().expect("chat database opened");
                                store_chat(db, &sender_name, &msg, &sender_color, is_host)
                            })();
                            if result.is_err() {
                                *chat = None;
                            }
                            (chat, result)
                        }).await;
                        match saved {
                            Ok((_chat, Ok(line))) => {
                                let receipt = request_id.map(|request_id| (id, request_id));
                                s.room.lock().await.publish_chat_with_receipt(line, receipt);
                            }
                            _ => {
                                if !report_chat_error(&tx, request_id, "Message could not be saved") { break; }
                            }
                        }
                    }
                    "color" => {
                        let Some(next_color) = v["color"].as_str().filter(|color| valid_color(color)) else { continue; };
                        let next_color = next_color.to_ascii_lowercase();
                        let root = s.root.clone();
                        let key = color_key.clone();
                        let stored_color = next_color.clone();
                        let result = tokio::task::spawn_blocking(move || save_color(&root, &key, &stored_color)).await;
                        if !matches!(result, Ok(Ok(()))) {
                            let _ = tx.try_send(json!({"type":"error","message":"Name color could not be saved"}).to_string().into());
                            continue;
                        }
                        let mut room = s.room.lock().await;
                        for member in room.members.values_mut() {
                            if (is_host && member.host) || (!is_host && !member.host && member.client_id == client_id) {
                                member.color = next_color.clone();
                            }
                        }
                        room.broadcast(&room.presence());
                        let _ = tx.try_send(json!({"type":"color","color":next_color}).to_string().into());
                    }
                    "control" if is_host || account_identity.is_some() => {
                        let action = v["action"].as_str().unwrap_or("");
                        let mut room = s.room.lock().await;
                        if host.as_ref().is_some_and(|session| !session.valid()) { break; }
                        if !is_host && !(matches!(action, "toggle" | "play" | "pause" | "seek")
                            && signed_in_account().is_some_and(|account| account.cohost))
                        {
                            continue;
                        }
                        if v["media_id"].as_u64().is_some_and(|id| id != room.playback.media_id) {
                            continue;
                        }
                        let mut next = room.playback.clone();
                        let changed = if action == "ended" {
                            v["position_revision"].as_u64() == Some(next.position_revision)
                                && v["duration"].as_f64().is_some_and(|end| next.finish_unmeasured(end))
                        } else {
                            next.control(action, v["position"].as_f64())
                        };
                        if !changed { continue; }
                        let change = if action == "seek" { RoomChange::Seek } else { RoomChange::Full };
                        commit_or_report(&mut room, next, &s.root, change, &tx);
                    }
                    "schedule" if is_host => {
                        let action = v["action"].as_str().unwrap_or("");
                        if action == "save_night" {
                            let Ok(draft) = serde_json::from_value(v["night"].clone()) else { continue; };
                            let result = tokio::select! {
                                result = save_night(&s, draft) => result,
                                _ = wait_for_revocation(host.as_mut()) => break,
                            };
                            if let Err(error) = result { report_error(&tx, &error); }
                            continue;
                        }
                        if action == "arm" {
                            let Some(start_ms) = v["start_ms"].as_i64() else { continue; };
                            let result = tokio::select! {
                                result = arm_schedule(&s, start_ms) => result,
                                _ = wait_for_revocation(host.as_mut()) => break,
                            };
                            if let Err(error) = result {
                                report_error(&tx, &error);
                            }
                            continue;
                        }
                        let mut room = s.room.lock().await;
                        if host.as_ref().is_some_and(|session| !session.valid()) { break; }
                        let mut next = room.playback.clone();
                        match action {
                            "break" => {
                                let Some(index) = playlist_index(&v, "index", next.queue.len()) else { continue; };
                                let Some(minutes) = v["minutes"].as_u64().filter(|&minutes| minutes <= 360) else { continue; };
                                next.plan.breaks_after[index] = minutes * 60;
                            }
                            "cancel" => next.cancel_schedule(),
                            "rename_night" => {
                                let Some(input) = v["name"].as_str() else { continue; };
                                let name = match validate_night_name(input) {
                                    Ok(name) => name.to_owned(),
                                    Err(error) => { report_error(&tx, &error); continue; }
                                };
                                if let Some(id) = v["id"].as_str() {
                                    if let Some(night) = next.nights.iter_mut().find(|night| night.id == id) {
                                        night.name = name;
                                    } else if next.plan.night_id.as_deref() == Some(id) {
                                        next.plan.night_name = name;
                                    } else if v["create"] == true && valid_night_id(id) && next.nights.len() < 50 {
                                        next.nights.push(PlannedNight {
                                            id:id.to_owned(), name, invite_token:None, start_ms:None, queue:Vec::new(), breaks_after:Vec::new(), durations_ms:Default::default(),
                                        });
                                    } else {
                                        report_error(&tx, "Could not rename this movie night.");
                                        continue;
                                    }
                                } else {
                                    next.plan.night_name = name;
                                }
                            }
                            "preview_night_movie" => {
                                if next.has_active_night() {
                                    report_error(&tx, "Stop the current movie night before playing a preview.");
                                    continue;
                                }
                                let Some(night) = next.nights.iter().find(|night| v["id"] == night.id) else { continue; };
                                let Some(index) = playlist_index(&v, "index", night.queue.len()) else { continue; };
                                let file = night.queue[index].clone();
                                if !entry_available(&s.root, &file) {
                                    report_error(&tx, "Movie is not available");
                                    continue;
                                }
                                let duration = night.durations_ms.get(&file).copied();
                                next.preview_movie(file, duration);
                            }
                            "play_night" => {
                                let Some(index) = next.nights.iter().position(|night| v["id"] == night.id && !night.queue.is_empty()) else { continue; };
                                if next.playing || (next.plan.enabled && next.plan.started) {
                                    report_error(&tx, "Stop the current movie night before starting another.");
                                    continue;
                                }
                                next.start_night(index, now_ms());
                            }
                            "remove_night" => {
                                let Some(id) = v["id"].as_str() else { continue; };
                                let count = next.nights.len();
                                next.nights.retain(|night| night.id != id);
                                if count == next.nights.len() { continue; }
                            }
                            _ => continue,
                        }
                        commit_or_report(&mut room, next, &s.root, RoomChange::Full, &tx);
                    }
                    "playlist" if is_host => {
                        let action = v["action"].as_str().unwrap_or("");
                        if action == "add" {
                            let file = v["name"].as_str().unwrap_or("").to_owned();
                            let result = tokio::select! {
                                result = append_movie(&s, file) => result,
                                _ = wait_for_revocation(host.as_mut()) => break,
                            };
                            if let Err((_, message)) = result {
                                report_error(&tx, &message);
                            }
                            continue;
                        }
                        let mut room = s.room.lock().await;
                        if host.as_ref().is_some_and(|session| !session.valid()) { break; }
                        let mut next = room.playback.clone();
                        let index = playlist_index(&v, "index", next.queue.len());
                        match action {
                            "remove" => {
                                let Some(index) = index else { continue; };
                                next.remove(index);
                            }
                            "move" => {
                                let Some(index) = index else { continue; };
                                let Some(to) = playlist_index(&v, "to", next.queue.len()) else { continue; };
                                next.move_entry(index, to);
                            }
                            "play_next" => {
                                let Some(index) = index else { continue; };
                                if next.current_index == Some(index) { continue; }
                                let to = next.current_index
                                    .map(|active| if index < active { active } else { active + 1 })
                                    .unwrap_or(0);
                                next.move_entry(index, to);
                            }
                            "select" | "previous" | "next" => {
                                let target = match action {
                                    "select" => index,
                                    "previous" => next.current_index.and_then(|active| active.checked_sub(1)),
                                    _ => next.current_index.map(|active| active + 1),
                                };
                                let Some(target) = target else { continue; };
                                let Some(file) = next.queue.get(target) else { continue; };
                                if !entry_available(&s.root, file) {
                                    report_error(&tx, "Movie is not available");
                                    continue;
                                }
                                next.select(target);
                            }
                            _ => continue,
                        }
                        commit_or_report(&mut room, next, &s.root, RoomChange::Full, &tx);
                    }
                    _ => {}
                }
            }
            _ = heartbeat.tick() => {
                if !is_host && s.room.lock().await.members.get(&id)
                    .is_some_and(|member| member.moderation.as_deref() == Some("ban"))
                {
                    banned = true;
                    break;
                }
                if last_pong.elapsed() > Duration::from_secs(55)
                    || host.as_ref().is_some_and(|session| !session.valid()) { break; }
                if initial_account.is_some() {
                    let Some(account) = signed_in_account() else {
                        account_ended = true;
                        break;
                    };
                    if cohost != account.cohost
                        && tx.try_send(json!({"type":"role","role":account.role()}).to_string().into()).is_ok()
                    {
                        cohost = account.cohost;
                    }
                }
                if !clock_sync {
                    let room = s.room.lock().await;
                    if tx.try_send(room.snapshot().to_string().into()).is_err() { break; }
                }
            }
        }
    }
    {
        let mut room = s.room.lock().await;
        room.members.remove(&id);
        room.broadcast(&room.presence());
    }
    let revoked = host.as_ref().is_some_and(|session| !session.valid());
    let reason = if revoked {
        Some(CloseFrame {
            code: 4001,
            reason: "Host session ended".into(),
        })
    } else if banned {
        Some(CloseFrame {
            code: 4003,
            reason: "This viewer is banned from the room.".into(),
        })
    } else if account_ended {
        Some(CloseFrame {
            code: 4005,
            reason: "Account session ended. Sign in with your password.".into(),
        })
    } else {
        None
    };
    let _ = disconnect.send(reason);
    if tokio::time::timeout(Duration::from_secs(1), &mut sender)
        .await
        .is_err()
    {
        sender.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::web_video_save;
    use crate::tests::{host_fixture, scratch};
    use axum::Json;

    #[tokio::test]
    async fn scheduling_a_web_video_requires_a_length() {
        let root = scratch("web-video-night");
        let (state, headers) = host_fixture(&root);
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let response = web_video_save(
            axum::extract::State(state.clone()),
            headers.clone(),
            Json(serde_json::from_value(json!({"url": url})).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let draft = || NightDraft {
            id: "friday".into(),
            name: Some("Friday".into()),
            start_ms: Some(now_ms() + 60_000),
            queue: vec![url.into()],
            breaks_after: vec![0],
        };
        let error = save_night(&state, draft()).await.unwrap_err();
        assert!(error.contains("Set a length"), "{error}");
        assert!(state.room.lock().await.playback.nights.is_empty());

        let response = web_video_save(
            axum::extract::State(state.clone()),
            headers,
            Json(serde_json::from_value(json!({"url": url, "duration_seconds": 125})).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        save_night(&state, draft()).await.unwrap();
        let room = state.room.lock().await;
        assert_eq!(
            room.playback.nights[0].durations_ms.get(url),
            Some(&125_000)
        );
        drop(room);
        std::fs::remove_dir_all(root).unwrap();
    }
}
