use crate::auth::{origin_ok, role};
use crate::schedule::read_duration_ms;
use crate::{AppState, RoomChange};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use rudelguck_media::{MediaLink, Provider};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

static UPLOAD_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) const MAX_UPLOAD_BYTES: u64 = 80 * 1024 * 1024 * 1024;

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 240
        && !name.starts_with('.')
        && (name.to_ascii_lowercase().ends_with(".webm")
            || name.to_ascii_lowercase().ends_with(".mp4"))
        && !name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
        && FsPath::new(name).file_name().and_then(|s| s.to_str()) == Some(name)
}
pub(crate) fn library(root: &FsPath) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root.join("media"))? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if valid_filename(&name) {
            names.push(name);
        }
    }
    names.sort_by_cached_key(|s| s.to_lowercase());
    Ok(names)
}

#[derive(Serialize, Deserialize, Default)]
struct WebVideos {
    #[serde(default)]
    items: Vec<String>,
}

/// Canonical links saved in the shared media library.
pub(crate) fn web_videos(root: &FsPath) -> io::Result<Vec<String>> {
    match std::fs::read(root.join("config/web-videos.json")) {
        Ok(bytes) => {
            let saved: WebVideos = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            let mut items = saved
                .items
                .iter()
                .filter_map(|item| MediaLink::parse(item).map(|link| link.canonical()))
                .collect::<Vec<_>>();
            items.sort_by_cached_key(|item| item.to_lowercase());
            items.dedup();
            Ok(items)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn save_web_videos(root: &FsPath, items: &[String]) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&WebVideos {
        items: items.to_vec(),
    })
    .map_err(io::Error::other)?;
    let path = root.join("config/web-videos.json");
    let temp = root.join("config/web-videos.json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)
}

/// Uploaded files and embedded web videos share one selectable library list.
pub(crate) fn library_entries(root: &FsPath) -> io::Result<Vec<String>> {
    let mut entries = library(root)?;
    entries.extend(web_videos(root)?);
    entries.sort_by_cached_key(|entry| entry.to_lowercase());
    Ok(entries)
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub(crate) struct MovieMetadata {
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default)]
    imdb: String,
    #[serde(default)]
    tmdb: String,
    #[serde(default)]
    metacritic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    imdb_rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tmdb_rating: Option<f64>,
    /// Only web videos use this; uploaded files get their length from MediaInfo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duration_ms: Option<u64>,
}
pub(crate) fn load_movie_metadata(root: &FsPath) -> io::Result<HashMap<String, MovieMetadata>> {
    match std::fs::read(root.join("config/movie-metadata.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(error),
    }
}
fn valid_movie_link(url: &str, domains: &[&str]) -> bool {
    url.is_empty()
        || (url.len() <= 500
            && !url.chars().any(char::is_whitespace)
            && domains
                .iter()
                .any(|domain| url.starts_with(&format!("https://{domain}/"))))
}
pub(crate) async fn movie_metadata_list(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match load_movie_metadata(&s.root) {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read movie metadata",
        )
            .into_response(),
    }
}
pub(crate) async fn movie_metadata_save(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(meta): Json<MovieMetadata>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !valid_filename(&name)
        || !std::fs::symlink_metadata(s.root.join("media").join(&name))
            .is_ok_and(|entry| entry.file_type().is_file())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if meta.title.chars().count() > 160
        || meta.title.chars().any(char::is_control)
        || !valid_movie_link(&meta.imdb, &["www.imdb.com", "imdb.com"])
        || !valid_movie_link(&meta.tmdb, &["www.themoviedb.org", "themoviedb.org"])
        || !valid_movie_link(&meta.metacritic, &["www.metacritic.com", "metacritic.com"])
        || [
            (meta.imdb_rating, &meta.imdb),
            (meta.tmdb_rating, &meta.tmdb),
        ]
        .iter()
        .any(|(score, link)| {
            score.is_some_and(|score| !(0.0..=10.0).contains(&score) || link.is_empty())
        })
        || meta
            .duration_ms
            .is_some_and(|duration| !(1..=172_800_000).contains(&duration))
    {
        return (
            StatusCode::BAD_REQUEST,
            "Invalid title, external link, rating, or length",
        )
            .into_response();
    }
    let _write = s.metadata_lock.lock().await;
    let Ok(mut all) = load_movie_metadata(&s.root) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read existing movie metadata",
        )
            .into_response();
    };
    all.insert(name, meta);
    if store_movie_metadata(&s.root, &all).is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to save metadata").into_response();
    }
    let room = s.room.lock().await;
    room.broadcast(&json!({"type":"metadata", "items":all}));
    Json(json!({"items":all})).into_response()
}

