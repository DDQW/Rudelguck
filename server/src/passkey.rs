use crate::AppState;
use crate::auth::{current_host_username, origin_ok, role, set_cookie, too_many};
use crate::chat::open_chat_db;
use crate::sessions::HOST_COOKIE_AGE;
use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::params;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use webauthn_rs::prelude::*;

const CEREMONY_COOKIE: &str = "rudelguck_passkey";
const CEREMONY_AGE: i64 = 300;
const CEREMONY_TTL: Duration = Duration::from_secs(300);
const MAX_CEREMONIES: usize = 128;
const MAX_PASSKEYS: usize = 8;
const PASSKEY_ONLY_FILE: &str = "config/host-passkey-only.txt";
const USER_ID_FILE: &str = "config/host-passkey-user-id.txt";

pub(crate) struct Passkeys {
    webauthn: Option<Webauthn>,
    user_id: Option<Uuid>,
    ceremonies: Mutex<Ceremonies>,
}

struct Ceremonies {
    entries: HashMap<String, CeremonyEntry>,
}

struct CeremonyEntry {
    state: Ceremony,
    expires: Instant,
}

enum Ceremony {
    Register(PasskeyRegistration),
    Authenticate(PasskeyAuthentication),
}

struct StoredPasskey {
    id: String,
    passkey: Passkey,
    name: String,
    created_at: i64,
    last_used_at: Option<i64>,
}

impl Passkeys {
    pub(crate) fn disabled() -> Self {
        Self {
            webauthn: None,
            user_id: None,
            ceremonies: Mutex::new(Ceremonies::default()),
        }
    }

    pub(crate) fn from_env(root: &FsPath) -> io::Result<Self> {
        let rp_id = env::var("RUDELGUCK_WEBAUTHN_RP_ID").ok();
        let origin = env::var("RUDELGUCK_WEBAUTHN_ORIGIN").ok();
        let (rp_id, origin) = match (rp_id, origin) {
            (None, None) => {
                if required(root) {
                    eprintln!(
                        "passkey: host passkey-only is enabled but WebAuthn is not configured; remove config/host-passkey-only.txt to restore password sign-in"
                    );
                }
                return Ok(Self::disabled());
            }
            (Some(rp_id), Some(origin)) => (rp_id, origin),
            _ => {
                return Err(invalid(
                    "set both RUDELGUCK_WEBAUTHN_RP_ID and RUDELGUCK_WEBAUTHN_ORIGIN, or neither",
                ));
            }
        };
        let rp_id = rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
        if rp_id.is_empty() || rp_id.contains("://") || rp_id.contains('/') || rp_id.contains(':') {
            return Err(invalid(
                "RUDELGUCK_WEBAUTHN_RP_ID must be a hostname, not a URL",
            ));
        }
        let origin = Url::parse(&origin).map_err(|error| invalid(&error.to_string()))?;
        if origin.path() != "/" || origin.query().is_some() || origin.fragment().is_some() {
            return Err(invalid(
                "RUDELGUCK_WEBAUTHN_ORIGIN must be a scheme and host, without a path",
            ));
        }
        if origin.scheme() != "https" && origin.host_str() != Some("localhost") {
            return Err(invalid(
                "RUDELGUCK_WEBAUTHN_ORIGIN must use HTTPS (localhost is allowed for development)",
            ));
        }
        let webauthn = WebauthnBuilder::new(&rp_id, &origin)
            .map_err(|error| invalid(&error.to_string()))?
            .rp_name("Rudelguck")
            .build()
            .map_err(|error| invalid(&error.to_string()))?;
        initialize_db(root).map_err(io::Error::other)?;
        let user_id = load_user_id(root)?;
        Ok(Self {
            webauthn: Some(webauthn),
            user_id: Some(user_id),
            ceremonies: Mutex::new(Ceremonies::default()),
        })
    }

    pub(crate) fn configured(&self) -> bool {
        self.webauthn.is_some()
    }

    pub(crate) fn available(&self, root: &FsPath) -> bool {
        self.configured()
            && match count_passkeys(root) {
                Ok(count) => count > 0,
                Err(error) => {
                    eprintln!("passkey: could not count stored passkeys: {error}");
                    false
                }
            }
    }

