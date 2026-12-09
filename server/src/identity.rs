use crate::{
    AppState,
    auth::{
        acquire_login_slot, current_host_username, origin_ok, role, set_cookie, sign_in_busy,
        too_many,
    },
    chat::open_chat_db,
    login_limit::Principal,
};
use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::Path,
    time::Instant,
};
use subtle::ConstantTimeEq;

const COOKIE: &str = "rudelguck_viewer";
const ACCOUNT_COOKIE: &str = "rudelguck_account";
const ACCOUNT_AGE: i64 = 31_536_000;
const PASSWORD_ITERATIONS: u32 = 600_000;

fn signature(key: &[u8], id: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("valid HMAC key");
    mac.update(b"rudelguck viewer identity v1:");
    mac.update(id.as_bytes());
    mac
}

fn cookie_value(key: &[u8], id: &str) -> String {
    let tag = hex::encode(signature(key, id).finalize().into_bytes());
    format!("{id}.{tag}")
}

fn derive_password(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut hash = [0_u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut hash);
    hash
}

pub(crate) fn hash_password(password: &str, salt: &[u8]) -> [u8; 32] {
    derive_password(password, salt, PASSWORD_ITERATIONS)
}

pub(crate) fn verify_password(password: &str, salt: &[u8], hash: &[u8]) -> bool {
    derive_password(password, salt, PASSWORD_ITERATIONS)
        .as_slice()
        .ct_eq(hash)
        .into()
}

pub(crate) fn viewer_id(headers: &HeaderMap, s: &AppState) -> Option<String> {
    let token = cookie(headers, COOKIE)?;
    let (id, tag) = token.split_once('.')?;
    if id.len() != 48 || tag.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    signature(&s.viewer_cookie_key, id)
        .verify_slice(&hex::decode(tag).ok()?)
        .ok()?;
    Some(id.into())
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then_some(value)
        })
}

pub(crate) fn account_session(headers: &HeaderMap) -> Option<String> {
    let token = cookie(headers, ACCOUNT_COOKIE)?;
    (token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| crate::sessions::session_id(token))
}

pub(crate) fn set_account_cookie(headers: &HeaderMap, response: &mut Response, token: &str) {
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(headers, ACCOUNT_COOKIE, token, ACCOUNT_AGE),
    );
}

pub(crate) fn clear_account_cookies(headers: &HeaderMap, response: &mut Response) {
    for name in [ACCOUNT_COOKIE, COOKIE] {
        response
            .headers_mut()
            .append(header::SET_COOKIE, set_cookie(headers, name, "", 0));
    }
}

fn new_account_token() -> rusqlite::Result<String> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(hex::encode(random))
}

fn insert_session(db: &rusqlite::Connection, viewer: &str, token: &str) -> rusqlite::Result<()> {
    let now = crate::schedule::now_ms() / 1000;
    db.execute("DELETE FROM viewer_sessions WHERE expires <= ?1", [now])?;
    db.execute(
        "INSERT INTO viewer_sessions (id, viewer, expires) VALUES (?1, ?2, ?3)",
        params![
            crate::sessions::session_id(token),
            viewer,
            now + ACCOUNT_AGE
        ],
    )?;
    Ok(())
}

pub(crate) fn start_account_session(
    root: &Path,
    credential: &Credential,
) -> rusqlite::Result<Option<String>> {
    let mut db = open_chat_db(root)?;
    let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current = transaction
        .query_row(
            "SELECT 1 FROM viewer_accounts WHERE viewer = ?1 AND salt = ?2 AND hash = ?3",
            params![credential.viewer, credential.salt, credential.hash],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !current {
        return Ok(None);
    }
    let token = new_account_token()?;
    insert_session(&transaction, &credential.viewer, &token)?;
    transaction.commit()?;
    Ok(Some(token))
}

pub(crate) fn revoke_account_session(root: &Path, id: &str) -> rusqlite::Result<()> {
    open_chat_db(root)?.execute("DELETE FROM viewer_sessions WHERE id = ?1", [id])?;
    Ok(())
}

pub(crate) struct Account {
    pub(crate) name: String,
    pub(crate) cohost: bool,
}

impl Account {
    pub(crate) fn role(&self) -> &'static str {
        if self.cohost { "cohost" } else { "viewer" }
    }
}

