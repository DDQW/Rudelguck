use crate::{
    AppState,
    auth::{origin_ok, role},
    chat::open_chat_db,
    identity::{action, viewer_id},
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use image::{AnimationDecoder, ImageFormat, ImageReader, codecs::gif::GifDecoder};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Cursor};

pub(crate) const MAX_BYTES: usize = 1024 * 1024;
const MAX_DIMENSION: u32 = 960;
type Error = (StatusCode, &'static str);
const DB_ERROR: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Could not access emotes.",
);
const BAD_IMAGE: Error = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "Choose a valid GIF or PNG up to 960 × 960 pixels.",
);

pub fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS emotes (
        id INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, code TEXT NOT NULL,
        mime TEXT NOT NULL, image BLOB NOT NULL, active INTEGER NOT NULL DEFAULT 1,
        used INTEGER NOT NULL DEFAULT 0
    );
    CREATE UNIQUE INDEX IF NOT EXISTS emotes_owner_code ON emotes(owner,code) WHERE active=1;
    CREATE INDEX IF NOT EXISTS emotes_shared_code ON emotes(code,id) WHERE active=1;",
    )
}

fn owner(s: &AppState, headers: &HeaderMap) -> Result<String, Error> {
    match role(headers, s) {
        Some(true) => Ok("host".into()),
        Some(false) => {
            viewer_id(headers, s).ok_or((StatusCode::UNAUTHORIZED, "Join the room first."))
        }
        None => Err((StatusCode::UNAUTHORIZED, "Join the room first.")),
    }
}

fn validate_image(bytes: &[u8]) -> Result<&'static str, Error> {
    let format = image::guess_format(bytes).map_err(|_| BAD_IMAGE)?;
    if !matches!(format, ImageFormat::Gif | ImageFormat::Png) {
        return Err(BAD_IMAGE);
    }
    let (w, h) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| BAD_IMAGE)?;
    if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
        return Err(BAD_IMAGE);
    }
    if format == ImageFormat::Gif {
        let frames = GifDecoder::new(Cursor::new(bytes))
            .map_err(|_| BAD_IMAGE)?
            .into_frames();
        let mut count = 0;
        for frame in frames {
            count += 1;
            if count > 300 || count * u64::from(w) * u64::from(h) > 32_000_000 {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "This animation is too long. Choose a shorter GIF.",
                ));
            }
            frame.map_err(|_| BAD_IMAGE)?;
        }
        if count == 0 {
            return Err(BAD_IMAGE);
        }
        Ok("image/gif")
    } else {
        ImageReader::with_format(Cursor::new(bytes), format)
            .decode()
            .map_err(|_| BAD_IMAGE)?;
        Ok("image/png")
    }
}

pub async fn list(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, Error> {
    let owner = owner(&s, &headers)?;
    let db = open_chat_db(&s.root).map_err(|_| DB_ERROR)?;
    let emotes = room_emotes(&db, &owner).map_err(|_| DB_ERROR)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(emotes)).into_response())
}

fn room_emotes(db: &Connection, owner: &str) -> rusqlite::Result<BTreeMap<String, Value>> {
    let mut stmt = db.prepare(
        "SELECT id,code,owner=?1,min(id) OVER (PARTITION BY code) FROM emotes WHERE active=1",
    )?;
    stmt.query_map([owner], |r| {
        let id = r.get::<_, i64>(0)?;
        let code = r.get::<_, String>(1)?;
        let owned = r.get::<_, bool>(2)?;
        // Older personal collections could contain the same shortcode.
        let code = if id == r.get::<_, i64>(3)? {
            code
        } else {
            format!("{code}~{id}")
        };
        Ok((code, json!({"id":id,"owned":owned})))
    })?
    .collect()
}

pub async fn upload(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(code): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, Error> {
    if !origin_ok(&headers) {
        return Err((StatusCode::FORBIDDEN, "Invalid origin."));
    }
    let owner = owner(&s, &headers)?;
    if owner != "host" && action(&s.root, &owner).map_err(|_| DB_ERROR)?.is_some() {
        return Err((StatusCode::FORBIDDEN, "You cannot add room emotes."));
    }
    if code.is_empty()
        || code.len() > 24
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use 1–24 letters, numbers, underscores or hyphens.",
        ));
    }
    let root = s.root.clone();
    let item = tokio::task::spawn_blocking(move || {
        let mime = validate_image(&body)?;
        let mut db = open_chat_db(&root).map_err(|_| DB_ERROR)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DB_ERROR)?;
        let (count, duplicate): (usize, bool) = tx
            .query_row(
                "SELECT (SELECT count(*) FROM emotes WHERE owner=?1 AND active=1),
                    EXISTS(SELECT 1 FROM emotes WHERE code=?2 AND active=1)",
                params![owner, code],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| DB_ERROR)?;
        if duplicate {
            return Err((
                StatusCode::CONFLICT,
                "This shortcode is already used in the room.",
            ));
        }
        if count >= 50 {
            return Err((
                StatusCode::CONFLICT,
                "Your emote list is full. Remove an emote to add another.",
            ));
        }
        let total: usize = tx
            .query_row(
                "SELECT coalesce(sum(length(image)),0) FROM emotes",
                [],
                |row| row.get(0),
            )
            .map_err(|_| DB_ERROR)?;
        if total + body.len() > 256 * MAX_BYTES {
            return Err((
                StatusCode::INSUFFICIENT_STORAGE,
                "Room emote storage is full.",
            ));
        }
        tx.execute(
            "INSERT INTO emotes(owner,code,mime,image) VALUES(?1,?2,?3,?4)",
            params![owner, code, mime, body.as_ref()],
        )
        .map_err(|_| DB_ERROR)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(|_| DB_ERROR)?;
        Ok(Json(json!({"code":code,"id":id})))
    })
    .await
    .map_err(|_| DB_ERROR)??;
    s.room
        .lock()
        .await
        .broadcast(&json!({"type":"emotes_changed"}));
    Ok(item)
}

