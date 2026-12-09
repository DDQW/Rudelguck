use crate::{
    browser::{client_id, local_set},
    diagnostics, passkeys,
    player::{
        apply_state, apply_target, browser_time, clear_loaded_media, clear_target, observe_clock,
        reset_clock, reset_player_load, set_dailymotion_player,
    },
    state::Ui,
};
use leptos::prelude::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;
use web_sys::{CloseEvent, Event, MessageEvent, WebSocket};

thread_local! {
    static SOCKET: RefCell<Option<SocketHandle>> = const { RefCell::new(None) };
}
struct SocketHandle {
    ws: WebSocket,
    _open: Closure<dyn FnMut(Event)>,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _close: Closure<dyn FnMut(CloseEvent)>,
}
impl Drop for SocketHandle {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}
pub(crate) fn send(v: Value) {
    send_value(&v);
}

fn send_value(value: &Value) -> bool {
    SOCKET.with_borrow(|slot| {
        slot.as_ref().is_some_and(|handle| {
            handle.ws.ready_state() == WebSocket::OPEN
                && handle.ws.send_with_str(&value.to_string()).is_ok()
        })
    })
}

pub(crate) fn send_chat(ui: Ui, draft: String, text: String) -> bool {
    let request_id = ui
        .chat
        .receipts
        .get_untracked()
        .then(|| ui.chat.request_id());
    let mut message = json!({"type":"chat", "text":text});
    if let Some(request_id) = request_id {
        message["request_id"] = request_id.into();
    }
    if !send_value(&message) {
        ui.status
            .set("Could not send message. Try again when connected.".into());
        return false;
    }
    if let Some(request_id) = request_id {
        ui.chat.pending(request_id, draft, text);
    }
    true
}

