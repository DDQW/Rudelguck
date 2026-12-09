use crate::AppState;
use crate::auth::role;
use crate::media::load_movie_metadata;
use crate::schedule::now_ms;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path as FsPath;
use std::time::Duration;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct MovieChat {
    active_movie: Option<ChatMovie>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<MovieNotice>,
}

#[derive(Clone, Serialize, Deserialize)]
struct MovieNotice {
    key: String,
    timestamp_ms: i64,
    label: String,
    movie: ChatMovie,
}

#[derive(Clone, Serialize, Deserialize)]
struct ChatMovie {
    file: String,
    title: String,
}

impl ChatMovie {
    fn new(root: &FsPath, file: &str) -> Self {
        let title = load_movie_metadata(root)
            .unwrap_or_default()
            .remove(file)
            .map(|info| info.title.trim().to_owned())
            .filter(|title| !title.is_empty())
            .or_else(|| rudelguck_media::fallback_title(file))
            .unwrap_or_default();
        Self {
            file: file.to_owned(),
            title,
        }
    }
}

impl MovieChat {
    pub(crate) fn from_legacy(root: &FsPath, active_file: Option<&str>) -> Self {
        Self {
            active_movie: active_file.map(|file| ChatMovie::new(root, file)),
            pending: Vec::new(),
        }
    }

    pub(crate) fn active_file(&self) -> Option<&str> {
        self.active_movie.as_ref().map(|movie| movie.file.as_str())
    }

    pub(crate) fn transition(
        &mut self,
        root: &FsPath,
        same_screening: bool,
        playing_file: Option<&str>,
    ) -> std::io::Result<bool> {
        if same_screening {
            return Ok(false);
        }
        let before = self.pending.len();
        if let Some(movie) = self.active_movie.take() {
            self.push("Movie ended", movie)?;
        }
        if let Some(file) = playing_file {
            let movie = ChatMovie::new(root, file);
            self.push("Movie started", movie.clone())?;
            self.active_movie = Some(movie);
        }
        Ok(self.pending.len() != before)
    }

    fn push(&mut self, label: &str, movie: ChatMovie) -> std::io::Result<()> {
        let mut key = [0; 16];
        getrandom::fill(&mut key).map_err(|error| std::io::Error::other(error.to_string()))?;
        self.pending.push(MovieNotice {
            key: hex::encode(key),
            timestamp_ms: now_ms(),
            label: label.to_owned(),
            movie,
        });
        Ok(())
    }

    // The playlist saves pending notices with the playback change. A restart can
    // retry delivery even if SQLite already committed the previous attempt.
    pub(crate) fn deliver(&mut self, root: &FsPath, after: i64) -> rusqlite::Result<Vec<Value>> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = open_chat_db(root)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for notice in &self.pending {
            tx.execute(
                "INSERT INTO chat_messages (timestamp_ms,name,text,movie_event_id,movie_file) VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(movie_event_id) WHERE movie_event_id IS NOT NULL DO NOTHING",
                params![notice.timestamp_ms, notice.label, notice.movie.title, notice.key, notice.movie.file],
            )?;
        }
        // Include any viewer message already saved while its sender is waiting
        // for the room lock, so live chat follows the same order as history.
        let lines = read_chat_range(&tx, after, i64::MAX, -1)?;
        tx.commit()?;
        self.pending.clear();
        Ok(lines)
    }
}