fn store_movie_metadata(root: &FsPath, all: &HashMap<String, MovieMetadata>) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(all).map_err(io::Error::other)?;
    let path = root.join("config/movie-metadata.json");
    let temp = root.join("config/movie-metadata.json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)
}

#[derive(Deserialize)]
pub(crate) struct WebVideoRequest {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    duration_seconds: Option<u64>,
}

fn valid_web_title(title: &str) -> bool {
    title.chars().count() <= 160 && !title.chars().any(char::is_control)
}

/// Adds a web video to the shared library, or updates its display title and length.
pub(crate) async fn web_video_save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<WebVideoRequest>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(link) = MediaLink::parse(&input.url) else {
        return (
            StatusCode::BAD_REQUEST,
            "Paste a YouTube, Vimeo, or Dailymotion video link",
        )
            .into_response();
    };
    if link.provider == Provider::Dailymotion && s.dailymotion_player.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "Dailymotion embeds need a Player ID. Set RUDELGUCK_DAILYMOTION_PLAYER_ID on the server.",
        )
            .into_response();
    }
    let entry = link.canonical();
    let title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    if title
        .as_deref()
        .is_some_and(|title| !valid_web_title(title))
    {
        return (StatusCode::BAD_REQUEST, "Invalid display title").into_response();
    }
    if input
        .duration_seconds
        .is_some_and(|seconds| !(1..=172_800).contains(&seconds))
    {
        return (
            StatusCode::BAD_REQUEST,
            "The length must be between 1 second and 48 hours",
        )
            .into_response();
    }

    let _media = s.media_lock.lock().await;
    let Ok(mut videos) = web_videos(&s.root) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the web video library",
        )
            .into_response();
    };
    if !videos.contains(&entry) {
        videos.push(entry.clone());
        videos.sort_by_cached_key(|item| item.to_lowercase());
    }
    if save_web_videos(&s.root, &videos).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the web video library",
        )
            .into_response();
    }

    let metadata_guard = s.metadata_lock.lock().await;
    let Ok(mut all) = load_movie_metadata(&s.root) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read movie metadata",
        )
            .into_response();
    };
    let meta = all.entry(entry.clone()).or_default();
    if let Some(title) = title {
        meta.title = title.to_owned();
    }
    if let Some(seconds) = input.duration_seconds {
        meta.duration_ms = Some(seconds.saturating_mul(1000));
    }
    if store_movie_metadata(&s.root, &all).is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to save metadata").into_response();
    }
    drop(metadata_guard);

    let room = s.room.lock().await;
    room.broadcast(&json!({"type":"metadata", "items":all}));
    if let Ok(entries) = library_entries(&s.root) {
        room.broadcast(&json!({"type":"library", "files":entries}));
    }
    Json(json!({"entry":entry, "items":videos, "metadata":all})).into_response()
}

#[derive(Deserialize)]
pub(crate) struct WebVideoRef {
    url: String,
}