pub(crate) fn account(
    root: &Path,
    viewer: &str,
    session: &str,
) -> rusqlite::Result<Option<Account>> {
    open_chat_db(root)?
        .query_row(
            "SELECT COALESCE(NULLIF(names.name, ''), names.name_key), roles.viewer IS NOT NULL
         FROM viewer_sessions sessions
         JOIN viewer_names names ON names.viewer = sessions.viewer
         LEFT JOIN viewer_cohosts roles ON roles.viewer = sessions.viewer
         LEFT JOIN viewer_moderation moderation ON moderation.viewer = sessions.viewer
         WHERE sessions.id = ?1 AND sessions.viewer = ?2 AND sessions.expires > ?3
           AND moderation.action IS NOT 'ban'",
            params![session, viewer, crate::schedule::now_ms() / 1000],
            |row| {
                Ok(Account {
                    name: row.get(0)?,
                    cohost: row.get(1)?,
                })
            },
        )
        .optional()
}

pub(crate) fn ensure_viewer_cookie(headers: &HeaderMap, s: &AppState, response: &mut Response) {
    if viewer_id(headers, s).is_some() {
        return;
    }
    let mut bytes = [0u8; 24];
    if getrandom::fill(&mut bytes).is_err() {
        return;
    }
    set_viewer_cookie(headers, s, response, &hex::encode(bytes));
}

pub(crate) fn set_viewer_cookie(
    headers: &HeaderMap,
    s: &AppState,
    response: &mut Response,
    id: &str,
) {
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(
            headers,
            COOKIE,
            &cookie_value(&s.viewer_cookie_key, id),
            31_536_000,
        ),
    );
}

