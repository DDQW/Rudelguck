use crate::login_limit::Principal;
use crate::sessions::{HOST_COOKIE_AGE, session_id};
use crate::{AppState, identity};
use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const LOGIN_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LOGIN_NAME_CHARS: usize = 64;

pub(crate) fn too_many(retry: Duration) -> Response {
    let seconds = retry.as_secs_f64().ceil().max(1.0) as u64;
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        "Too many attempts. Try again later.",
    )
        .into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&seconds.to_string()).expect("valid Retry-After"),
    );
    response
}

pub(crate) fn sign_in_busy() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        "Sign-in is busy. Try again.",
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

pub(crate) async fn acquire_login_slot(gate: Arc<Semaphore>) -> Option<OwnedSemaphorePermit> {
    tokio::time::timeout(LOGIN_QUEUE_TIMEOUT, gate.acquire_owned())
        .await
        .ok()?
        .ok()
}

fn invalid_credentials() -> Response {
    (StatusCode::UNAUTHORIZED, "Invalid credentials").into_response()
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies
        .split(';')
        .find_map(|part| part.trim().strip_prefix("rudelguck_session="))
}

pub(crate) fn host_session_id(token: &str, s: &AppState) -> Option<String> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let id = session_id(token);
    s.host_sessions.valid(&id).then_some(id)
}

pub(crate) fn role(headers: &HeaderMap, s: &AppState) -> Option<bool> {
    let token = session_cookie(headers)?;
    if token == s.guest_token.as_ref() {
        let viewer = crate::identity::viewer_id(headers, s)?;
        (crate::identity::action(&s.root, &viewer).ok()?.as_deref() != Some("ban")).then_some(false)
    } else {
        host_session_id(token, s).map(|_| true)
    }
}

fn session_cookie_header(headers: &HeaderMap, token: &str, max_age: i64) -> HeaderValue {
    set_cookie(headers, "rudelguck_session", token, max_age)
}

pub(crate) fn set_cookie(
    headers: &HeaderMap,
    name: &str,
    token: &str,
    max_age: i64,
) -> HeaderValue {
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == "https")
        || headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("https://"));
    let security = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{security}"
    ))
    .expect("validated session token")
}

pub(crate) fn origin_ok(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") || authority.is_empty() || authority.contains('/') {
        return false;
    }
    if authority.eq_ignore_ascii_case(host) {
        return true;
    }
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let origin_authority = authority.strip_suffix(default_port).unwrap_or(authority);
    let host_authority = host.strip_suffix(default_port).unwrap_or(host);
    origin_authority.eq_ignore_ascii_case(host_authority)
}
pub(crate) fn current_host_username(s: &AppState) -> String {
    let name = std::fs::read_to_string(s.root.join("config/host-username.txt"))
        .unwrap_or_else(|_| s.host_username.to_string());
    let name = name.trim();
    if !name.is_empty() && name.chars().count() <= 24 && !name.chars().any(char::is_control) {
        name.to_string()
    } else {
        s.host_username.to_string()
    }
}