/// Removes a web video from the library and from the active playlist.
pub(crate) async fn web_video_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<WebVideoRef>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(link) = MediaLink::parse(&input.url) else {
        return (StatusCode::BAD_REQUEST, "Unsupported video link").into_response();
    };
    let entry = link.canonical();

    let _media = s.media_lock.lock().await;
    let Ok(videos) = web_videos(&s.root) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the web video library",
        )
            .into_response();
    };
    if !videos.contains(&entry) {
        return StatusCode::NOT_FOUND.into_response();
    }
    {
        let room = s.room.lock().await;
        if room
            .playback
            .nights
            .iter()
            .any(|night| night.queue.contains(&entry))
        {
            return (
                StatusCode::CONFLICT,
                "Remove this video from future movie nights before deleting it",
            )
                .into_response();
        }
    }
    let remaining = videos
        .iter()
        .filter(|item| *item != &entry)
        .cloned()
        .collect::<Vec<_>>();
    if save_web_videos(&s.root, &remaining).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the web video library",
        )
            .into_response();
    }

    let metadata_guard = s.metadata_lock.lock().await;
    if let Ok(mut all) = load_movie_metadata(&s.root)
        && all.remove(&entry).is_some()
        && store_movie_metadata(&s.root, &all).is_err()
    {
        eprintln!("Could not remove metadata for {entry}");
    }
    drop(metadata_guard);

    let mut room = s.room.lock().await;
    let mut next = room.playback.clone();
    let was_current = next.current() == Some(&entry);
    let before = next.queue.len();
    for index in (0..next.queue.len()).rev() {
        if next.queue[index] == entry {
            next.remove(index);
        }
    }
    next.durations_ms.remove(&entry);
    let queue_changed = next.queue.len() != before;
    if was_current {
        next.current_index = (!next.queue.is_empty()).then_some(0);
        next.playing = false;
        next.stopped = true;
        next.reset_media_clock(0.0);
        next.plan.record(false, 0.0);
    }
    if queue_changed {
        if let Err(error) = room.save_playback(&mut next, &s.root) {
            if save_web_videos(&s.root, &videos).is_err() {
                eprintln!("Could not restore the web video library after a save failure");
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not save playlist: {error}"),
            )
                .into_response();
        }
        room.apply_saved(next, &s.root, RoomChange::Full);
    }
    if let Ok(entries) = library_entries(&s.root) {
        room.broadcast(&json!({"type":"library", "files":entries}));
    }
    if let Ok(all) = load_movie_metadata(&s.root) {
        room.broadcast(&json!({"type":"metadata", "items":all}));
    }
    Json(json!({"ok":true, "url":entry})).into_response()
}

#[derive(Deserialize)]
pub(crate) struct PlaylistAddRequest {
    name: String,
}
pub(crate) async fn add_playlist(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PlaylistAddRequest>,
) -> Response {
    if role(&headers, &s) != Some(true) || !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match append_movie(&s, input.name.clone()).await {
        Ok(count) => Json(json!({"ok":true,"name":input.name,"count":count})).into_response(),
        Err((status, message)) => (status, message).into_response(),
    }
}

pub(crate) async fn append_movie(
    s: &AppState,
    name: String,
) -> Result<usize, (StatusCode, String)> {
    if let Some(link) = MediaLink::parse(&name) {
        return append_web_video(s, link.canonical()).await;
    }
    if !valid_filename(&name) {
        return Err((StatusCode::BAD_REQUEST, "Invalid filename".into()));
    }
    let _media_guard = s.media_lock.lock().await;
    let path = s.root.join("media").join(&name);
    if !std::fs::symlink_metadata(&path).is_ok_and(|entry| entry.file_type().is_file()) {
        return Err((StatusCode::NOT_FOUND, "Movie is not available".into()));
    }
    let duration = read_duration_ms(&path).await;
    let mut room = s.room.lock().await;
    if room.playback.queue.len() >= 500 {
        return Err((StatusCode::CONFLICT, "Playlist is full".into()));
    }
    if room.playback.plan.enabled && duration.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Scheduled playback requires a readable movie duration".into(),
        ));
    }
    let mut next = room.playback.clone();
    next.append(name, duration);
    let count = next.queue.len();
    room.commit(next, &s.root, RoomChange::Full)
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not save playlist: {error}"),
            )
        })?;
    Ok(count)
}

async fn append_web_video(s: &AppState, name: String) -> Result<usize, (StatusCode, String)> {
    let _media_guard = s.media_lock.lock().await;
    let videos = web_videos(&s.root).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the web video library".into(),
        )
    })?;
    if !videos.contains(&name) {
        return Err((
            StatusCode::NOT_FOUND,
            "Video is no longer in the library".into(),
        ));
    }
    let duration = load_movie_metadata(&s.root)
        .unwrap_or_default()
        .get(&name)
        .and_then(|metadata| metadata.duration_ms)
        .filter(|duration| (1..=172_800_000).contains(duration));
    let mut room = s.room.lock().await;
    if room.playback.queue.len() >= 500 {
        return Err((StatusCode::CONFLICT, "Playlist is full".into()));
    }
    let duration = duration.or_else(|| room.playback.durations_ms.get(&name).copied());
    if room.playback.plan.enabled && duration.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Set this video's length before adding it to a scheduled lineup".into(),
        ));
    }
    let mut next = room.playback.clone();
    next.append(name, duration);
    let count = next.queue.len();
    room.commit(next, &s.root, RoomChange::Full)
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not save playlist: {error}"),
            )
        })?;
    Ok(count)
}

