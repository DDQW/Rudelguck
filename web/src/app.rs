use crate::icons::{ActionIcon, Icon};
use crate::{
    browser::{local_get, local_remove, local_set, timecode},
    chat::{Chat, ChatComposer, ChatLog},
    clients::Clients,
    connection::{
        disconnect, guest_with_name, join_with_name, login_with, login_with_passkey, reconnect,
        retry_message, send,
    },
    emoji::{EmojiTonePicker, saved_emoji_tone},
    emotes::{CustomEmotes, saved_emotes},
    library::refresh_library,
    moderation::Moderation,
    passkeys::PasskeySettings,
    player::{
        apply_audio, apply_target, correct_viewer_seek, current_media_id, detach_media,
        finish_seek, load_media, probe_clock, retry_playback, send_media_control, try_embed_play,
        try_video_play,
    },
    playlist::{Playlist, Upcoming, movie_title},
    playlist_settings::PlaylistSettings,
    state::Ui,
    users::RegisteredUsers,
};
use leptos::{html, prelude::*};
use rudelguck_media::MediaLink;
use serde_json::{Value, json};
use std::cell::RefCell;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;
use web_sys::{Event, HtmlInputElement, PageTransitionEvent};

thread_local! {
    static POPUP: RefCell<Option<web_sys::Window>> = const { RefCell::new(None) };
}

const POPUP_BLOCKED: &str =
    "Could not open the player window. Check your browser’s pop-up settings.";

fn saved_volume() -> f64 {
    local_get("rudelguck-volume")
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(100.0)
        .clamp(0.0, 100.0)
}

fn saved_mute() -> bool {
    local_get("rudelguck-muted").as_deref() == Some("1")
}