#[derive(Deserialize)]
pub(crate) struct UsernameUpdate {
    username: String,
}
pub(crate) async fn update_host_username(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<UsernameUpdate>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let name = input.username.trim();
    if name.is_empty() || name.chars().count() > 24 || name.chars().any(char::is_control) {
        return (StatusCode::BAD_REQUEST, "Username must be 1-24 characters").into_response();
    }
    let _room = s.room.lock().await;
    match identity::name_owner(&s.root, name) {
        Ok(Some(_)) => {
            return (StatusCode::CONFLICT, "That nickname is already reserved").into_response();
        }
        Ok(None) => {}
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    let path = s.root.join("config/host-username.txt");
    let tmp = s.root.join("config/host-username.txt.tmp");
    if let Err(error) = std::fs::write(&tmp, format!("{name}\n")) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    Json(json!({"username":name})).into_response()
}
#[derive(Deserialize)]
pub(crate) struct Login {
    token: Option<String>,
    username: Option<String>,
    password: Option<String>,
}
pub(crate) async fn login(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let host_username = current_host_username(&s);
    let Login {
        token,
        username,
        password,
    } = input;
    if username
        .as_ref()
        .is_some_and(|value| value.chars().count() > MAX_LOGIN_NAME_CHARS)
    {
        return invalid_credentials();
    }
    let host_key = identity::name_key(&host_username);
    let named_host = username
        .as_deref()
        .is_some_and(|value| identity::name_key(value) == host_key);
    let guest = !named_host && token.as_deref() == Some(s.guest_token.as_ref());
    if named_host && crate::passkey::required(&s.root) {
        return (StatusCode::FORBIDDEN, "Host sign-in requires a passkey").into_response();
    }

    let mut viewer_login = None;
    let (host, token) = if named_host {
        let Some(password) = password else {
            return invalid_credentials();
        };
        let principal = Principal::Host;
        let client = s.client_addresses.key(peer, &headers);
        let now = Instant::now();
        if let Some(retry) = s.login_limiter.check_principal(&principal, now) {
            return too_many(retry);
        }
        if let Some(retry) = s.login_limiter.take_client(client, now) {
            return too_many(retry);
        }
        let Some(permit) = acquire_login_slot(s.host_login_gate.clone()).await else {
            return sign_in_busy();
        };
        // Re-check after queuing: another request may have failed while this
        // one waited for the single verification slot.
        if let Some(retry) = s.login_limiter.check_principal(&principal, Instant::now()) {
            return too_many(retry);
        }
        let salt = s.host_password_salt.clone();
        let hash = s.host_password_hash;
        let verified = tokio::task::spawn_blocking(move || {
            crate::identity::verify_password(&password, &salt, &hash)
        })
        .await;
        match verified {
            Ok(true) => {
                s.login_limiter.finish(principal, false, Instant::now());
                drop(permit);
                let sessions = s.host_sessions.clone();
                match tokio::task::spawn_blocking(move || sessions.create()).await {
                    Ok(Ok(token)) => (true, token),
                    _ => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Could not start a host session",
                        )
                            .into_response();
                    }
                }
            }
            Ok(false) => {
                s.login_limiter.finish(principal, true, Instant::now());
                drop(permit);
                return invalid_credentials();
            }
            Err(_) => {
                drop(permit);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not start a host session",
                )
                    .into_response();
            }
        }
    } else if guest {
        (false, s.guest_token.to_string())
    } else if let (Some(username), Some(password)) = (username, password) {
        let key = crate::identity::name_key(&username);
        let principal = Principal::Name(key.clone());
        let client = s.client_addresses.key(peer, &headers);
        let now = Instant::now();
        if let Some(retry) = s.login_limiter.check_principal(&principal, now) {
            return too_many(retry);
        }
        if let Some(retry) = s.login_limiter.take_client(client, now) {
            return too_many(retry);
        }
        let Some(permit) = acquire_login_slot(s.viewer_login_gate.clone()).await else {
            return sign_in_busy();
        };
        if let Some(retry) = s.login_limiter.check_principal(&principal, Instant::now()) {
            return too_many(retry);
        }
        let root = s.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let Some(credential) = crate::identity::credential(&root, &key)? else {
                // Keep unknown nicknames close in cost to a real password check.
                crate::identity::hash_password(&password, &[0_u8; 16]);
                return Ok(None);
            };
            if !crate::identity::verify_password(&password, &credential.salt, &credential.hash) {
                return Ok(None);
            }
            Ok::<_, rusqlite::Error>(Some(credential))
        })
        .await;
        let credential = match result {
            Ok(Ok(Some(credential))) => {
                s.login_limiter.finish(principal, false, Instant::now());
                drop(permit);
                credential
            }
            Ok(Ok(None)) => {
                s.login_limiter.finish(principal, true, Instant::now());
                drop(permit);
                return invalid_credentials();
            }
            _ => {
                drop(permit);
                return (StatusCode::INTERNAL_SERVER_ERROR, "Could not sign in").into_response();
            }
        };
        match crate::identity::action(&s.root, &credential.viewer) {
            Ok(Some(action)) if action == "ban" => {
                return (StatusCode::FORBIDDEN, "This viewer is banned from the room")
                    .into_response();
            }
            Ok(_) => {}
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
        let account_token = match identity::start_account_session(&s.root, &credential) {
            Ok(Some(token)) => token,
            Ok(None) => return (StatusCode::UNAUTHORIZED, "Invalid credentials").into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        viewer_login = Some((credential.viewer, credential.name, account_token));
        (false, s.guest_token.to_string())
    } else {
        return invalid_credentials();
    };
    let max_age = if host { HOST_COOKIE_AGE } else { 604_800 };
    let mut response = if host {
        Json(json!({"role":"host", "username":host_username})).into_response()
    } else if let Some((_, name, _)) = &viewer_login {
        Json(json!({"role":"viewer", "username":name, "registered":true})).into_response()
    } else {
        Json(json!({"role":"viewer", "username":""})).into_response()
    };
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header(&headers, &token, max_age),
    );
    if !host {
        if let Some((viewer, _, account_token)) = &viewer_login {
            crate::identity::set_viewer_cookie(&headers, &s, &mut response, viewer);
            identity::set_account_cookie(&headers, &mut response, account_token);
        } else {
            crate::identity::ensure_viewer_cookie(&headers, &s, &mut response);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{host_fixture, scratch};

    fn origin_headers(origin: &str, host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        headers
    }

    #[test]
    fn origin_check_normalizes_default_ports() {
        assert!(origin_ok(&origin_headers(
            "https://example.com",
            "example.com"
        )));
        assert!(origin_ok(&origin_headers(
            "https://example.com",
            "example.com:443"
        )));
        assert!(origin_ok(&origin_headers(
            "https://example.com:443",
            "example.com"
        )));
        assert!(origin_ok(&origin_headers(
            "https://example.com:8443",
            "example.com:8443"
        )));
        assert!(!origin_ok(&origin_headers(
            "https://example.com:8443",
            "example.com"
        )));
        assert!(!origin_ok(&origin_headers(
            "https://example.com:80",
            "example.com"
        )));
        assert!(!origin_ok(&origin_headers(
            "https://evil.example",
            "example.com"
        )));
        assert!(origin_ok(&HeaderMap::new()));
    }

    #[tokio::test]
    async fn passkey_only_host_login_rejects_the_password_path() {
        let root = scratch("login-passkey-only");
        std::fs::write(root.join("config/host-passkey-only.txt"), "1\n").unwrap();
        let (state, _) = host_fixture(&root);

        let response = login(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()),
            HeaderMap::new(),
            Json(Login {
                token: None,
                username: Some("Host".into()),
                password: Some("not-the-password".into()),
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_blocked_host_login_returns_retry_after_before_hashing() {
        let root = scratch("login-throttle");
        let (state, _) = host_fixture(&root);
        for _ in 0..6 {
            state
                .login_limiter
                .finish(Principal::Host, true, Instant::now());
        }

        let response = login(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()),
            HeaderMap::new(),
            Json(Login {
                token: None,
                username: Some("  hOsT  ".into()),
                password: Some("not-the-password".into()),
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(header::RETRY_AFTER).is_some());
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub(crate) async fn logout(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(id) = session_cookie(&headers).and_then(|token| host_session_id(token, &s)) {
        let sessions = s.host_sessions.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || sessions.revoke(&id)).await,
            Ok(Ok(()))
        ) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the host session",
            )
                .into_response();
        }
    }
    let account_session = identity::account_session(&headers);
    if let Some(id) = &account_session {
        // Serialize revocation with in-room playback changes.
        let _room = s.room.lock().await;
        if identity::revoke_account_session(&s.root, id).is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not revoke the account session",
            )
                .into_response();
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, session_cookie_header(&headers, "", 0));
    if account_session.is_some()
        || identity::viewer_id(&headers, &s)
            .is_some_and(|viewer| identity::has_password(&s.root, &viewer).unwrap_or(false))
    {
        identity::clear_account_cookies(&headers, &mut response);
    }
    response
}

pub(crate) async fn guest_join(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if role(&headers, &s) == Some(true) {
        return Json(json!({"role":"host"})).into_response();
    }
    let mut response = Json(json!({"role":"viewer"})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header(&headers, &s.guest_token, 604_800),
    );
    crate::identity::ensure_viewer_cookie(&headers, &s, &mut response);
    response
}

pub(crate) async fn whoami(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let token = session_cookie(&headers);
    if token.is_none() || token == Some(s.guest_token.as_ref()) {
        let viewer = identity::viewer_id(&headers, &s);
        if let Some((viewer, session)) = viewer.as_deref().zip(identity::account_session(&headers))
        {
            match identity::account(&s.root, viewer, &session) {
                Ok(Some(account)) => {
                    let mut response = Json(
                        json!({"role":account.role(), "username":account.name, "registered":true}),
                    )
                    .into_response();
                    response.headers_mut().insert(
                        header::SET_COOKIE,
                        session_cookie_header(&headers, &s.guest_token, 604_800),
                    );
                    identity::set_viewer_cookie(&headers, &s, &mut response, viewer);
                    return response;
                }
                Ok(None) => {}
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        if token.is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let registered =
            viewer.is_some_and(|viewer| identity::has_password(&s.root, &viewer).unwrap_or(false));
        let mut response =
            Json(json!({"role":"viewer", "username":"", "registered":registered})).into_response();
        crate::identity::ensure_viewer_cookie(&headers, &s, &mut response);
        return response;
    }
    let Some((token, id)) =
        token.and_then(|token| host_session_id(token, &s).map(|id| (token, id)))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let sessions = s.host_sessions.clone();
    let renewed = tokio::task::spawn_blocking(move || sessions.renew(&id)).await;
    let mut response =
        Json(json!({"role":"host", "username":current_host_username(&s)})).into_response();
    if matches!(renewed, Ok(Ok(true))) {
        response.headers_mut().insert(
            header::SET_COOKIE,
            session_cookie_header(&headers, token, HOST_COOKIE_AGE),
        );
    }
    response
}

pub(crate) async fn invite(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if role(&headers, &s) != Some(true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(json!({"invite":s.guest_token.as_ref()})).into_response()
}