pub(crate) fn disconnect(ui: Ui) {
    ui.chat.interrupted();
    SOCKET.with(|slot| {
        slot.borrow_mut().take();
    });
}
pub(crate) fn reconnect(nickname: String, ui: Ui) {
    let active_socket = SOCKET.with_borrow(|slot| {
        slot.as_ref().is_some_and(|handle| {
            matches!(
                handle.ws.ready_state(),
                WebSocket::CONNECTING | WebSocket::OPEN
            )
        })
    });
    if ui.logged_read.get_untracked()
        && !ui.name_needed.get_untracked()
        && !nickname.is_empty()
        && !active_socket
        && let Err(error) = connect(nickname, ui)
    {
        ui.status.set(error);
    }
}
pub(crate) fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}
fn connect(nickname: String, ui: Ui) -> Result<(), String> {
    let window = web_sys::window().ok_or("No browser window")?;
    let location = window.location();
    let proto = if location.protocol().map_err(|_| "Bad page URL")? == "https:" {
        "wss"
    } else {
        "ws"
    };
    let url = format!(
        "{}://{}/ws",
        proto,
        location.host().map_err(|_| "Bad host")?
    );
    let ws = WebSocket::new(&url).map_err(|_| "WebSocket connection failed")?;
    let opener = ws.clone();
    let name_on_open = nickname.clone();
    let open = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
        let _ = opener.send_with_str(&json!({"type":"join", "name":name_on_open, "client_id":client_id(), "clock_sync":true, "compact_seeks":true, "host_library_only":true, "profile":diagnostics::profile(&window)}).to_string());
        let _ =
            opener.send_with_str(&json!({"type":"sync", "client_time":browser_time()}).to_string());
    });
    let message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        let received = browser_time();
        let Some(raw) = event.data().as_string() else {
            return;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        match value["type"].as_str().unwrap_or("") {
            "welcome" => {
                ui.emote_revision.update(|revision| *revision += 1);
                ui.connected.set(true);
                ui.status.set(String::new());
                ui.role
                    .set(value["role"].as_str().unwrap_or("viewer").into());
                if let Some(room_name) = value["room_name"].as_str() {
                    ui.room_name.set(room_name.to_string());
                }
                if let Some(color) = value["color"].as_str() {
                    ui.color.set(color.to_string());
                }
                let history = match value["history"].take() {
                    Value::Array(lines) => lines,
                    _ => Vec::new(),
                };
                ui.chat_loading.set(false);
                ui.chat_cursor_write
                    .set(history.first().and_then(|line| line["id"].as_i64()));
                ui.chat_done_write.set(history.len() < 100);
                ui.chat.reset(history);
                ui.chat.receipts.set(value["chat_receipts"] == true);
                ui.library.set(string_list(&value["library"]));
                ui.metadata.set(json!({"items":value["metadata"].clone()}));
                set_dailymotion_player(
                    value["dailymotion_player"]
                        .as_str()
                        .filter(|player| !player.is_empty())
                        .map(str::to_owned),
                );
                reset_clock();
                apply_state(ui, &value["state"], received);
            }
            "state" => apply_state(ui, &value, received),
            "role" => ui
                .role
                .set(value["role"].as_str().unwrap_or("viewer").into()),
            "sync" => {
                if let (Some(sent), Some(server)) =
                    (value["client_time"].as_f64(), value["server_time"].as_f64())
                {
                    observe_clock(sent, server, received);
                }
                if value["state"].is_object() {
                    apply_state(ui, &value["state"], received);
                } else {
                    apply_target(ui);
                }
            }
            "room_settings" => {
                if let Some(room_name) = value["name"].as_str() {
                    ui.room_name.set(room_name.to_string());
                }
            }
            "metadata" => ui.metadata.set(json!({"items":value["items"].clone()})),
            "library" => ui.library.set(string_list(&value["files"])),
            "presence" => {
                ui.viewers
                    .set(value["count"].as_u64().unwrap_or(0) as usize);
                ui.users.set(
                    value["users"]
                        .as_array()
                        .map(|entries| {
                            entries
                                .iter()
                                .filter_map(|u| {
                                    u["name"].as_str().map(|name| {
                                        (
                                            name.to_string(),
                                            u["host"].as_bool().unwrap_or(false),
                                            u["color"].as_str().unwrap_or("#cad3e1").to_string(),
                                        )
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                );
            }
            "chat" => {
                if let Some(request_id) = value["request_id"]
                    .as_u64()
                    .and_then(|id| u32::try_from(id).ok())
                {
                    ui.chat.receipt(request_id, None);
                }
                ui.chat.append(value);
            }
            "chat_receipt" => {
                if let Some(request_id) = value["request_id"]
                    .as_u64()
                    .and_then(|id| u32::try_from(id).ok())
                {
                    ui.chat.receipt(request_id, value["error"].as_str());
                }
            }
            "emotes_changed" => ui.emote_revision.update(|revision| *revision += 1),
            "color" => {
                if let Some(color) = value["color"].as_str() {
                    ui.color.set(color.to_string());
                }
            }
            "error" => ui
                .status
                .set(value["message"].as_str().unwrap_or("Error").into()),
            _ => {}
        }
    });
    let close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
        ui.chat.interrupted();
        ui.connected.set(false);
        if !ui.logged_read.get_untracked() {
            return;
        }
        if event.code() == 4001 {
            ui.logged.set(false);
            ui.name_needed.set(true);
            ui.role.set(String::new());
            clear_target();
            reset_player_load(ui);
            clear_loaded_media();
            if let Some(video) = ui.video.get_untracked() {
                let _ = video.pause();
            }
            ui.status
                .set("Host session ended. Sign in again at /admin.".into());
        } else if matches!(event.code(), 4002..=4005) {
            if event.code() == 4005 {
                ui.logged.set(false);
                ui.role.set(String::new());
                ui.registered.set(false);
            }
            ui.name_needed.set(true);
            clear_target();
            reset_player_load(ui);
            clear_loaded_media();
            if let Some(video) = ui.video.get_untracked() {
                let _ = video.pause();
            }
            ui.status.set(event.reason());
        } else if let Some(window) = web_sys::window() {
            ui.status.set("Reconnecting…".into());
            let retry_name = nickname.clone();
            let retry = Closure::once_into_js(move || {
                reconnect(retry_name, ui);
            });
            let _ = window
                .set_timeout_with_callback_and_timeout_and_arguments_0(retry.unchecked_ref(), 1800);
        }
    });
    ws.set_onopen(Some(open.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(message.as_ref().unchecked_ref()));
    ws.set_onclose(Some(close.as_ref().unchecked_ref()));
    ui.connected.set(false);
    ui.chat.interrupted();
    SOCKET.with(|slot| {
        *slot.borrow_mut() = Some(SocketHandle {
            ws,
            _open: open,
            _message: message,
            _close: close,
        });
    });
    Ok(())
}
pub(crate) fn join_with_name(nickname: String, ui: Ui) {
    let name = nickname.trim();
    if name.is_empty() {
        ui.logged.set(true);
        ui.name_needed.set(true);
        return;
    }
    let name = name.chars().take(24).collect::<String>();
    local_set("rudelguck-name", &name);
    ui.name.set(name.clone());
    ui.logged.set(true);
    ui.name_needed.set(false);
    ui.status.set("Connecting…".into());
    if let Err(error) = connect(name, ui) {
        ui.status.set(error);
    }
}
pub(crate) fn guest_with_name(nickname: String, ui: Ui) {
    let nickname = nickname.trim().chars().take(24).collect::<String>();
    if nickname.is_empty() {
        ui.name_needed.set(true);
        return;
    }
    spawn_local(async move {
        match gloo_net::http::Request::post("/api/guest").send().await {
            Ok(response) if response.ok() => join_with_name(nickname, ui),
            _ => ui.status.set("Unable to join".into()),
        }
    });
}
pub(crate) fn retry_message(response: &gloo_net::http::Response, busy: bool) -> String {
    let what = if busy {
        "Sign-in is busy"
    } else {
        "Too many attempts"
    };
    let seconds = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok());
    match seconds {
        Some(seconds) => format!("{what}. Try again in {seconds}s."),
        None => format!("{what}. Try again shortly."),
    }
}

pub(crate) fn login_with(credentials: Value, ui: Ui) {
    spawn_local(async move {
        let request = match gloo_net::http::Request::post("/api/login").json(&credentials) {
            Ok(req) => req,
            Err(_) => {
                ui.status.set("Cannot prepare login".into());
                return;
            }
        };
        match request.send().await {
            Ok(response) => finish_login(response, ui, "Login failed").await,
            Err(_) => ui.status.set("Could not sign in. Try again.".into()),
        }
    });
}

pub(crate) fn login_with_passkey(ui: Ui) {
    spawn_local(async move {
        if !passkeys::supported() {
            ui.status
                .set("This browser does not support passkeys.".into());
            return;
        }
        let response = match gloo_net::http::Request::post("/api/login/passkey/options")
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => {
                ui.status.set("Could not start passkey sign-in.".into());
                return;
            }
        };
        if !response.ok() {
            let message = match response.status() {
                429 => retry_message(&response, false),
                503 => retry_message(&response, true),
                _ => response_error(response).await,
            };
            ui.status.set(message);
            return;
        }
        let options = match response.json::<Value>().await {
            Ok(options) => options,
            Err(_) => {
                ui.status.set("Could not start passkey sign-in.".into());
                return;
            }
        };
        let credential = match passkeys::get(&options.to_string()).await {
            Ok(credential) => credential,
            Err(error) => {
                ui.status.set(error);
                return;
            }
        };
        let request = match gloo_net::http::Request::post("/api/login/passkey")
            .json(&json!({"credential": credential}))
        {
            Ok(request) => request,
            Err(_) => {
                ui.status.set("Could not prepare passkey sign-in.".into());
                return;
            }
        };
        match request.send().await {
            Ok(response) => finish_login(response, ui, "Passkey sign-in failed").await,
            Err(_) => ui.status.set("Could not sign in. Try again.".into()),
        }
    });
}

async fn finish_login(response: gloo_net::http::Response, ui: Ui, unauthorized: &'static str) {
    if response.ok() {
        let identity = response.json::<Value>().await.unwrap_or_default();
        let username = identity["username"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_default();
        if identity["role"].as_str() != Some("host") {
            ui.registered
                .set(identity["registered"].as_bool().unwrap_or(false));
        }
        join_with_name(username, ui);
        return;
    }
    match response.status() {
        429 => ui.status.set(retry_message(&response, false)),
        503 => ui.status.set(retry_message(&response, true)),
        401 => ui.status.set(unauthorized.into()),
        403 => {
            let message = response.text().await.unwrap_or_default();
            ui.status.set(if message.is_empty() {
                "Sign-in is not available.".into()
            } else {
                message
            });
        }
        _ => ui.status.set("Could not sign in. Try again.".into()),
    }
}

async fn response_error(response: gloo_net::http::Response) -> String {
    let status = response.status();
    let message = response.text().await.unwrap_or_default();
    if message.is_empty() {
        format!("Request failed ({status}).")
    } else {
        message
    }
}
pub(crate) fn load_older_chat(ui: Ui) {
    if ui.chat_loading.get_untracked() {
        return;
    }
    let Some(before) = ui.chat_cursor.get_untracked() else {
        return;
    };
    let active_socket = || {
        SOCKET.with_borrow(|slot| {
            slot.as_ref()
                .map(|handle| handle.ws.clone())
                .filter(|ws| ws.ready_state() == WebSocket::OPEN)
        })
    };
    let Some(socket) = active_socket() else {
        return;
    };
    ui.chat_loading.set(true);
    spawn_local(async move {
        let url = format!("/api/chat/history?before={before}");
        #[derive(serde::Deserialize)]
        struct Page {
            messages: Vec<Value>,
        }
        let page = match gloo_net::http::Request::get(&url).send().await {
            Ok(response) if response.ok() => response.json::<Page>().await.ok(),
            _ => None,
        };
        // A new connection owns its own history, even if its first ID is the same.
        if active_socket().as_ref() != Some(&socket) {
            return;
        }
        ui.chat_loading.set(false);
        let Some(Page { messages: items }) = page else {
            ui.status
                .set("Could not load earlier messages. Try again.".into());
            return;
        };
        if items.len() < 100 {
            ui.chat_done_write.set(true);
        }
        if items.is_empty() {
            return;
        }
        if let Some(id) = items.first().and_then(|v| v["id"].as_i64()) {
            ui.chat_cursor_write.set(Some(id));
        }
        ui.chat.prepend(items);
    });
}