    fn webauthn(&self) -> Option<&Webauthn> {
        self.webauthn.as_ref()
    }

    fn user_id(&self) -> Option<Uuid> {
        self.user_id
    }

    fn store_ceremony(&self, state: Ceremony, now: Instant) -> io::Result<String> {
        self.ceremonies
            .lock()
            .expect("passkey ceremony lock poisoned")
            .insert(state, now)
    }

    fn take_ceremony(&self, id: &str, now: Instant) -> Option<Ceremony> {
        self.ceremonies
            .lock()
            .expect("passkey ceremony lock poisoned")
            .take(id, now)
    }
}

impl Default for Ceremonies {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

impl Ceremonies {
    fn sweep(&mut self, now: Instant) {
        self.entries.retain(|_, entry| entry.expires > now);
    }

    fn insert(&mut self, state: Ceremony, now: Instant) -> io::Result<String> {
        self.sweep(now);
        if self.entries.len() >= MAX_CEREMONIES {
            if let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&key);
            }
        }
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let id = hex::encode(random);
        self.entries.insert(
            id.clone(),
            CeremonyEntry {
                state,
                expires: now + CEREMONY_TTL,
            },
        );
        Ok(id)
    }

    fn take(&mut self, id: &str, now: Instant) -> Option<Ceremony> {
        self.sweep(now);
        self.entries.remove(id).map(|entry| entry.state)
    }
}

pub(crate) fn required(root: &FsPath) -> bool {
    fs::read_to_string(root.join(PASSKEY_ONLY_FILE))
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

fn set_required(root: &FsPath, require: bool) -> io::Result<()> {
    let path = root.join(PASSKEY_ONLY_FILE);
    if !require {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    fs::create_dir_all(root.join("config"))?;
    let temporary = root.join("config/host-passkey-only.txt.tmp");
    fs::write(&temporary, "1\n")?;
    fs::rename(temporary, path)
}

fn load_user_id(root: &FsPath) -> io::Result<Uuid> {
    let path = root.join(USER_ID_FILE);
    match fs::read_to_string(&path) {
        Ok(value) => Uuid::parse_str(value.trim())
            .map_err(|_| invalid("config/host-passkey-user-id.txt is not a valid UUID")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let id = Uuid::new_v4();
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(path)?;
            writeln!(file, "{id}")?;
            file.sync_all()?;
            Ok(id)
        }
        Err(error) => Err(error),
    }
}

fn initialize_db(root: &FsPath) -> rusqlite::Result<()> {
    open_chat_db(root)?.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_passkeys (
            credential_id TEXT PRIMARY KEY NOT NULL,
            passkey BLOB NOT NULL,
            name TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER
        );",
    )?;
    Ok(())
}

fn count_passkeys(root: &FsPath) -> rusqlite::Result<usize> {
    let count: i64 =
        open_chat_db(root)?
            .query_row("SELECT COUNT(*) FROM host_passkeys", [], |row| row.get(0))?;
    Ok(count.max(0) as usize)
}

fn load_passkeys(root: &FsPath) -> rusqlite::Result<Vec<StoredPasskey>> {
    let db = open_chat_db(root)?;
    let mut statement = db.prepare(
        "SELECT credential_id, passkey, name, created_at, last_used_at
         FROM host_passkeys ORDER BY created_at",
    )?;
    let mut rows = statement.query([])?;
    let mut passkeys = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let encoded: Vec<u8> = row.get(1)?;
        let name: String = row.get(2)?;
        let created_at: i64 = row.get(3)?;
        let last_used_at: Option<i64> = row.get(4)?;
        match serde_cbor_2::from_slice::<Passkey>(&encoded) {
            Ok(passkey) => passkeys.push(StoredPasskey {
                id,
                passkey,
                name,
                created_at,
                last_used_at,
            }),
            Err(error) => eprintln!("passkey: skipping unreadable credential {id}: {error}"),
        }
    }
    Ok(passkeys)
}