#[component]
pub(crate) fn App() -> impl IntoView {
    let query = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .unwrap_or_default();
    let path = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_default();
    let popup_mode = query.contains("player=1");
    let admin_mode = path == "/admin";

    let (name, set_name) = signal(
        local_get("rudelguck-name")
            .filter(|v| v.trim() != "Guest")
            .unwrap_or_default(),
    );
    let (host_username, set_host_username) = signal(String::new());
    let (account_name, set_account_name) = signal(String::new());
    let (account_status, set_account_status) = signal(String::new());
    let (registered, set_registered) = signal(false);
    let (viewer_password, set_viewer_password) = signal(String::new());
    let (viewer_password_confirm, set_viewer_password_confirm) = signal(String::new());
    let (viewer_current_password, set_viewer_current_password) = signal(String::new());
    let (password_status, set_password_status) = signal(String::new());
    let (sign_in_open, set_sign_in_open) = signal(false);
    let (user_color, set_user_color) = signal("#cad3e1".to_string());
    let (guest_setting, set_guest_setting) = signal(String::new());
    let emoji_tone = RwSignal::new(saved_emoji_tone());
    let emotes = RwSignal::new(saved_emotes());
    let images = RwSignal::new(crate::emotes::Images::new());
    let emote_revision = RwSignal::new(0_u64);
    let reserve_status = RwSignal::new(String::new());
    let (host_key, set_host_key) = signal(String::new());
    let (passkey_available, set_passkey_available) = signal(false);
    let (passkey_required, set_passkey_required) = signal(false);
    let (logged, set_logged) = signal(false);
    let name_needed = RwSignal::new(false);
    let (connected, set_connected) = signal(false);
    let (role, set_role) = signal(String::new());
    let (status, set_status) = signal("Connecting…".to_string());
    let (viewers, set_viewers) = signal(0usize);
    let (users, set_users) = signal(Vec::<(String, bool, String)>::new());
    let (member_list_open, set_member_list_open) = signal(false);
    let (chat_cursor, set_chat_cursor) = signal(None::<i64>);
    let (chat_done, set_chat_done) = signal(true);
    let queue = RwSignal::new(Vec::<String>::new());
    let current_index = RwSignal::new(None::<usize>);
    let schedule = RwSignal::new(Value::Null);
    let (metadata, set_metadata) = signal(json!({"items":{}}));
    let (settings_tab, set_settings_tab) = signal("playlist".to_string());
    let playlist_visited = RwSignal::new(false);
    let (files, set_files) = signal(Vec::<String>::new());
    let current = RwSignal::new(None::<String>);
    let (playing, set_playing) = signal(false);
    let (stopped, set_stopped) = signal(false);
    let (position, set_position) = signal(0.0f64);
    let (duration, set_duration) = signal(0.0f64);
    let overlay = RwSignal::new(false);
    let intermission = RwSignal::new(None::<u64>);
    let show_upcoming = Memo::new(move |_| {
        intermission.with(Option::is_some)
            || current.with(Option::is_none)
            || stopped.get()
            || !playing.get() && position.get() == 0.0
    });
    let (scrubbing, set_scrubbing) = signal(false);
    let scrub_media = StoredValue::new(None::<u64>);
    let begin_scrub = move || {
        if !scrubbing.get_untracked() {
            scrub_media.set_value(current_media_id());
            set_scrubbing.set(true);
        }
    };
    let (detached, set_detached) = signal(false);
    let (invite_link, set_invite_link) = signal(String::new());
    let (room_name, set_room_name) = signal("Rudelguck".to_string());
    Effect::new(move |_| {
        let title = room_name.get();
        if let Some(document) = web_sys::window().and_then(|w| w.document()) {
            document.set_title(&title);
        }
    });
    let (room_name_draft, set_room_name_draft) = signal(String::new());
    let (settings_open, set_settings_open) = signal(false);
    let settings_dialog = NodeRef::<html::Dialog>::new();
    Effect::new(move |_| {
        let visible = settings_open.get() && logged.get() && !popup_mode;
        if let Some(dialog) = settings_dialog.get() {
            if visible && !dialog.open() {
                let _ = dialog.show_modal();
            } else if !visible && dialog.open() {
                dialog.close();
            }
        }
    });
    let (room_settings_status, set_room_settings_status) = signal(String::new());
    let (volume, set_volume) = signal(saved_volume());
    let (muted, set_muted) = signal(saved_mute());
    let change_mute = move |value: bool| {
        set_muted.set(value);
        if value {
            local_set("rudelguck-muted", "1");
        } else {
            local_remove("rudelguck-muted");
        }
    };
    let mute_label = move || if muted.get() { "Unmute" } else { "Mute" };
    let video = NodeRef::<html::Video>::new();
    let embed_host = NodeRef::<html::Div>::new();
    let player_box = NodeRef::<html::Div>::new();
    Effect::new(move |_| {
        let level = volume.get();
        let muted = muted.get();
        if let Some(player) = video.get() {
            player.set_volume(level / 100.0);
            player.set_muted(muted);
        }
        apply_audio(level, muted);
    });
    let change_volume = move |event| {
        if let Ok(value) = event_target_value(&event).parse::<f64>() {
            let value = value.clamp(0.0, 100.0);
            set_volume.set(value);
            local_set("rudelguck-volume", &value.to_string());
            if value > 0.0 && muted.get_untracked() {
                change_mute(false);
            }
        }
    };
    let ui = Ui {
        video,
        embed_host,
        name: set_name,
        status: set_status,
        status_read: status,
        connected: set_connected,
        logged: set_logged,
        logged_read: logged,
        name_needed,
        registered: set_registered,
        role: set_role,
        role_read: role,
        viewers: set_viewers,
        users: set_users,
        chat: ChatLog::new(),
        emote_revision,
        chat_cursor,
        chat_cursor_write: set_chat_cursor,
        chat_done_write: set_chat_done,
        chat_loading: RwSignal::new(false),
        queue,
        current_index,
        library: set_files,
        current,
        playing: set_playing,
        stopped: set_stopped,
        intermission,
        position: set_position,
        duration: set_duration,
        overlay,
        detached,
        scrubbing,
        room_name: set_room_name,
        schedule,
        metadata: set_metadata,
        color: set_user_color,
    };

    let refresh_login_methods = move || {
        if !admin_mode {
            return;
        }
        spawn_local(async move {
            let Ok(response) = gloo_net::http::Request::get("/api/login/methods")
                .send()
                .await
            else {
                return;
            };
            if !response.ok() {
                return;
            }
            let Ok(methods) = response.json::<Value>().await else {
                return;
            };
            let supported = crate::passkeys::supported();
            set_passkey_available.set(supported && methods["passkeys"].as_bool().unwrap_or(false));
            set_passkey_required.set(methods["required"].as_bool().unwrap_or(false));
        });
    };
    refresh_login_methods();

    spawn_local(async move {
        if let Ok(response) = gloo_net::http::Request::get("/api/room").send().await
            && let Ok(value) = response.json::<Value>().await
            && let Some(name) = value["name"].as_str()
            && !connected.get_untracked()
        {
            set_room_name.set(name.to_string());
        }
    });

    spawn_local(async move {
        // The backend authorizes the host with a persistent HttpOnly cookie.
        // Guests need only a nickname; they are not shown any admin fields.
        match gloo_net::http::Request::get("/api/me").send().await {
            Ok(response) if response.ok() => {
                let identity = response.json::<Value>().await.unwrap_or_default();
                let active_role = identity["role"].as_str().unwrap_or_default();
                set_registered.set(identity["registered"].as_bool().unwrap_or(false));
                if admin_mode && active_role != "host" {
                    ui.status.set(String::new());
                    return;
                }
                let display_name = if active_role == "host" {
                    let username = identity["username"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    set_account_name.set(username.clone());
                    username
                } else {
                    identity["username"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| name.get_untracked())
                };
                ui.logged.set(true);
                join_with_name(display_name, ui);
            }
            _ if admin_mode => ui.status.set(String::new()),
            _ => {
                if name.get_untracked().trim().is_empty() {
                    ui.name_needed.set(true);
                    ui.status.set(String::new());
                } else {
                    guest_with_name(name.get_untracked(), ui);
                }
            }
        }
    });

    let is_host = move || role.get() == "host";
    let can_control_playback = move || role.with(|role| matches!(role.as_str(), "host" | "cohost"));
    let moderation_open =
        Memo::new(move |_| is_host() && settings_open.get() && settings_tab.get() == "moderation");
    let users_open =
        Memo::new(move |_| is_host() && settings_open.get() && settings_tab.get() == "users");
    let reserve_name = move |_| {
        spawn_local(async move {
            match gloo_net::http::Request::post("/api/viewer/name")
                .send()
                .await
            {
                Ok(response) if response.ok() => {
                    reserve_status.set("Nickname reserved for this browser.".into())
                }
                Ok(response) if response.status() == 409 => reserve_status.set(
                    response
                        .text()
                        .await
                        .unwrap_or_else(|_| "Could not reserve nickname.".into()),
                ),
                _ => reserve_status.set("Could not reserve nickname.".into()),
            }
        })
    };
    let playback_disabled =
        move || !can_control_playback() || !connected.get() || current.with(Option::is_none);
    let do_control = move |action: &str| {
        if !playback_disabled() {
            send(json!({"type":"control", "action":action}));
        }
    };
    let login = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        set_account_name.set(host_username.get());
        login_with(
            json!({"username":host_username.get(),"password":host_key.get()}),
            ui,
        );
        set_host_key.set(String::new());
    };
    let update_name_color = move |value: String| {
        if value.len() == 7
            && value.starts_with('#')
            && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        {
            let color = value.to_ascii_lowercase();
            if color != user_color.get_untracked() {
                set_user_color.set(color.clone());
                send(json!({"type":"color", "color":color}));
            }
        }
    };
    let save_account = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let username = account_name.get().trim().to_string();
        if username.is_empty() || username.chars().count() > 24 {
            set_account_status.set("Enter 1-24 characters".into());
            return;
        }
        spawn_local(async move {
            let request = match gloo_net::http::Request::post("/api/admin/username")
                .json(&json!({"username":username}))
            {
                Ok(request) => request,
                Err(_) => {
                    set_account_status.set("Could not save".into());
                    return;
                }
            };
            match request.send().await {
                Ok(response) if response.ok() => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().reload();
                    }
                }
                Ok(response) if response.status() == 409 => {
                    set_account_status.set("That nickname is already reserved.".into());
                }
                _ => set_account_status.set("Could not save".into()),
            }
        });
    };
    let save_guest = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let value = guest_setting.get().trim().to_string();
        if value.is_empty() {
            return;
        }
        join_with_name(value, ui);
        set_settings_open.set(false);
    };
    let save_viewer_password = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let password = viewer_password.get_untracked();
        let confirmation = viewer_password_confirm.get_untracked();
        let changing = registered.get_untracked();
        if password.chars().count() < 8 {
            set_password_status.set("Use at least 8 characters".into());
            return;
        }
        if password.chars().count() > 128 {
            set_password_status.set("Use at most 128 characters".into());
            return;
        }
        if password != confirmation {
            set_password_status.set("Passwords do not match".into());
            return;
        }
        let current_password = viewer_current_password.get_untracked();
        if changing && current_password.is_empty() {
            set_password_status.set("Enter your current password".into());
            return;
        }
        spawn_local(async move {
            let request = match gloo_net::http::Request::post("/api/viewer/password").json(&json!({
                "password": password,
                "current_password": changing.then_some(current_password),
            })) {
                Ok(request) => request,
                Err(_) => {
                    set_password_status.set("Could not save password".into());
                    return;
                }
            };
            match request.send().await {
                Ok(response) if response.ok() => {
                    set_registered.set(true);
                    join_with_name(name.get_untracked(), ui);
                    set_viewer_password.set(String::new());
                    set_viewer_password_confirm.set(String::new());
                    set_viewer_current_password.set(String::new());
                    set_password_status.set(
                        if changing {
                            "Password updated."
                        } else {
                            "Password set. Your nickname is reserved."
                        }
                        .into(),
                    );
                }
                Ok(response) if response.status() == 401 => {
                    set_password_status.set("Current password is incorrect.".into())
                }
                Ok(response) if response.status() == 429 => {
                    set_password_status.set(retry_message(&response, false))
                }
                Ok(response) if response.status() == 503 => {
                    set_password_status.set(retry_message(&response, true))
                }
                Ok(response) if matches!(response.status(), 400 | 403 | 409) => {
                    let message = response.text().await.unwrap_or_default();
                    set_password_status.set(if message.is_empty() {
                        "Could not save password.".into()
                    } else {
                        message
                    });
                }
                _ => set_password_status.set("Could not save password.".into()),
            }
        });
    };
    let viewer_sign_in = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let username = name.get_untracked().trim().to_string();
        let password = viewer_password.get_untracked();
        if username.is_empty() {
            set_status.set("Enter your nickname".into());
            return;
        }
        if password.is_empty() {
            set_status.set("Enter your password".into());
            return;
        }
        login_with(json!({"username":username,"password":password}), ui);
        set_viewer_password.set(String::new());
    };
    let logout = move |_| {
        spawn_local(async move {
            match gloo_net::http::Request::post("/api/logout").send().await {
                Ok(response) if response.ok() => {
                    // Close the old authorized WebSocket before leaving the page.
                    ui.logged.set(false);
                    disconnect(ui);
                    POPUP.with(|slot| {
                        if let Some(popup) = slot.borrow_mut().take() {
                            let _ = popup.close();
                        }
                    });
                    local_remove("rudelguck-name");
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().set_href("/");
                    }
                }
                _ => ui.status.set("Logout failed".into()),
            }
        });
    };
    let join = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let value = name.get().trim().to_string();
        if !value.is_empty() {
            if logged.get_untracked() {
                join_with_name(value, ui);
            } else {
                guest_with_name(value, ui);
            }
        }
    };
    let open_account = move |_| {
        set_guest_setting.set(name.get_untracked());
        reserve_status.set(String::new());
        set_password_status.set(String::new());
        set_viewer_password.set(String::new());
        set_viewer_password_confirm.set(String::new());
        set_viewer_current_password.set(String::new());
        set_settings_tab.set("account".into());
        set_settings_open.set(true);
    };
    let open_room_settings = move |_| {
        if !is_host() {
            return;
        }
        set_room_name_draft.set(room_name.get_untracked());
        set_room_settings_status.set(String::new());
        let origin = web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default();
        set_invite_link.set(format!("{origin}/"));
        set_settings_tab.set("room".to_string());
        refresh_library(ui);
        set_settings_open.set(true);
    };
    let save_room_settings = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if !is_host() {
            return;
        }
        let next_name = room_name_draft.get_untracked().trim().to_string();
        if next_name.is_empty() || next_name.chars().count() > 64 {
            set_room_settings_status.set("Enter 1-64 characters".into());
            return;
        }
        spawn_local(async move {
            let request =
                match gloo_net::http::Request::post("/api/room").json(&json!({"name":next_name})) {
                    Ok(request) => request,
                    Err(_) => {
                        set_room_settings_status.set("Could not save".into());
                        return;
                    }
                };
            match request.send().await {
                Ok(response) if response.ok() => {
                    let name = response
                        .json::<serde_json::Value>()
                        .await
                        .ok()
                        .and_then(|body| body["name"].as_str().map(str::to_owned))
                        .unwrap_or(next_name);
                    set_room_name.set(name);
                    set_settings_open.set(false);
                }
                _ => set_room_settings_status.set("Could not save".into()),
            }
        });
    };
    let popout = move |_| {
        let popup = web_sys::window().and_then(|window| {
            window
                .open_with_url_and_target("/?player=1", "_blank")
                .ok()
                .flatten()
        });
        let Some(popup) = popup else {
            set_status.set(POPUP_BLOCKED.into());
            return;
        };
        if status.with_untracked(|message| message == POPUP_BLOCKED) {
            set_status.set(String::new());
        }
        POPUP.with(|slot| *slot.borrow_mut() = Some(popup));
        set_detached.set(true);
        detach_media(ui);
    };
    let restore_closed_player = move || {
        if detached.get_untracked()
            && POPUP.with_borrow(|slot| slot.as_ref().is_some_and(|w| w.closed().unwrap_or(true)))
        {
            POPUP.with_borrow_mut(|slot| *slot = None);
            set_volume.set(saved_volume());
            set_muted.set(saved_mute());
            set_detached.set(false);
            load_media(ui, current.get_untracked());
            return true;
        }
        false
    };
    if let Some(window) = web_sys::window() {
        let monitor = Closure::<dyn FnMut()>::new(move || {
            if restore_closed_player() {
                probe_clock(ui);
            }
            apply_target(ui);
        });
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            monitor.as_ref().unchecked_ref(),
            500,
        );
        monitor.forget();

        let probe = Closure::<dyn FnMut()>::new(move || {
            if connected.get_untracked() {
                probe_clock(ui);
            }
        });
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            probe.as_ref().unchecked_ref(),
            2000,
        );
        probe.forget();

        let focus = Closure::<dyn FnMut(Event)>::new(move |_| {
            restore_closed_player();
            if connected.get_untracked() {
                probe_clock(ui);
            }
        });
        let _ = window.add_event_listener_with_callback("focus", focus.as_ref().unchecked_ref());
        focus.forget();

        let pagehide = Closure::<dyn FnMut(Event)>::new(move |_| {
            disconnect(ui);
        });
        let _ =
            window.add_event_listener_with_callback("pagehide", pagehide.as_ref().unchecked_ref());
        pagehide.forget();

        let pageshow =
            Closure::<dyn FnMut(PageTransitionEvent)>::new(move |event: PageTransitionEvent| {
                if event.persisted() {
                    reconnect(name.get_untracked(), ui);
                }
            });
        let _ =
            window.add_event_listener_with_callback("pageshow", pageshow.as_ref().unchecked_ref());
        pageshow.forget();
    }
    let elapsed_seconds = Memo::new(move |_| position.get() as u64);
    view! {
        <main class="rudelguck-app" class:player-popup=popup_mode class:player-detached=move || detached.get()>
            <header class="room-header" hidden=move || popup_mode>
                <div class="room-title-and-participants">
                    <strong class="room-title">{move || room_name.get()}</strong>
                    <button type="button" hidden=move || !logged.get() || name_needed.get() class="room-presence members-toggle" title="Participants" aria-label="Toggle participant list"
                        aria-expanded=move || member_list_open.get().to_string()
                        on:click=move |_| set_member_list_open.update(|open| *open = !*open)>
                        <svg viewBox="0 0 24 24" aria-hidden="true">
                            <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/>
                            <circle cx="9" cy="7" r="4"/>
                            <path d="M22 21v-2a4 4 0 0 0-3-3.87M16 3.13a4 4 0 0 1 0 7.75"/>
                        </svg>
                        <span>{move || viewers.get()}</span>
                    </button>
                </div>
                <div class="room-header-actions" hidden=move || !logged.get() || name_needed.get()>
                    <button type="button" class="room-settings-button" title="Room settings" aria-label="Room settings"
                        hidden=move || !is_host()
                        on:click=open_room_settings>
                        <svg viewBox="0 0 24 24" aria-hidden="true">
                            <path d="M12 8.6a3.4 3.4 0 1 0 0 6.8 3.4 3.4 0 0 0 0-6.8Z"/>
                            <path d="M19.2 13.6a7.2 7.2 0 0 0 0-3.2l2-1.5-2-3.5-2.3.9a7.5 7.5 0 0 0-2.8-1.6L13.7 2h-4l-.4 2.7a7.5 7.5 0 0 0-2.8 1.6l-2.3-.9-2 3.5 2 1.5a7.2 7.2 0 0 0 0 3.2l-2 1.5 2 3.5 2.3-.9a7.5 7.5 0 0 0 2.8 1.6l.4 2.7h4l.4-2.7a7.5 7.5 0 0 0 2.8-1.6l2.3.9 2-3.5-2-1.5Z"/>
                        </svg>
                    </button>
                    <button type="button" class="room-settings-button viewer-settings-button" title="Viewer settings" aria-label="Viewer settings"
                        hidden=move || is_host() || !connected.get()
                        on:click=move |_| open_account(())>
                        <svg viewBox="0 0 24 24" aria-hidden="true">
                            <circle cx="12" cy="8" r="4"/>
                            <path d="M4 21v-2a6 6 0 0 1 6-6h4a6 6 0 0 1 6 6v2"/>
                        </svg>
                    </button>
                    <button type="button" class="log-out-button" title="Log out" aria-label="Log out"
                        hidden=move || !logged.get() || name.get().is_empty()
                        on:click=logout>
                        <svg viewBox="0 0 24 24" aria-hidden="true">
                            <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/>
                            <path d="M16 17l5-5-5-5M21 12H9"/>
                        </svg>
                    </button>
                </div>
            </header>
            <div class="connection-status" hidden=move || status.get().is_empty()>
                <span role="status">{move || status.get()}</span>
                <button type="button" class="button-compact" hidden=move || !connected.get()
                    on:click=move |_| set_status.set(String::new())>"Dismiss"</button>
            </div>
            <dialog class="playlist-manager-overlay" node_ref=settings_dialog aria-label="Settings"
                on:cancel=move |event: Event| { event.prevent_default(); set_settings_open.set(false); }>
                <section class="playlist-manager">
                    <div class="playlist-manager-header">
                        <nav class="manager-tabs" aria-label="Settings">
                            <button type="button" class=move || if settings_tab.get()=="playlist" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !is_host()
                                on:click=move |_| {
                                    playlist_visited.set(true);
                                    set_settings_tab.set("playlist".into());
                                }>"Playlist"</button>
                            <button type="button" class=move || if settings_tab.get()=="room" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !is_host()
                                on:click=move |_| set_settings_tab.set("room".into())>"Room"</button>
                            <button type="button" class=move || if settings_tab.get()=="clients" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !admin_mode || !is_host()
                                on:click=move |_| set_settings_tab.set("clients".into())>"Clients"</button>
                            <button type="button" title="Registered users"
                                class=move || if settings_tab.get()=="users" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !is_host()
                                on:click=move |_| set_settings_tab.set("users".into())>"Users"</button>
                            <button type="button" title="Moderation" aria-label="Moderation"
                                class=move || if settings_tab.get()=="moderation" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !is_host()
                                on:click=move |_| set_settings_tab.set("moderation".into())>"Moderation"</button>
                            <button type="button" class=move || if settings_tab.get()=="security" {"manager-tab active"} else {"manager-tab"}
                                hidden=move || !is_host()
                                on:click=move |_| set_settings_tab.set("security".into())>"Security"</button>
                            <button type="button" class=move || if settings_tab.get()=="account" {"manager-tab active"} else {"manager-tab"}
                                on:click=move |_| set_settings_tab.set("account".into())>"Account"</button>
                        </nav>
                        <button type="button" class="settings-close-button" title="Close" aria-label="Close" on:click=move |_| set_settings_open.set(false)><ActionIcon icon=Icon::Remove /></button>
                    </div>
                    <Show when=move || is_host() && playlist_visited.get()>
                        <PlaylistSettings ui metadata files settings_tab role status />
                    </Show>
                    <Moderation open=moderation_open />
                    <RegisteredUsers open=users_open />
                    <Show when=move || is_host() && settings_tab.get() == "security">
                        <section class="manager-tab-content manager-settings-form security-panel">
                            <PasskeySettings />
                        </section>
                    </Show>
                    <Show when=move || admin_mode && is_host() && logged.get() && settings_open.get() && settings_tab.with(|tab| tab == "clients")>
                        <Clients />
                    </Show>
                    <section class="manager-tab-content manager-settings-form" hidden=move || settings_tab.get() != "room" || !is_host()>
                        <form on:submit=save_room_settings>
                            <div class="settings-row">
                                <label for="rudelguck-room-name">"Room name"</label>
                                <input id="rudelguck-room-name" maxlength="64" prop:value=move || room_name_draft.get()
                                    on:input=move |e| set_room_name_draft.set(event_target_value(&e)) />
                            </div>
                            <div class="settings-row">
                                <label for="rudelguck-invite">"Invite link"</label>
                                <input id="rudelguck-invite" readonly=true prop:value=move || invite_link.get()
                                    on:focus=move |e| { if let Some(input)=e.target().and_then(|v| v.dyn_into::<HtmlInputElement>().ok()) { input.select(); } }
                                    on:click=move |e| { if let Some(input)=e.target().and_then(|v| v.dyn_into::<HtmlInputElement>().ok()) { input.select(); } } />
                            </div>
                            <div class="settings-actions">
                                <span class="settings-error" role="status">{move || room_settings_status.get()}</span>
                                <button type="button" on:click=move |_| set_settings_open.set(false)>"Cancel"</button>
                                <button class="button-primary" type="submit">"Save"</button>
                            </div>
                        </form>
                    </section>
                    <section class="manager-tab-content manager-settings-form account-panel" hidden=move || settings_tab.get() != "account">
                        <form on:submit=save_account hidden=move || !is_host()>
                            <div class="settings-row">
                                <label for="rudelguck-account-username">"Username"</label>
                                <div class="account-name-controls">
                                    <input id="rudelguck-account-username" aria-label="Admin username" maxlength="24"
                                        prop:value=move || account_name.get() on:input=move |e| set_account_name.set(event_target_value(&e)) />
                                    <button class="text-action" type="submit" hidden=move || account_name.get()==name.get()>"Save"</button>
                                </div>
                                <span class="field-help" hidden=move || account_status.with(String::is_empty) role="status">{move || account_status.get()}</span>
                            </div>
                        </form>
                        <form on:submit=save_guest hidden=is_host>
                            <div class="settings-row">
                                <label for="rudelguck-account-nickname">"Nickname"</label>
                                <div class="account-name-controls">
                                    <input id="rudelguck-account-nickname" maxlength="24" prop:value=move || guest_setting.get()
                                        on:input=move |e| set_guest_setting.set(event_target_value(&e)) />
                                    <button type="button" class="text-action" title="Reserve current nickname" aria-label="Reserve current nickname"
                                        hidden=move || guest_setting.get()!=name.get() disabled=move || !connected.get()
                                        on:click=reserve_name>"Reserve name"</button>
                                    <button class="text-action" type="submit" hidden=move || guest_setting.get()==name.get()>"Save"</button>
                                </div>
                                <span class="field-help" hidden=move || reserve_status.with(String::is_empty) role="status">{move || reserve_status.get()}</span>
                            </div>
                        </form>
                        <form on:submit=save_viewer_password hidden=is_host>
                            <Show when=move || registered.get()>
                                <div class="settings-row">
                                    <label for="rudelguck-account-current-password">"Current password"</label>
                                    <div class="account-name-controls">
                                        <input id="rudelguck-account-current-password" type="password" maxlength="128"
                                            autocomplete="current-password" prop:value=move || viewer_current_password.get()
                                            on:input=move |e| set_viewer_current_password.set(event_target_value(&e)) />
                                    </div>
                                </div>
                            </Show>
                            <div class="settings-row">
                                <label for="rudelguck-account-password">"Password"</label>
                                <div class="account-name-controls">
                                    <input id="rudelguck-account-password" type="password" maxlength="128"
                                        autocomplete="new-password"
                                        placeholder=move || if registered.get() {"New password"} else {"At least 8 characters"}
                                        prop:value=move || viewer_password.get()
                                        on:input=move |e| set_viewer_password.set(event_target_value(&e)) />
                                </div>
                            </div>
                            <div class="settings-row">
                                <label for="rudelguck-account-password-confirm">"Repeat"</label>
                                <div class="account-name-controls">
                                    <input id="rudelguck-account-password-confirm" type="password" maxlength="128"
                                        autocomplete="new-password" placeholder="Repeat password"
                                        prop:value=move || viewer_password_confirm.get()
                                        on:input=move |e| set_viewer_password_confirm.set(event_target_value(&e)) />
                                    <button class="text-action" type="submit"
                                        disabled=move || viewer_password.get().is_empty() || viewer_password_confirm.get().is_empty()>
                                        {move || if registered.get() {"Update password"} else {"Create account"}}
                                    </button>
                                </div>
                                <p class="field-help">"An account reserves your current nickname and lets you sign in on another device."</p>
                                <span class="field-help settings-error" hidden=move || password_status.with(String::is_empty) role="status">{move || password_status.get()}</span>
                            </div>
                        </form>
                        <div class="settings-row">
                            <label for="rudelguck-color-picker">"Name color"</label>
                            <div class="account-color-controls">
                                <input id="rudelguck-color-picker" class="name-color-picker" type="color"
                                    prop:value=move || user_color.get()
                                    on:change=move |e| update_name_color(event_target_value(&e)) />
                                <input class="color-hex-input" type="text" inputmode="text" spellcheck="false"
                                    maxlength="7" aria-label="Name color (hex)" prop:value=move || user_color.get()
                                    on:input=move |e| update_name_color(event_target_value(&e))
                                    on:blur=move |e| {
                                        if let Some(input) = e.target().and_then(|target| target.dyn_into::<HtmlInputElement>().ok()) {
                                            input.set_value(&user_color.get_untracked());
                                        }
                                    } />
                            </div>
                        </div>
                        <EmojiTonePicker tone=emoji_tone />
                        <CustomEmotes images connected emote_revision aliases_text=emotes />
                    </section>
                </section>
            </dialog>
            <section class="room-entry" hidden=move || !admin_mode || logged.get()>
                <div class="entry-card">
                    <h1>"Host login"</h1>
                    <Show when=move || passkey_required.get()>
                        <p class="field-help">"Host sign-in requires a passkey."</p>
                    </Show>
                    <Show when=move || passkey_required.get() && !passkey_available.get()>
                        <p class="field-help settings-error">"This browser cannot use a passkey. Use a browser with passkey support."</p>
                    </Show>
                    <Show when=move || passkey_available.get()>
                        <button class="button-primary passkey-login-button" type="button"
                            on:click=move |_| login_with_passkey(ui)>"Sign in with a passkey"</button>
                    </Show>
                    <form on:submit=login hidden=move || passkey_required.get()>
                        <input aria-label="Username" placeholder="Username" autocomplete="username" prop:value=move || host_username.get() on:input=move |e| set_host_username.set(event_target_value(&e)) />
                        <input aria-label="Password" type="password" placeholder="Password" autocomplete="current-password" prop:value=move || host_key.get() on:input=move |e| set_host_key.set(event_target_value(&e)) />
                        <button class="button-primary" type="submit">"Sign in"</button>
                    </form>
                </div>

            </section>
            <section class="room-entry" hidden=move || !name_needed.get() || (!logged.get() && admin_mode)>
                <div class="entry-card">
                    <h1>{move || if sign_in_open.get() { "Viewer sign-in" } else { "Nickname" }}</h1>
                    {move || if sign_in_open.get() {
                        view! {
                            <form on:submit=viewer_sign_in>
                                <input autofocus=true aria-label="Nickname" placeholder="Nickname" maxlength="24"
                                    autocomplete="username" prop:value=move || name.get()
                                    on:input=move |e| set_name.set(event_target_value(&e)) />
                                <input aria-label="Password" type="password" placeholder="Password" autocomplete="current-password"
                                    prop:value=move || viewer_password.get()
                                    on:input=move |e| set_viewer_password.set(event_target_value(&e)) />
                                <button class="button-primary" type="submit" disabled=move || name.get().trim().is_empty() || viewer_password.get().is_empty()>"Sign in"</button>
                            </form>
                        }.into_any()
                    } else {
                        view! {
                            <form on:submit=join>
                                <input autofocus=true aria-label="Nickname" placeholder="Nickname" maxlength="24"
                                    prop:value=move || name.get() on:input=move |e| set_name.set(event_target_value(&e)) />
                                <button class="button-primary" type="submit" disabled=move || name.get().trim().is_empty()>"Join"</button>
                            </form>
                        }.into_any()
                    }}
                    <button type="button" class="entry-toggle text-action"
                        on:click=move |_| {
                            set_sign_in_open.update(|open| *open = !*open);
                            set_viewer_password.set(String::new());
                            set_status.set(String::new());
                        }>
                        {move || if sign_in_open.get() { "Join with just a nickname" } else { "Sign in with a password" }}
                    </button>
                </div>
            </section>
            <section class="workspace" hidden=move || !logged.get() || name_needed.get()>
                <div class="player-column" hidden=move || !popup_mode && detached.get()>
                    <div class=move || if can_control_playback() {"player"} else {"player guest-player"} node_ref=player_box>
                        <Show when=move || show_upcoming.get()>
                            <Upcoming schedule metadata current_index intermission />
                        </Show>
                        <div class="video-wrap" hidden=move || show_upcoming.get()>
                            <video node_ref=video playsinline=true preload="metadata" disablepictureinpicture=true
                                hidden=move || current.with(|name| name.as_deref().is_some_and(|name| MediaLink::parse(name).is_some()))
                                on:loadedmetadata=move |_| {
                                    if let Some(player) = video.get_untracked() {
                                        set_duration.set(player.duration());
                                    }
                                    apply_target(ui);
                                }
                                on:canplay=move |_| apply_target(ui)
                                on:seeking=move |_| { if !can_control_playback() { correct_viewer_seek(ui); } }
                                on:seeked=move |_| finish_seek(ui)
                                on:error=move |_| {
                                    if current.with_untracked(Option::is_some) {
                                        set_status.set("This browser could not load the current video.".into());
                                    }
                                }
                                on:timeupdate=move |_| {
                                    if !scrubbing.get_untracked() && let Some(player) = video.get_untracked() && !player.seeking() {
                                        set_position.set(player.current_time());
                                    }
                                }
                                on:ended=move |_| {
                                    if is_host() && let Some(v) = video.get_untracked() {
                                        send_media_control("ended", "duration", v.duration());
                                    }
                                }
                            ></video>
                            <div class="embed-frame" node_ref=embed_host
                                hidden=move || !current.with(|name| name.as_deref().is_some_and(|name| MediaLink::parse(name).is_some()))></div>
                            <button class="resume-video-button" hidden=move || !overlay.get() || !playing.get() on:click=move |_| retry_playback(ui)>"Play video"</button>
                        </div>
                        <div class="playback-controls" class:upcoming-controls=move || show_upcoming.get()
                            hidden=move || show_upcoming.get() && (!can_control_playback() || current.with(Option::is_none))>
                            <input class="seek-slider" type="range" aria-label="Seek" min="0" max=move || duration.get().max(0.1).to_string() step="0.01"
                                disabled=playback_disabled
                                prop:value=move || position.get().to_string()
                                on:pointerdown=move |_| begin_scrub()
                                on:input=move |e| {if can_control_playback(){begin_scrub();set_position.set(event_target_value(&e).parse().unwrap_or(0.0));}}
                                on:change=move |e| {
                                    let same_movie = scrub_media.get_value().is_none_or(|id| Some(id) == current_media_id());
                                    if !same_movie {
                                        if let Some(player) = video.get_untracked() { set_position.set(player.current_time()); }
                                    } else if can_control_playback() && let Ok(target) = event_target_value(&e).parse() {
                                        send_media_control("seek", "position", target);
                                    }
                                    scrub_media.set_value(None);
                                    set_scrubbing.set(false);
                                }
                                on:pointerup=move |_| set_scrubbing.set(false)
                                on:pointercancel=move |_| set_scrubbing.set(false)
                                on:blur=move |_| set_scrubbing.set(false)
                            />
                            <div class="player-controls">
                                <div class="player-transport">
                                    <button class="playback-icon-button" title="Previous" aria-label="Previous" disabled=move || !is_host() || playback_disabled() on:click=move |_| send(json!({"type":"playlist","action":"previous"}))><ActionIcon icon=Icon::Previous /></button>
                                    <button class="playback-icon-button play-pause-button" title="Play / Pause" aria-label="Play or pause" disabled=playback_disabled on:click=move |_| {if !playing.get(){try_video_play(ui);try_embed_play(ui);}do_control("toggle");}>{move || view! { <ActionIcon icon=if playing.get() {Icon::Pause} else {Icon::Play} /> }}</button>
                                    <button class="playback-icon-button" title="Stop" aria-label="Stop" disabled=move || !is_host() || playback_disabled() on:click=move |_| do_control("stop")><ActionIcon icon=Icon::Stop /></button>
                                    <button class="playback-icon-button" title="Next" aria-label="Next" disabled=move || !is_host() || playback_disabled() on:click=move |_| send(json!({"type":"playlist","action":"next"}))><ActionIcon icon=Icon::Next /></button>
                                    <span class="playback-time">{move || format!("{} / {}",timecode(elapsed_seconds.get() as f64), timecode(duration.get()))}</span>
                                </div>
                                <div class="player-tools" role="group" aria-label="Personal video controls">
                                    <button type="button" class="playback-icon-button volume-toggle"
                                        title=mute_label aria-label=mute_label aria-pressed=move || muted.get().to_string()
                                        on:click=move |_| change_mute(!muted.get_untracked())>{move || view! { <ActionIcon icon=if muted.get() {Icon::Muted} else {Icon::Volume} /> }}</button>
                                    <input class="volume-slider" type="range" aria-label="Volume" min="0" max="100" step="1"
                                        prop:value=move || volume.get().to_string() on:input=change_volume />
                                    <button type="button" class="playback-icon-button" title="Pop out video" aria-label="Pop out video"
                                        hidden=popup_mode on:click=popout><ActionIcon icon=Icon::Popout /></button>
                                    <button type="button" class="playback-icon-button" title="Fullscreen" aria-label="Fullscreen"
                                        on:click=move |_| { if let Some(player) = player_box.get_untracked() { let _ = player.request_fullscreen(); } }><ActionIcon icon=Icon::Fullscreen /></button>
                                </div>
                            </div>
                            <div class="now-playing">{move || current.get().map(|file| {
                                metadata.with(|data| movie_title(&file, &data["items"][file.as_str()]))
                            })}</div>
                        </div>
                    </div>
                </div>
                <aside class="sidebar">
                    <Playlist schedule metadata current_index />
                    <Chat ui users name member_list_open chat_done on_account=Callback::new(open_account) />
                </aside>
                <ChatComposer ui connected emoji_tone emotes images />
            </section>
        </main>
    }
}