pub(crate) fn load_cookie_key(root: &Path) -> io::Result<[u8; 32]> {
    let path = root.join("config/viewer-cookie.key");
    match fs::read(&path) {
        Ok(key) => key
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid viewer cookie key")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut key = [0; 32];
            getrandom::fill(&mut key)
                .map_err(|_| io::Error::other("Could not generate viewer cookie key"))?;
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(path)?;
            file.write_all(&key)?;
            file.sync_all()?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn initialize(root: &Path) -> rusqlite::Result<()> {
    let db = open_chat_db(root)?;
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS viewer_names (
            name_key TEXT PRIMARY KEY NOT NULL,
            viewer TEXT UNIQUE NOT NULL,
            name TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS viewer_moderation (
            viewer TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            action TEXT NOT NULL CHECK(action IN ('ban', 'shadowban'))
        );
        CREATE TABLE IF NOT EXISTS viewer_accounts (
            viewer TEXT PRIMARY KEY NOT NULL,
            salt BLOB NOT NULL,
            hash BLOB NOT NULL,
            updated_at INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS viewer_sessions (
            id TEXT PRIMARY KEY NOT NULL,
            viewer TEXT NOT NULL,
            expires INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS viewer_sessions_viewer ON viewer_sessions(viewer);
        CREATE TABLE IF NOT EXISTS viewer_cohosts (
            viewer TEXT PRIMARY KEY NOT NULL
        );
    ",
    )?;
    // Backwards-compatible migration for reservations created before display names were stored.
    let has_name = {
        let mut statement = db.prepare("PRAGMA table_info(viewer_names)")?;
        let mut rows = statement.query([])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            if row.get::<_, String>(1)? == "name" {
                found = true;
                break;
            }
        }
        found
    };
    if !has_name {
        db.execute(
            "ALTER TABLE viewer_names ADD COLUMN name TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    // Accounts created before the registration page existed only have a password
    // update timestamp. Treat that as the best available creation time.
    if !has_column(&db, "viewer_accounts", "created_at")? {
        db.execute(
            "ALTER TABLE viewer_accounts ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    db.execute(
        "UPDATE viewer_accounts SET created_at = updated_at WHERE created_at = 0",
        [],
    )?;
    Ok(())
}

fn has_column(db: &rusqlite::Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

pub(crate) fn name_owner(root: &Path, name: &str) -> rusqlite::Result<Option<String>> {
    open_chat_db(root)?
        .query_row(
            "SELECT viewer FROM viewer_names WHERE name_key = ?1",
            [name_key(name)],
            |row| row.get(0),
        )
        .optional()
}

pub(crate) fn action(root: &Path, viewer: &str) -> rusqlite::Result<Option<String>> {
    open_chat_db(root)?
        .query_row(
            "SELECT action FROM viewer_moderation WHERE viewer = ?1",
            [viewer],
            |row| row.get(0),
        )
        .optional()
}

pub(crate) struct Credential {
    pub(crate) viewer: String,
    pub(crate) name: String,
    pub(crate) salt: Vec<u8>,
    pub(crate) hash: Vec<u8>,
}

pub(crate) fn credential(root: &Path, key: &str) -> rusqlite::Result<Option<Credential>> {
    open_chat_db(root)?
        .query_row(
            "SELECT names.viewer, names.name, accounts.salt, accounts.hash
             FROM viewer_names names
             JOIN viewer_accounts accounts ON accounts.viewer = names.viewer
             WHERE names.name_key = ?1",
            [key],
            |row| {
                let name: String = row.get(1)?;
                Ok(Credential {
                    viewer: row.get(0)?,
                    name: if name.is_empty() {
                        key.to_string()
                    } else {
                        name
                    },
                    salt: row.get(2)?,
                    hash: row.get(3)?,
                })
            },
        )
        .optional()
}

pub(crate) fn has_password(root: &Path, viewer: &str) -> rusqlite::Result<bool> {
    Ok(open_chat_db(root)?
        .query_row(
            "SELECT 1 FROM viewer_accounts WHERE viewer = ?1",
            [viewer],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) async fn reserve_name(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(false) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(viewer) = viewer_id(&headers, &s) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let room = s.room.lock().await;
    let signed_in = account_session(&headers).is_some_and(|session| {
        account(&s.root, &viewer, &session).is_ok_and(|account| account.is_some())
    });
    let Some(member) = room
        .members
        .values()
        .find(|m| m.viewer.as_deref() == Some(&viewer))
    else {
        return (
            StatusCode::CONFLICT,
            "Join the room before reserving a nickname",
        )
            .into_response();
    };
    if member.moderation.as_deref() == Some("ban") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let key = name_key(&member.name);
    if key == name_key(&current_host_username(&s))
        || key == "guest"
        || room
            .members
            .values()
            .any(|other| other.viewer.as_deref() == Some(&viewer) && name_key(&other.name) != key)
    {
        return (
            StatusCode::CONFLICT,
            "Use one nickname across your open tabs",
        )
            .into_response();
    }
    let result = open_chat_db(&s.root).and_then(|db| {
        db.execute(
            "INSERT INTO viewer_names (name_key, viewer, name) VALUES (?1, ?2, ?3)
         ON CONFLICT(viewer) DO UPDATE SET name_key = excluded.name_key, name = excluded.name
         WHERE ?4 OR NOT EXISTS (SELECT 1 FROM viewer_accounts WHERE viewer = excluded.viewer)",
            params![key, viewer, &member.name, signed_in],
        )
    });
    match result {
        Ok(0) => (
            StatusCode::CONFLICT,
            "Sign in with your password to change your reserved nickname",
        )
            .into_response(),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => (StatusCode::CONFLICT, "Could not reserve that nickname").into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct PasswordUpdate {
    password: String,
    current_password: Option<String>,
}

pub(crate) async fn set_password(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<PasswordUpdate>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(false) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(viewer) = viewer_id(&headers, &s) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let password = input.password;
    let length = password.chars().count();
    if length < 8 {
        return (StatusCode::BAD_REQUEST, "Use at least 8 characters").into_response();
    }
    if length > 128 {
        return (StatusCode::BAD_REQUEST, "Use at most 128 characters").into_response();
    }
    let principal = Principal::Viewer(viewer.clone());
    let client = s.client_addresses.key(peer, &headers);
    if let Some(retry) = s.login_limiter.check_principal(&principal, Instant::now()) {
        return too_many(retry);
    }
    let (name, key) = {
        let room = s.room.lock().await;
        let Some(member) = room
            .members
            .values()
            .find(|m| m.viewer.as_deref() == Some(&viewer))
        else {
            return (
                StatusCode::CONFLICT,
                "Join the room before setting a password",
            )
                .into_response();
        };
        if member.moderation.as_deref() == Some("ban") {
            return StatusCode::FORBIDDEN.into_response();
        }
        let key = name_key(&member.name);
        if key == name_key(&current_host_username(&s)) || key == "guest" {
            return (
                StatusCode::CONFLICT,
                "Choose a nickname before setting a password",
            )
                .into_response();
        }
        if room
            .members
            .values()
            .any(|other| other.viewer.as_deref() == Some(&viewer) && name_key(&other.name) != key)
        {
            return (
                StatusCode::CONFLICT,
                "Use one nickname across your open tabs",
            )
                .into_response();
        }
        match name_owner(&s.root, &member.name) {
            Ok(Some(owner)) if owner != viewer => {
                return (StatusCode::CONFLICT, "That nickname is already reserved").into_response();
            }
            Ok(_) => {}
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
        (member.name.clone(), key)
    };
    let registered = match has_password(&s.root, &viewer) {
        Ok(registered) => registered,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let existing = if registered {
        match open_chat_db(&s.root).and_then(|db| {
            db.query_row(
                "SELECT salt, hash FROM viewer_accounts WHERE viewer = ?1",
                [&viewer],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
        }) {
            Ok(existing) => Some(existing),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        None
    };
    let current = input.current_password.unwrap_or_default();
    if registered && current.is_empty() {
        return (StatusCode::UNAUTHORIZED, "Current password is incorrect").into_response();
    }
    let now = Instant::now();
    if let Some(retry) = s.login_limiter.check_principal(&principal, now) {
        return too_many(retry);
    }
    if let Some(retry) = s.login_limiter.take_client(client, now) {
        return too_many(retry);
    }
    if let Some(retry) = s.login_limiter.take_password_change(&viewer, now) {
        return too_many(retry);
    }
    let Some(permit) = acquire_login_slot(s.viewer_login_gate.clone()).await else {
        return sign_in_busy();
    };
    if let Some(retry) = s.login_limiter.check_principal(&principal, Instant::now()) {
        return too_many(retry);
    }
    let prepared = tokio::task::spawn_blocking(move || {
        if let Some((salt, hash)) = &existing
            && !verify_password(&current, salt, hash)
        {
            return Ok::<_, ()>(None);
        }
        let mut salt = [0_u8; 16];
        if getrandom::fill(&mut salt).is_err() {
            return Err(());
        }
        Ok(Some((salt, hash_password(&password, &salt), existing)))
    })
    .await;
    let (salt, hash, existing) = match prepared {
        Ok(Ok(Some(prepared))) => {
            s.login_limiter.finish(principal, false, Instant::now());
            drop(permit);
            prepared
        }
        Ok(Ok(None)) => {
            s.login_limiter.finish(principal, true, Instant::now());
            drop(permit);
            return (StatusCode::UNAUTHORIZED, "Current password is incorrect").into_response();
        }
        _ => {
            drop(permit);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let _room = s.room.lock().await;
    if key == name_key(&current_host_username(&s)) {
        return (StatusCode::CONFLICT, "That nickname is already reserved").into_response();
    }
    let result = open_chat_db(&s.root).and_then(|mut db| {
        let transaction = db.transaction()?;
        transaction.execute(
            "INSERT INTO viewer_names (name_key, viewer, name) VALUES (?1, ?2, ?3)
             ON CONFLICT(viewer) DO UPDATE SET name_key = excluded.name_key, name = excluded.name",
            params![key, viewer, name],
        )?;
        let updated = if let Some((old_salt, old_hash)) = existing {
            transaction.execute(
                "UPDATE viewer_accounts SET salt = ?1, hash = ?2, updated_at = ?3
                 WHERE viewer = ?4 AND salt = ?5 AND hash = ?6",
                params![
                    salt.as_slice(),
                    hash.as_slice(),
                    crate::schedule::now_ms(),
                    viewer,
                    old_salt,
                    old_hash
                ],
            )?
        } else {
            transaction.execute(
                "INSERT INTO viewer_accounts (viewer, salt, hash, updated_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)
                 ON CONFLICT(viewer) DO NOTHING",
                params![
                    viewer,
                    salt.as_slice(),
                    hash.as_slice(),
                    crate::schedule::now_ms()
                ],
            )?
        };
        if updated == 0 {
            return Ok(None);
        }
        transaction.execute("DELETE FROM viewer_sessions WHERE viewer = ?1", [&viewer])?;
        let token = new_account_token()?;
        insert_session(&transaction, &viewer, &token)?;
        transaction.commit()?;
        Ok(Some(token))
    });
    match result {
        Ok(Some(token)) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            set_account_cookie(&headers, &mut response, &token);
            response
        }
        Ok(None) => (
            StatusCode::CONFLICT,
            "Password already set. Reload and try again",
        )
            .into_response(),
        Err(error) if is_constraint_violation(&error) => {
            (StatusCode::CONFLICT, "That nickname is already reserved").into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::ConstraintViolation)
}

#[derive(Deserialize)]
pub(crate) struct ModerationUpdate {
    viewer: String,
    action: String,
}

#[derive(Deserialize)]
pub(crate) struct RoleUpdate {
    viewer: String,
    cohost: bool,
}

pub(crate) async fn update_role(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(update): Json<RoleUpdate>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let _room = s.room.lock().await;
    let result = open_chat_db(&s.root).and_then(|db| {
        if update.cohost {
            db.execute(
                "INSERT INTO viewer_cohosts (viewer)
                 SELECT viewer FROM viewer_accounts WHERE viewer = ?1
                 ON CONFLICT(viewer) DO UPDATE SET viewer = excluded.viewer",
                [&update.viewer],
            )
        } else {
            db.execute(
                "DELETE FROM viewer_cohosts WHERE viewer = ?1",
                [&update.viewer],
            )
        }
    });
    match result {
        Ok(0) if update.cohost => {
            (StatusCode::NOT_FOUND, "Viewer account not found").into_response()
        }
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(crate) async fn moderation_list(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let room = s.room.lock().await;
    let result = (|| {
        let mut viewers = std::collections::BTreeMap::new();
        for member in room.members.values() {
            if let Some(id) = &member.viewer {
                viewers.insert(
                    id.clone(),
                    json!({"viewer":id,"name":member.name,"action":"","registered":false,"cohost":false}),
                );
            }
        }
        let db = open_chat_db(&s.root)?;
        let mut statement = db.prepare("SELECT viewer,name,action FROM viewer_moderation")?;
        for row in statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })? {
            let (id, name, action) = row?;
            viewers.insert(
                id.clone(),
                json!({"viewer":id,"name":name,"action":action,"registered":false,"cohost":false}),
            );
        }
        let mut statement = db.prepare(
            "SELECT accounts.viewer, COALESCE(NULLIF(names.name, ''), names.name_key), roles.viewer IS NOT NULL
             FROM viewer_accounts accounts
             JOIN viewer_names names ON names.viewer = accounts.viewer
             LEFT JOIN viewer_cohosts roles ON roles.viewer = accounts.viewer"
        )?;
        for row in statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })? {
            let (id, name, cohost) = row?;
            let viewer = viewers
                .entry(id.clone())
                .or_insert_with(|| json!({"viewer":id,"action":""}));
            viewer["name"] = json!(name);
            viewer["registered"] = json!(true);
            viewer["cohost"] = json!(cohost);
        }
        Ok::<_, rusqlite::Error>(viewers.into_values().collect::<Vec<_>>())
    })();
    match result {
        Ok(viewers) => Json(viewers).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(crate) async fn registered_users(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let online = {
        let room = s.room.lock().await;
        room.members
            .values()
            .filter_map(|member| member.viewer.clone())
            .collect::<HashSet<_>>()
    };
    match registered_user_rows(&s.root, &online) {
        Ok(users) => Json(users).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn registered_user_rows(root: &Path, online: &HashSet<String>) -> rusqlite::Result<Vec<Value>> {
    let db = open_chat_db(root)?;
    let mut statement = db.prepare(
        "SELECT accounts.viewer, COALESCE(NULLIF(names.name, ''), names.name_key),
                roles.viewer IS NOT NULL, COALESCE(moderation.action, ''), accounts.created_at
         FROM viewer_accounts accounts
         JOIN viewer_names names ON names.viewer = accounts.viewer
         LEFT JOIN viewer_cohosts roles ON roles.viewer = accounts.viewer
         LEFT JOIN viewer_moderation moderation ON moderation.viewer = accounts.viewer
         ORDER BY names.name_key",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
        ))
    })?;
    let mut users = Vec::new();
    for row in rows {
        let (viewer, name, cohost, action, registered_at) = row?;
        users.push(json!({
            "name": name,
            "cohost": cohost,
            "action": action,
            "online": online.contains(&viewer),
            "registered_at": registered_at,
        }));
    }
    Ok(users)
}

pub(crate) async fn moderate(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(update): Json<ModerationUpdate>,
) -> Response {
    if !origin_ok(&headers) || role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let _chat = s.chat_lock.lock().await;
    let mut room = s.room.lock().await;
    let result = (|| {
        let db = open_chat_db(&s.root)?;
        match update.action.as_str() {
            "" => db.execute(
                "DELETE FROM viewer_moderation WHERE viewer = ?1",
                [&update.viewer],
            ),
            "ban" | "shadowban" => {
                let name = room
                    .members
                    .values()
                    .find(|m| m.viewer.as_deref() == Some(&update.viewer))
                    .map(|m| m.name.clone())
                    .or(db
                        .query_row(
                            "SELECT name FROM viewer_moderation WHERE viewer = ?1
                             UNION ALL
                             SELECT COALESCE(NULLIF(name, ''), name_key) FROM viewer_names
                             JOIN viewer_accounts USING (viewer) WHERE viewer = ?1
                             LIMIT 1",
                            [&update.viewer],
                            |row| row.get(0),
                        )
                        .optional()?);
                let Some(name) = name else { return Ok(0) };
                db.execute("INSERT INTO viewer_moderation(viewer,name,action) VALUES (?1,?2,?3)
                            ON CONFLICT(viewer) DO UPDATE SET name=excluded.name,action=excluded.action",
                           params![update.viewer, name, update.action])
            }
            _ => Ok(0),
        }
    })();
    match result {
        Ok(0) => StatusCode::BAD_REQUEST.into_response(),
        Ok(_) => {
            for member in room
                .members
                .values_mut()
                .filter(|member| member.viewer.as_deref() == Some(&update.viewer))
            {
                member.moderation = (!update.action.is_empty()).then(|| update.action.clone());
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{derive_password, initialize, open_chat_db, registered_user_rows};
    use crate::tests::scratch;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn registered_users_lists_accounts_with_roles_and_presence() {
        let root = scratch("registered-users");
        initialize(&root).unwrap();
        open_chat_db(&root)
            .unwrap()
            .execute_batch(
                "INSERT INTO viewer_names(name_key,viewer,name) VALUES
                   ('alice','alice-id','Alice'),
                   ('bob','bob-id','Bob');
                 INSERT INTO viewer_accounts(viewer,salt,hash,updated_at,created_at) VALUES
                   ('alice-id',X'01',X'02',2000,1000),
                   ('bob-id',X'03',X'04',4000,3000);
                 INSERT INTO viewer_cohosts(viewer) VALUES ('alice-id');
                 INSERT INTO viewer_moderation(viewer,name,action) VALUES ('bob-id','Bob','shadowban');",
            )
            .unwrap();
        let online = HashSet::from(["alice-id".to_owned()]);
        assert_eq!(
            registered_user_rows(&root, &online).unwrap(),
            vec![
                json!({"name":"Alice","cohost":true,"action":"","online":true,"registered_at":1000}),
                json!({"name":"Bob","cohost":false,"action":"shadowban","online":false,"registered_at":3000}),
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn initialize_backfills_creation_times_for_existing_accounts() {
        let root = scratch("account-created-at");
        open_chat_db(&root)
            .unwrap()
            .execute_batch(
                "CREATE TABLE viewer_accounts (
                   viewer TEXT PRIMARY KEY NOT NULL,
                   salt BLOB NOT NULL,
                   hash BLOB NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 INSERT INTO viewer_accounts(viewer,salt,hash,updated_at)
                 VALUES ('old-account',X'01',X'02',1234);",
            )
            .unwrap();
        initialize(&root).unwrap();
        let created_at: i64 = open_chat_db(&root)
            .unwrap()
            .query_row(
                "SELECT created_at FROM viewer_accounts WHERE viewer = 'old-account'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(created_at, 1234);
        initialize(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn password_derivation_is_salted_and_deterministic() {
        let salt = [7_u8; 16];
        let hash = derive_password("correct horse", &salt, 1);
        assert_eq!(hash, derive_password("correct horse", &salt, 1));
        assert_ne!(hash, derive_password("correct horse", &[8_u8; 16], 1));
        assert_ne!(hash, derive_password("wrong horse", &salt, 1));
    }
}