fn insert_passkey(root: &FsPath, passkey: &Passkey, name: &str) -> rusqlite::Result<bool> {
    let id = hex::encode(passkey.cred_id().as_slice());
    let encoded = serde_cbor_2::to_vec(passkey)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let changed = open_chat_db(root)?.execute(
        "INSERT OR IGNORE INTO host_passkeys
            (credential_id, passkey, name, created_at, last_used_at)
         VALUES (?1, ?2, ?3, ?4, NULL)",
        params![id, encoded, name, crate::schedule::now_ms()],
    )?;
    Ok(changed > 0)
}

fn update_passkey(root: &FsPath, id: &str, passkey: &Passkey) -> rusqlite::Result<()> {
    let encoded = serde_cbor_2::to_vec(passkey)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    open_chat_db(root)?.execute(
        "UPDATE host_passkeys SET passkey = ?1, last_used_at = ?2 WHERE credential_id = ?3",
        params![encoded, crate::schedule::now_ms(), id],
    )?;
    Ok(())
}

fn remove_passkey(root: &FsPath, id: &str) -> rusqlite::Result<bool> {
    let changed =
        open_chat_db(root)?.execute("DELETE FROM host_passkeys WHERE credential_id = ?1", [id])?;
    Ok(changed > 0)
}

fn ceremony_id(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| part.trim().strip_prefix("rudelguck_passkey="))
}

fn set_ceremony_cookie(headers: &HeaderMap, response: &mut Response, id: &str) {
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(headers, CEREMONY_COOKIE, id, CEREMONY_AGE),
    );
}

fn clear_ceremony_cookie(headers: &HeaderMap, response: &mut Response) {
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(headers, CEREMONY_COOKIE, "", 0),
    );
}

fn passkey_name(value: Option<&str>) -> String {
    let name: String = value
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(40)
        .collect();
    if name.is_empty() {
        "Passkey".to_owned()
    } else {
        name
    }
}

fn passkey_error(message: &'static str, error: impl std::fmt::Display) -> Response {
    eprintln!("passkey: {message}: {error}");
    (StatusCode::BAD_REQUEST, message).into_response()
}

fn server_error(message: &'static str, error: impl std::fmt::Display) -> Response {
    eprintln!("passkey: {message}: {error}");
    (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn unauthorized_with_clear(headers: &HeaderMap) -> Response {
    let mut response = (StatusCode::UNAUTHORIZED, "Passkey sign-in failed").into_response();
    clear_ceremony_cookie(headers, &mut response);
    response
}

pub(crate) async fn methods(State(s): State<AppState>) -> Response {
    no_store(
        Json(json!({
            "passkeys": s.passkeys.available(&s.root),
            "required": required(&s.root)
        }))
        .into_response(),
    )
}

pub(crate) async fn admin_list(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let required = required(&s.root);
    if !s.passkeys.configured() {
        return no_store(
            Json(json!({
                "configured": false,
                "required": required,
                "max": MAX_PASSKEYS,
                "passkeys": []
            }))
            .into_response(),
        );
    }
    match load_passkeys(&s.root) {
        Ok(passkeys) => no_store(
            Json(json!({
                "configured": true,
                "required": required,
                "max": MAX_PASSKEYS,
                "passkeys": passkeys.iter().map(|entry| json!({
                    "id": entry.id,
                    "name": entry.name,
                    "created_at": entry.created_at,
                    "last_used_at": entry.last_used_at
                })).collect::<Vec<_>>()
            }))
            .into_response(),
        ),
        Err(error) => server_error("Could not load passkeys", error),
    }
}

pub(crate) async fn registration_options(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(webauthn) = s.passkeys.webauthn() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not configured",
        )
            .into_response();
    };
    let Some(user_id) = s.passkeys.user_id() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not configured",
        )
            .into_response();
    };
    let existing = match load_passkeys(&s.root) {
        Ok(passkeys) => passkeys,
        Err(error) => return server_error("Could not load passkeys", error),
    };
    if existing.len() >= MAX_PASSKEYS {
        return (
            StatusCode::CONFLICT,
            "Remove a passkey before adding another",
        )
            .into_response();
    }
    let exclude = existing
        .iter()
        .map(|entry| entry.passkey.cred_id().clone())
        .collect::<Vec<_>>();
    let host = current_host_username(&s);
    let (options, state) =
        match webauthn.start_passkey_registration(user_id, &host, &host, Some(exclude)) {
            Ok(options) => options,
            Err(error) => return server_error("Could not start passkey registration", error),
        };
    let ceremony = match s
        .passkeys
        .store_ceremony(Ceremony::Register(state), Instant::now())
    {
        Ok(id) => id,
        Err(error) => return server_error("Could not start passkey registration", error),
    };
    let mut response = no_store(Json(options).into_response());
    set_ceremony_cookie(&headers, &mut response, &ceremony);
    response
}