pub async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<StatusCode, Error> {
    if !origin_ok(&headers) {
        return Err((StatusCode::FORBIDDEN, "Invalid origin."));
    }
    let owner = owner(&s, &headers)?;
    {
        let mut db = open_chat_db(&s.root).map_err(|_| DB_ERROR)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DB_ERROR)?;
        let deleted = tx
            .execute(
                "DELETE FROM emotes WHERE id=?1 AND owner=?2 AND used=0 AND active=1",
                params![id, owner],
            )
            .map_err(|_| DB_ERROR)?;
        let retired = tx
            .execute(
                "UPDATE emotes SET active=0 WHERE id=?1 AND owner=?2 AND active=1",
                params![id, owner],
            )
            .map_err(|_| DB_ERROR)?;
        if deleted + retired == 0 {
            return Err((StatusCode::NOT_FOUND, "Unknown emote."));
        }
        tx.commit().map_err(|_| DB_ERROR)?;
    }
    s.room
        .lock()
        .await
        .broadcast(&json!({"type":"emotes_changed"}));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn image_file(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, Error> {
    owner(&s, &headers)?;
    let db = open_chat_db(&s.root).map_err(|_| DB_ERROR)?;
    let (mime, data): (String, Vec<u8>) = db
        .query_row("SELECT mime,image FROM emotes WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(|_| DB_ERROR)?
        .ok_or((StatusCode::NOT_FOUND, "Unknown emote."))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        data,
    )
        .into_response())
}

pub fn message_images(db: &Connection, text: &str, persist: bool) -> rusqlite::Result<Value> {
    let mut images = serde_json::Map::new();
    let mut tokens = text.split(':');
    tokens.next();
    if let Some(mut token) = tokens.next() {
        let mut find = db.prepare_cached(
            "SELECT id FROM emotes WHERE code=?1 AND active=1 AND (?2 IS NULL OR id=?2)
             ORDER BY id LIMIT 1",
        )?;
        for next in tokens {
            let (code, id) = match token.split_once('~') {
                Some((code, id)) => (code, id.parse::<i64>().ok()),
                None => (token, None),
            };
            if !code.is_empty()
                && (!token.contains('~') || id.is_some())
                && let Some(id) = find
                    .query_row(params![code, id], |row| row.get::<_, i64>(0))
                    .optional()?
            {
                images.insert(token.to_owned(), json!(id));
                if persist {
                    db.execute("UPDATE emotes SET used=1 WHERE id=?1 AND used=0", [id])?;
                }
            }
            token = next;
        }
    }
    Ok(Value::Object(images))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_size_limit_applies_to_both_dimensions() {
        for (width, height, expected) in [
            (960, 960, Ok("image/png")),
            (961, 120, Err(BAD_IMAGE)),
            (120, 961, Err(BAD_IMAGE)),
        ] {
            let mut png = Cursor::new(Vec::new());
            image::GrayImage::new(width, height)
                .write_to(&mut png, ImageFormat::Png)
                .unwrap();
            assert_eq!(validate_image(png.get_ref()), expected);
        }
    }

    #[test]
    fn shared_catalog_resolves_every_active_emote_even_with_legacy_duplicates() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db.execute_batch(
            "INSERT INTO emotes(owner,code,mime,image,active) VALUES
                ('first','wave','image/png',X'01',1),
                ('second','wave','image/png',X'02',1),
                ('second','retired','image/png',X'03',0);",
        )
        .unwrap();

        let catalog = room_emotes(&db, "second").unwrap();
        assert_eq!(
            json!(catalog),
            json!({
                "wave":{"id":1,"owned":false}, "wave~2":{"id":2,"owned":true}
            })
        );
        assert_eq!(
            message_images(&db, ":wave: :wave~2: :retired: :wave~3:", true).unwrap(),
            json!({"wave":1,"wave~2":2}),
        );
        let used: i64 = db
            .query_row("SELECT sum(used) FROM emotes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(used, 2);
    }
}