pub(crate) fn open_chat_db(root: &FsPath) -> rusqlite::Result<Connection> {
    let db = Connection::open(root.join("config/chat.sqlite3"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}
pub(crate) const DEFAULT_GUEST_COLOR: &str = "#cad3e1";
const DEFAULT_HOST_COLOR: &str = "#eac17b";
pub(crate) fn valid_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}
pub(crate) fn color_identity(host: bool, client_id: &str) -> String {
    if host {
        "host".to_string()
    } else {
        format!("guest:{client_id}")
    }
}
pub(crate) fn color_for(root: &FsPath, identity: &str, host: bool) -> String {
    open_chat_db(root)
        .ok()
        .and_then(|db| {
            db.query_row(
                "SELECT color FROM chat_colors WHERE identity=?1",
                params![identity],
                |row| row.get::<_, String>(0),
            )
            .ok()
        })
        .filter(|s| valid_color(s))
        .unwrap_or_else(|| {
            if host {
                DEFAULT_HOST_COLOR
            } else {
                DEFAULT_GUEST_COLOR
            }
            .to_owned()
        })
}
pub(crate) fn save_color(root: &FsPath, identity: &str, color: &str) -> rusqlite::Result<()> {
    let db = open_chat_db(root)?;
    db.execute("INSERT INTO chat_colors(identity,color) VALUES (?1,?2) ON CONFLICT(identity) DO UPDATE SET color=excluded.color",
        params![identity, color])?;
    Ok(())
}
pub(crate) fn initialize_chat(root: &FsPath) -> rusqlite::Result<()> {
    let db = open_chat_db(root)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS chat_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp_ms INTEGER NOT NULL,
            name TEXT NOT NULL,
            text TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_colors (
            identity TEXT PRIMARY KEY,
            color TEXT NOT NULL
        );",
    )?;
    crate::emotes::initialize(&db)?;
    // Backwards-compatible migration, preserving all previous chat messages.
    for (column, ddl) in [
        (
            "emotes",
            "ALTER TABLE chat_messages ADD COLUMN emotes TEXT NOT NULL DEFAULT '{}'",
        ),
        (
            "color",
            "ALTER TABLE chat_messages ADD COLUMN color TEXT NOT NULL DEFAULT '#cad3e1'",
        ),
        (
            "host",
            "ALTER TABLE chat_messages ADD COLUMN host INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "movie_event_id",
            "ALTER TABLE chat_messages ADD COLUMN movie_event_id TEXT",
        ),
        (
            "movie_file",
            "ALTER TABLE chat_messages ADD COLUMN movie_file TEXT",
        ),
    ] {
        let exists: i64 = db.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('chat_messages') WHERE name=?1",
            params![column],
            |row| row.get(0),
        )?;
        if exists == 0 {
            db.execute_batch(ddl)?;
        }
    }
    db.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS chat_movie_events
         ON chat_messages(movie_event_id) WHERE movie_event_id IS NOT NULL",
    )?;
    Ok(())
}
pub(crate) fn store_chat(
    connection: &mut Connection,
    name: &str,
    text: &str,
    color: &str,
    host: bool,
) -> rusqlite::Result<Value> {
    let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let images = crate::emotes::message_images(&db, text, true)?;
    let timestamp_ms = now_ms();
    db.prepare_cached(
        "INSERT INTO chat_messages (timestamp_ms,name,text,color,host,emotes) VALUES (?1,?2,?3,?4,?5,?6)",
    )?.execute(params![timestamp_ms, name, text, color, host as i32, images.to_string()])?;
    let id = db.last_insert_rowid();
    db.commit()?;
    Ok(json!({"type":"chat", "id":id, "emotes":images,
        "timestamp_ms":timestamp_ms, "name":name, "text":text,"color":color,"host":host}))
}
pub(crate) fn read_chat(root: &FsPath, before: i64, limit: usize) -> rusqlite::Result<Vec<Value>> {
    let db = open_chat_db(root)?;
    read_chat_range(&db, i64::MIN, before, limit as i64)
}
fn read_chat_range(
    db: &Connection,
    after: i64,
    before: i64,
    limit: i64,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT id,timestamp_ms,name,text,color,host,emotes,movie_file FROM chat_messages
        WHERE id > ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![after, before, limit], |row| {
        let id: i64 = row.get(0)?;
        let timestamp_ms: i64 = row.get(1)?;
        let name: String = row.get(2)?;
        let text: String = row.get(3)?;
        let color: String = row.get(4)?;
        let host: i32 = row.get(5)?;
        let images:Value = serde_json::from_str(&row.get::<_,String>(6)?).unwrap_or(Value::Null);
        let mut line = json!({"type":"chat", "emotes":images, "id":id,"timestamp_ms":timestamp_ms,
            "name":name, "text":text,"color":if valid_color(&color){color}else{DEFAULT_GUEST_COLOR.to_owned()},"host":host!=0});
        if let Some(file) = row.get::<_, Option<String>>(7)? {
            line["movie_event"] = json!({"file":file,"title":text});
            if text.is_empty() {
                line["text"] = file.into();
            }
        }
        Ok(line)
    })?;
    let mut result = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    result.reverse();
    Ok(result)
}
#[derive(Deserialize)]
pub(crate) struct ChatPage {
    before: Option<i64>,
}
pub(crate) async fn chat_history(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(page): Query<ChatPage>,
) -> Response {
    if role(&headers, &s).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let root = s.root.clone();
    let before = page.before.unwrap_or(i64::MAX);
    match tokio::task::spawn_blocking(move || read_chat(&root, before, 100)).await {
        Ok(Ok(messages)) => Json(json!({"messages":messages})).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