#[derive(Deserialize)]
pub(crate) struct FinishRegistration {
    name: Option<String>,
    credential: RegisterPublicKeyCredential,
}

pub(crate) async fn registration_finish(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<FinishRegistration>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(ceremony) =
        ceremony_id(&headers).and_then(|id| s.passkeys.take_ceremony(id, Instant::now()))
    else {
        return (StatusCode::BAD_REQUEST, "Passkey registration expired").into_response();
    };
    let Ceremony::Register(state) = ceremony else {
        return (StatusCode::BAD_REQUEST, "Passkey registration expired").into_response();
    };
    let Some(webauthn) = s.passkeys.webauthn() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not configured",
        )
            .into_response();
    };
    let passkey = match webauthn.finish_passkey_registration(&input.credential, &state) {
        Ok(passkey) => passkey,
        Err(error) => return passkey_error("Passkey registration failed", error),
    };
    match count_passkeys(&s.root) {
        Ok(count) if count >= MAX_PASSKEYS => {
            return (
                StatusCode::CONFLICT,
                "Remove a passkey before adding another",
            )
                .into_response();
        }
        Ok(_) => {}
        Err(error) => return server_error("Could not load passkeys", error),
    }
    let name = passkey_name(input.name.as_deref());
    match insert_passkey(&s.root, &passkey, &name) {
        Ok(true) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            clear_ceremony_cookie(&headers, &mut response);
            response
        }
        Ok(false) => (StatusCode::CONFLICT, "That passkey is already registered").into_response(),
        Err(error) => server_error("Could not save passkey", error),
    }
}

pub(crate) async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let id = id.to_ascii_lowercase();
    if id.is_empty() || id.len() % 2 != 0 || hex::decode(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "Invalid passkey").into_response();
    }
    if required(&s.root) {
        match count_passkeys(&s.root) {
            Ok(count) if count <= 1 => {
                return (
                    StatusCode::CONFLICT,
                    "Disable passkey-only sign-in before removing the last passkey",
                )
                    .into_response();
            }
            Ok(_) => {}
            Err(error) => return server_error("Could not load passkeys", error),
        }
    }
    match remove_passkey(&s.root, &id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => server_error("Could not remove passkey", error),
    }
}

#[derive(Deserialize)]
pub(crate) struct Policy {
    require: bool,
}

pub(crate) async fn policy(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Policy>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if input.require {
        match load_passkeys(&s.root) {
            Ok(passkeys) if !passkeys.is_empty() => {}
            Ok(_) => {
                return (
                    StatusCode::CONFLICT,
                    "Add a passkey before requiring passkey sign-in",
                )
                    .into_response();
            }
            Err(error) => return server_error("Could not load passkeys", error),
        }
    }
    match set_required(&s.root, input.require) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => server_error("Could not save passkey policy", error),
    }
}

pub(crate) async fn revoke_all(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let sessions = s.host_sessions.clone();
    match tokio::task::spawn_blocking(move || sessions.revoke_all()).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => server_error("Could not revoke host sessions", error),
        Err(error) => server_error("Could not revoke host sessions", error),
    }
}