pub(crate) async fn list_media(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match library_entries(&s.root) {
        Ok(files) => Json(json!({"files":files})).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the media library",
        )
            .into_response(),
    }
}
pub(crate) async fn media(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Response {
    if role(&headers, &s).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !valid_filename(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = s.root.join("media").join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() => (),
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    ServeFile::new(path)
        .oneshot(req)
        .await
        .expect("ServeFile cannot fail")
        .map(Body::new)
}
pub(crate) async fn delete_media(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    if role(&headers, &s) != Some(true) || !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !valid_filename(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Serialize publication and deletion using the same lock order as a resumable upload.
    let _resumable = s.resumable_upload_lock.lock().await;
    let _guard = s.media_lock.lock().await;
    let path = s.root.join("media").join(&name);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() => (),
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    let mut room = s.room.lock().await;
    let mut next = room.playback.clone();
    if next.nights.iter().any(|night| night.queue.contains(&name)) {
        return (
            StatusCode::CONFLICT,
            "Remove this movie from future schedules before deleting it",
        )
            .into_response();
    }
    let was_current = next.current() == Some(&name);
    for index in (0..next.queue.len()).rev() {
        if next.queue[index] == name {
            next.remove(index);
        }
    }
    next.durations_ms.remove(&name);
    if was_current {
        next.current_index = (!next.queue.is_empty()).then_some(0);
        next.playing = false;
        next.stopped = true;
        next.reset_media_clock(0.0);
        next.plan.record(false, 0.0);
    }
    // Leave the file intact if the queue update cannot be saved.
    if let Err(error) = room.save_playback(&mut next, &s.root) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Could not save playlist: {error}"),
        )
            .into_response();
    }
    if let Err(error) = std::fs::remove_file(&path) {
        if let Err(restore_error) = room.playback.persist(&s.root) {
            // Disk already contains the new queue. Keep the room consistent with it.
            eprintln!("Could not restore playlist after delete failure: {restore_error}");
            room.apply_saved(next, &s.root, RoomChange::Full);
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Could not delete file: {error}"),
        )
            .into_response();
    }
    crate::uploads::forget_published(&s, &name);
    room.apply_saved(next, &s.root, RoomChange::Full);
    if let Ok(files) = library_entries(&s.root) {
        room.broadcast(&json!({"type":"library", "files":files}));
    }
    Json(json!({"ok":true, "name":name})).into_response()
}
// The request future can be dropped at any await, including when a browser cancels.
struct StagedUpload(PathBuf);

impl Drop for StagedUpload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) async fn upload(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !origin_ok(&headers) || !valid_filename(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|len| len > MAX_UPLOAD_BYTES)
    {
        return (StatusCode::PAYLOAD_TOO_LARGE, "File too large").into_response();
    }
    let _guard = s.upload_lock.lock().await;
    let dest = s.root.join("media").join(&name);
    if dest.exists() {
        return (StatusCode::CONFLICT, "A file with that name already exists").into_response();
    }
    let staging_dir = s.root.join("media/.incoming");
    if let Err(err) = tokio::fs::create_dir_all(&staging_dir).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = staging_dir.join(format!(
        "{nonce}-{}-{}.part",
        std::process::id(),
        UPLOAD_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let file = match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staging)
    {
        Ok(f) => tokio::fs::File::from_std(f),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let staging = StagedUpload(staging);
    let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return (StatusCode::BAD_REQUEST, "Upload interrupted").into_response();
        };
        size += chunk.len() as u64;
        if size > MAX_UPLOAD_BYTES {
            return (StatusCode::PAYLOAD_TOO_LARGE, "File too large").into_response();
        }
        if let Err(error) = file.write_all(&chunk).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    }
    if size == 0 {
        return (StatusCode::BAD_REQUEST, "Empty upload").into_response();
    }
    if let Err(error) = file.flush().await {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = file.get_ref().sync_all().await {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    drop(file);

    // Other movies stay available for queue edits throughout the transfer.
    let _media = s.media_lock.lock().await;
    let room = s.room.lock().await;
    if dest.exists() {
        return (StatusCode::CONFLICT, "A file with that name already exists").into_response();
    }
    if let Err(error) = std::fs::rename(&staging.0, dest) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Ok(files) = library_entries(&s.root) {
        room.broadcast(&json!({"type":"library", "files":files}));
    }
    Json(json!({"ok":true, "name":name, "bytes":size})).into_response()
}