pub(crate) async fn login_options(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(webauthn) = s.passkeys.webauthn() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not configured",
        )
            .into_response();
    };
    let client = s.client_addresses.key(peer, &headers);
    if let Some(retry) = s.login_limiter.take_passkey(client, Instant::now()) {
        return too_many(retry);
    }
    let passkeys = match load_passkeys(&s.root) {
        Ok(passkeys) => passkeys,
        Err(error) => return server_error("Could not load passkeys", error),
    };
    if passkeys.is_empty() {
        return (StatusCode::CONFLICT, "No passkeys are registered").into_response();
    }
    let credentials = passkeys
        .iter()
        .map(|entry| entry.passkey.clone())
        .collect::<Vec<_>>();
    let (options, state) = match webauthn.start_passkey_authentication(&credentials) {
        Ok(options) => options,
        Err(error) => return server_error("Could not start passkey sign-in", error),
    };
    let ceremony = match s
        .passkeys
        .store_ceremony(Ceremony::Authenticate(state), Instant::now())
    {
        Ok(id) => id,
        Err(error) => return server_error("Could not start passkey sign-in", error),
    };
    let mut response = no_store(Json(options).into_response());
    set_ceremony_cookie(&headers, &mut response, &ceremony);
    response
}

#[derive(Deserialize)]
pub(crate) struct FinishAuthentication {
    credential: PublicKeyCredential,
}

pub(crate) async fn login_finish(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<FinishAuthentication>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let client = s.client_addresses.key(peer, &headers);
    if let Some(retry) = s.login_limiter.take_passkey(client, Instant::now()) {
        return too_many(retry);
    }
    let Some(ceremony) =
        ceremony_id(&headers).and_then(|id| s.passkeys.take_ceremony(id, Instant::now()))
    else {
        return unauthorized_with_clear(&headers);
    };
    let Ceremony::Authenticate(state) = ceremony else {
        return unauthorized_with_clear(&headers);
    };
    let Some(webauthn) = s.passkeys.webauthn() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not configured",
        )
            .into_response();
    };
    let result = match webauthn.finish_passkey_authentication(&input.credential, &state) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("passkey: sign-in failed: {error}");
            return unauthorized_with_clear(&headers);
        }
    };
    let id = hex::encode(result.cred_id().as_slice());
    let stored = match load_passkeys(&s.root) {
        Ok(passkeys) => passkeys.into_iter().find(|entry| entry.id == id),
        Err(error) => return server_error("Could not load passkeys", error),
    };
    let Some(stored) = stored else {
        return unauthorized_with_clear(&headers);
    };
    let mut passkey = stored.passkey;
    if passkey.update_credential(&result).is_none() {
        return unauthorized_with_clear(&headers);
    }
    if let Err(error) = update_passkey(&s.root, &id, &passkey) {
        return server_error("Could not update passkey", error);
    }
    let sessions = s.host_sessions.clone();
    let token = match tokio::task::spawn_blocking(move || sessions.create()).await {
        Ok(Ok(token)) => token,
        _ => return server_error("Could not start a host session", "session creation failed"),
    };
    let mut response = no_store(
        Json(json!({"role":"host", "username":current_host_username(&s)})).into_response(),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&headers, "rudelguck_session", &token, HOST_COOKIE_AGE),
    );
    clear_ceremony_cookie(&headers, &mut response);
    response
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkey_only_policy_is_a_simple_reversible_file() {
        let root = crate::tests::scratch("passkey-policy");
        assert!(!required(&root));
        set_required(&root, true).unwrap();
        assert!(required(&root));
        set_required(&root, false).unwrap();
        assert!(!required(&root));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn passkey_names_are_short_and_have_a_fallback() {
        assert_eq!(passkey_name(None), "Passkey");
        assert_eq!(passkey_name(Some("  MacBook  ")), "MacBook");
        assert_eq!(passkey_name(Some("\u{7}bad\u{7}")), "bad");
        assert_eq!(passkey_name(Some(&"x".repeat(80))).chars().count(), 40);
    }

    #[test]
    fn disabled_passkeys_are_not_available() {
        let root = crate::tests::scratch("passkey-disabled");
        let passkeys = Passkeys::disabled();
        assert!(!passkeys.configured());
        assert!(!passkeys.available(&root));
        fs::remove_dir_all(root).unwrap();
    }
}
