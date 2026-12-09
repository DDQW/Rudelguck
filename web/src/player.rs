use crate::{
    browser::encode,
    connection::{send, string_list},
    diagnostics,
    state::Ui,
    sync::{Clock, should_seek},
};
use leptos::prelude::*;
use rudelguck_media::{MediaLink, Provider};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::{JsFuture, spawn_local};

thread_local! {
    static LOADED: RefCell<Option<String>> = const { RefCell::new(None) };
    static PLAYER: RefCell<PlayerSync> = RefCell::new(PlayerSync::default());
    static EMBED: RefCell<Option<Embed>> = const { RefCell::new(None) };
    static EMBED_AUDIO: Cell<(f64, bool)> = const { Cell::new((100.0, false)) };
    static DAILYMOTION_PLAYER: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct Embed {
    handle: f64,
    entry: String,
    applied_position_revision: Option<u64>,
    last_seek_at: Option<f64>,
    play_requested_at: Option<f64>,
    play_attempts: u8,
    overlay_shown: bool,
    ended_reported: bool,
    error_reported: bool,
    last_error: String,
    shown_duration: f64,
    audio_applied: bool,
}

#[derive(Default)]
struct EmbedState {
    ready: bool,
    paused: bool,
    ended: bool,
    buffering: bool,
    time: f64,
    duration: f64,
    error: String,
}

fn bridge() -> Result<JsValue, String> {
    let window = web_sys::window().ok_or("No browser window")?;
    let bridge = js_sys::Reflect::get(&window, &JsValue::from_str("RudelguckEmbeds"))
        .map_err(|_| "Embedded player script is unavailable.".to_string())?;
    if bridge.is_undefined() || bridge.is_null() {
        return Err("Embedded player script is unavailable.".into());
    }
    Ok(bridge)
}

fn js_error(error: &JsValue) -> String {
    error
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(error, &JsValue::from_str("message"))
                .ok()
                .and_then(|message| message.as_string())
        })
        .unwrap_or_else(|| "The embedded player could not be used.".into())
}

fn bridge_call(name: &str, args: &[JsValue]) -> Result<JsValue, String> {
    let bridge = bridge()?;
    let function = js_sys::Reflect::get(&bridge, &JsValue::from_str(name))
        .ok()
        .and_then(|value| value.dyn_into::<js_sys::Function>().ok())
        .ok_or_else(|| "Embedded player script is unavailable.".to_string())?;
    let arguments = js_sys::Array::new();
    for argument in args {
        arguments.push(argument);
    }
    function
        .apply(&bridge, &arguments)
        .map_err(|error| js_error(&error))
}

fn read_state(handle: f64) -> Option<EmbedState> {
    let value = bridge_call("state", &[JsValue::from_f64(handle)]).ok()?;
    if !value.is_object() {
        return None;
    }
    let field = |name: &str| js_sys::Reflect::get(&value, &JsValue::from_str(name));
    Some(EmbedState {
        ready: field("ready")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        paused: field("paused")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        ended: field("ended")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        buffering: field("buffering")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        time: field("time")
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0),
        duration: field("duration")
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0),
        error: field("error")
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default(),
    })
}
#[derive(Default)]
struct PlayerSync {
    clock: Clock,
    target: Option<PlaybackTarget>,
    applied_position_revision: Option<u64>,
    play_attempt: u64,
    play_pending: bool,
    last_seek_at: Option<f64>,
    requested_seek: Option<f64>,
}

struct PlaybackTarget {
    position: f64,
    playing: bool,
    revision: Option<u64>,
    position_revision: Option<u64>,
    media_id: Option<u64>,
    server_time: Option<f64>,
    received: f64,
    break_seconds: Option<f64>,
}

pub(crate) fn browser_time() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map_or_else(js_sys::Date::now, |performance| performance.now())
}

pub(crate) fn probe_clock(ui: Ui) {
    let revision =
        PLAYER.with_borrow(|player| player.target.as_ref().and_then(|state| state.revision));
    let report = diagnostics::status(ui);
    send(
        json!({"type":"sync", "client_time":browser_time(), "revision":revision, "diagnostics":report}),
    );
}

pub(crate) fn send_media_control(action: &str, field: &str, value: f64) {
    let (position_revision, media_id) = PLAYER.with_borrow(|player| {
        player
            .target
            .as_ref()
            .map(|state| (state.position_revision, state.media_id))
            .unwrap_or_default()
    });
    if action == "ended" && position_revision.is_none() {
        send(json!({"type":"control", "action":"stop"}));
        return;
    }
    let mut command = json!({"type":"control", "action":action, "position_revision":position_revision, "media_id":media_id});
    command[field] = json!(value);
    send(command);
}

pub(crate) fn try_video_play(ui: Ui) {
    let Some(video) = ui.video.get_untracked() else {
        return;
    };
    let attempt = PLAYER.with_borrow_mut(|player| {
        if player.play_pending {
            return None;
        }
        player.play_attempt = player.play_attempt.wrapping_add(1);
        player.play_pending = true;
        Some(player.play_attempt)
    });
    let Some(attempt) = attempt else {
        return;
    };
    let promise = video.play();
    spawn_local(async move {
        let result = match promise {
            Ok(promise) => JsFuture::from(promise).await,
            Err(error) => Err(error),
        };
        let current = PLAYER.with_borrow_mut(|player| {
            if attempt != player.play_attempt {
                return false;
            }
            player.play_pending = false;
            true
        });
        if current {
            let blocked = result
                .err()
                .and_then(|error| error.dyn_into::<web_sys::DomException>().ok())
                .is_some_and(|error| error.name() == "NotAllowedError");
            ui.overlay.set(blocked);
        }
    });
}

pub(crate) fn try_embed_play(ui: Ui) {
    let Some(handle) = EMBED.with_borrow(|slot| slot.as_ref().map(|embed| embed.handle)) else {
        return;
    };
    let previous_error = EMBED.with_borrow(|slot| {
        slot.as_ref()
            .filter(|embed| embed.error_reported)
            .map(|embed| embed.last_error.clone())
    });
    let _ = bridge_call("clearError", &[JsValue::from_f64(handle)]);
    EMBED.with_borrow_mut(|slot| {
        if let Some(embed) = slot.as_mut() {
            embed.error_reported = false;
            embed.last_error.clear();
            embed.overlay_shown = false;
            embed.play_requested_at = None;
            embed.play_attempts = 0;
        }
    });
    if let Some(error) = previous_error
        && ui.status_read.get_untracked() == error
    {
        ui.status.set(String::new());
    }
    let _ = bridge_call("play", &[JsValue::from_f64(handle)]);
}

fn clear_embed_error_status(ui: Ui) {
    let previous_error = EMBED.with_borrow(|slot| {
        slot.as_ref()
            .filter(|embed| embed.error_reported)
            .map(|embed| embed.last_error.clone())
    });
    if let Some(error) = previous_error
        && ui.status_read.get_untracked() == error
    {
        ui.status.set(String::new());
    }
}

pub(crate) fn reset_player_load(ui: Ui) {
    PLAYER.with_borrow_mut(|player| {
        player.applied_position_revision = None;
        player.last_seek_at = None;
        player.requested_seek = None;
        player.play_attempt = player.play_attempt.wrapping_add(1);
        player.play_pending = false;
    });
    EMBED.with_borrow_mut(|slot| {
        if let Some(embed) = slot.as_mut() {
            embed.applied_position_revision = None;
            embed.last_seek_at = None;
            embed.play_requested_at = None;
            embed.play_attempts = 0;
            embed.overlay_shown = false;
            embed.ended_reported = false;
            embed.audio_applied = false;
            embed.error_reported = false;
            embed.last_error.clear();
        }
    });
    ui.overlay.set(false);
    ui.duration.set(0.0);
}

pub(crate) fn apply_target(ui: Ui) {
    sync_video(ui, false);
    if !ui.detached.get_untracked() {
        load_embed(ui, ui.current.get_untracked());
    }
    sync_embed(ui);
}

pub(crate) fn correct_viewer_seek(ui: Ui) {
    let Some(video) = ui.video.get_untracked() else {
        return;
    };
    let position = video.current_time();
    // The browser may round the requested position when it reports a seek.
    let room_seek = PLAYER.with_borrow(|player| {
        player
            .requested_seek
            .is_some_and(|expected| (position - expected).abs() <= 0.15)
    });
    if !room_seek {
        sync_video(ui, true);
    }
}

pub(crate) fn finish_seek(ui: Ui) {
    PLAYER.with_borrow_mut(|player| player.requested_seek = None);
    apply_target(ui);
}

fn sync_video(ui: Ui, restore_viewer: bool) {
    let now = browser_time();
    let target = PLAYER.with_borrow(|player| {
        let state = player.target.as_ref()?;
        let elapsed = player.clock.elapsed(state.server_time, state.received, now);
        Some((
            state.position + if state.playing { elapsed } else { 0.0 },
            state.playing,
            state.position_revision,
            restore_viewer || player.applied_position_revision != state.position_revision,
            player.last_seek_at,
            player.play_pending,
            state
                .break_seconds
                .map(|seconds| (seconds - elapsed).max(0.0).ceil() as u64),
        ))
    });
    let Some((
        position,
        playing,
        position_revision,
        force_seek,
        last_seek_at,
        play_pending,
        intermission,
    )) = target
    else {
        return;
    };
    if ui.intermission.get_untracked() != intermission {
        ui.intermission.set(intermission);
    }
    if ui.detached.get_untracked() {
        return;
    }
    let Some(video) = ui.video.get_untracked() else {
        return;
    };
    if video.ready_state() == 0 || video.error().is_some() {
        return;
    }

    let end = video.duration();
    // Let the decoder reach its natural end so it can report unmeasured files.
    if playing
        && end.is_finite()
        && position >= end
        && (video.ended() || (!video.paused() && end - video.current_time() <= 0.10))
    {
        return;
    }
    let blocked = ui.overlay.get_untracked();
    let starting = playing && video.paused() && !blocked && !play_pending;
    let position = if playing && end.is_finite() && position >= end {
        (end - 0.05).max(0.0)
    } else if end.is_finite() {
        position.min(end)
    } else {
        position
    };
    if !playing && !video.paused() {
        let _ = video.pause();
    }
    // A slow decoder must finish buffering before another automatic seek.
    if force_seek || (!video.seeking() && (!blocked || !playing)) {
        if should_seek(
            position - video.current_time(),
            playing,
            force_seek || starting,
        ) {
            let cooled_down = last_seek_at.is_none_or(|last| now - last >= 1500.0);
            // A stalled playhead can jump into an already buffered range farther ahead.
            let can_jump = || {
                if !playing || video.ready_state() >= 3 {
                    return true;
                }
                let buffered = video.buffered();
                (0..buffered.length()).any(|i| {
                    buffered.start(i).is_ok_and(|start| start <= position)
                        && buffered.end(i).is_ok_and(|end| position < end)
                })
            };
            if force_seek || starting || (cooled_down && can_jump()) {
                PLAYER.with_borrow_mut(|player| {
                    player.last_seek_at = Some(now);
                    player.requested_seek = Some(position);
                });
                video.set_current_time(position);
            }
        }
        PLAYER.with_borrow_mut(|player| player.applied_position_revision = position_revision);
    }
    if starting {
        try_video_play(ui);
    }
}

pub(crate) fn set_dailymotion_player(player: Option<String>) {
    DAILYMOTION_PLAYER.with(|slot| *slot.borrow_mut() = player);
}

pub(crate) fn apply_audio(level: f64, muted: bool) {
    let level = level.clamp(0.0, 100.0);
    EMBED_AUDIO.with(|slot| slot.set((level, muted)));
    let Some(handle) = EMBED.with_borrow(|slot| slot.as_ref().map(|embed| embed.handle)) else {
        return;
    };
    let _ = bridge_call(
        "setVolume",
        &[JsValue::from_f64(handle), JsValue::from_f64(level / 100.0)],
    );
    let _ = bridge_call(
        "setMuted",
        &[JsValue::from_f64(handle), JsValue::from_bool(muted)],
    );
}

fn destroy_embed() {
    EMBED.with(|slot| {
        if let Some(embed) = slot.borrow_mut().take() {
            let _ = bridge_call("destroy", &[JsValue::from_f64(embed.handle)]);
        }
    });
}

fn load_embed(ui: Ui, name: Option<String>) {
    if ui.detached.get_untracked() {
        destroy_embed();
        return;
    }
    let Some(link) = name.as_deref().and_then(MediaLink::parse) else {
        clear_embed_error_status(ui);
        destroy_embed();
        return;
    };
    let canonical = link.canonical();
    if EMBED.with_borrow(|slot| slot.as_ref().is_some_and(|embed| embed.entry == canonical)) {
        return;
    }
    clear_embed_error_status(ui);
    destroy_embed();
    let Some(host) = ui.embed_host.get_untracked() else {
        return;
    };
    let dailymotion_player = if link.provider == Provider::Dailymotion {
        let configured = DAILYMOTION_PLAYER.with(|slot| slot.borrow().clone());
        if configured.is_none() {
            ui.status
                .set("Dailymotion playback is not configured on this server.".into());
            return;
        }
        configured
    } else {
        None
    };
    let host: JsValue = host.into();
    let access_key = link
        .access_key
        .as_deref()
        .map_or(JsValue::UNDEFINED, JsValue::from_str);
    let dailymotion_player = dailymotion_player
        .as_deref()
        .map_or(JsValue::UNDEFINED, JsValue::from_str);
    let arguments = [
        host,
        JsValue::from_str(link.provider.key()),
        JsValue::from_str(&link.id),
        access_key,
        dailymotion_player,
    ];
    match bridge_call("mount", &arguments) {
        Ok(handle) => {
            let Some(handle) = handle.as_f64() else {
                ui.status
                    .set("The embedded player could not be opened.".into());
                return;
            };
            EMBED.with(|slot| {
                *slot.borrow_mut() = Some(Embed {
                    handle,
                    entry: canonical,
                    applied_position_revision: None,
                    last_seek_at: None,
                    play_requested_at: None,
                    play_attempts: 0,
                    overlay_shown: false,
                    ended_reported: false,
                    error_reported: false,
                    last_error: String::new(),
                    shown_duration: 0.0,
                    audio_applied: false,
                })
            });
            ui.overlay.set(false);
            ui.duration.set(0.0);
            let (level, muted) = EMBED_AUDIO.with(Cell::get);
            apply_audio(level, muted);
        }
        Err(error) => ui.status.set(error),
    }
}

fn sync_embed(ui: Ui) {
    if ui.detached.get_untracked() {
        return;
    }
    let now = browser_time();
    let target = PLAYER.with_borrow(|player| {
        let state = player.target.as_ref()?;
        let elapsed = player.clock.elapsed(state.server_time, state.received, now);
        Some((
            state.position + if state.playing { elapsed } else { 0.0 },
            state.playing,
            state.position_revision,
            state
                .break_seconds
                .map(|seconds| (seconds - elapsed).max(0.0).ceil() as u64),
        ))
    });
    let Some((position, playing, position_revision, intermission)) = target else {
        return;
    };
    if ui.intermission.get_untracked() != intermission {
        ui.intermission.set(intermission);
    }
    let Some((
        handle,
        applied_position_revision,
        last_seek_at,
        play_requested_at,
        play_attempts,
        overlay_shown,
        ended_reported,
        shown_duration,
    )) = EMBED.with_borrow(|slot| {
        slot.as_ref().map(|embed| {
            (
                embed.handle,
                embed.applied_position_revision,
                embed.last_seek_at,
                embed.play_requested_at,
                embed.play_attempts,
                embed.overlay_shown,
                embed.ended_reported,
                embed.shown_duration,
            )
        })
    })
    else {
        return;
    };
    let Some(state) = read_state(handle) else {
        return;
    };
    if !state.error.is_empty() {
        let (report, show_overlay) = EMBED.with_borrow_mut(|slot| {
            slot.as_mut().map_or((false, false), |embed| {
                if embed.error_reported {
                    (false, false)
                } else {
                    embed.error_reported = true;
                    embed.last_error = state.error.clone();
                    (true, playing && state.paused)
                }
            })
        });
        if report {
            ui.status.set(state.error.clone());
            if show_overlay {
                EMBED.with_borrow_mut(|slot| {
                    if let Some(embed) = slot.as_mut() {
                        embed.overlay_shown = true;
                    }
                });
                ui.overlay.set(true);
            }
        }
        return;
    }
    EMBED.with_borrow_mut(|slot| {
        if let Some(embed) = slot.as_mut() {
            embed.error_reported = false;
            embed.last_error.clear();
        }
    });
    if !state.ready {
        return;
    }
    let audio_applied =
        EMBED.with_borrow(|slot| slot.as_ref().is_some_and(|embed| embed.audio_applied));
    if !audio_applied {
        let (level, muted) = EMBED_AUDIO.with(Cell::get);
        apply_audio(level, muted);
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.audio_applied = true;
            }
        });
    }
    if state.duration > 0.0 && (shown_duration - state.duration).abs() > 0.05 {
        ui.duration.set(state.duration);
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.shown_duration = state.duration;
            }
        });
    }
    if !ui.scrubbing.get_untracked() && state.time.is_finite() {
        ui.position.set(state.time.max(0.0));
    }
    if state.ended && playing && !ended_reported {
        if ui.role_read.get_untracked() == "host" && state.duration > 0.5 {
            send_media_control("ended", "duration", state.duration);
        }
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.ended_reported = true;
            }
        });
        return;
    }

    let mut play_attempted = false;
    let mut attempts = play_attempts;
    let mut show_overlay = false;
    if playing && state.paused && !state.ended && !state.buffering {
        if !overlay_shown
            && play_requested_at.is_none_or(|last| now - last > 2_000.0)
            && bridge_call("play", &[JsValue::from_f64(handle)]).is_ok()
        {
            attempts = attempts.saturating_add(1);
            play_attempted = true;
        }
        if !play_attempted
            && !overlay_shown
            && attempts >= 2
            && play_requested_at.is_some_and(|last| now - last >= 1_500.0)
        {
            show_overlay = true;
        }
    } else if !state.paused || state.ended {
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.play_attempts = 0;
                embed.play_requested_at = None;
                embed.overlay_shown = false;
            }
        });
        if overlay_shown {
            ui.overlay.set(false);
        }
    }
    if play_attempted {
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.play_attempts = attempts;
                embed.play_requested_at = Some(now);
            }
        });
    }
    if show_overlay {
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.overlay_shown = true;
            }
        });
        ui.overlay.set(true);
    }
    if !playing && !state.paused && !state.ended {
        let _ = bridge_call("pause", &[JsValue::from_f64(handle)]);
    }
    if state.ended {
        return;
    }

    let mut target_position = position;
    if state.duration > 0.0 {
        target_position = target_position.min((state.duration - 0.05).max(0.0));
    }
    let drift = target_position - state.time;
    let explicit = applied_position_revision != position_revision;
    let cooled_down = last_seek_at.is_none_or(|last| now - last >= 2_000.0);
    let should_seek = if explicit {
        // Starting a provider player at zero should not first seek to a fraction
        // of a second; Vimeo can reject that while its play request is pending.
        !(state.time <= 0.05 && target_position < 0.75) && drift.abs() > 0.05
    } else if state.buffering {
        false
    } else if playing && !state.paused {
        drift.abs() > 1.2 && cooled_down
    } else {
        drift.abs() > 0.35 && cooled_down
    };
    if should_seek {
        let _ = bridge_call(
            "seek",
            &[
                JsValue::from_f64(handle),
                JsValue::from_f64(target_position),
            ],
        );
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.applied_position_revision = position_revision;
                embed.last_seek_at = Some(now);
            }
        });
    } else if explicit {
        EMBED.with_borrow_mut(|slot| {
            if let Some(embed) = slot.as_mut() {
                embed.applied_position_revision = position_revision;
            }
        });
    }
}

pub(crate) fn retry_playback(ui: Ui) {
    ui.overlay.set(false);
    let previous_error = EMBED.with_borrow(|slot| {
        slot.as_ref()
            .filter(|embed| embed.error_reported)
            .map(|embed| embed.last_error.clone())
    });
    let handle = EMBED.with_borrow(|slot| slot.as_ref().map(|embed| embed.handle));
    if let Some(handle) = handle {
        let _ = bridge_call("clearError", &[JsValue::from_f64(handle)]);
    }
    EMBED.with_borrow_mut(|slot| {
        if let Some(embed) = slot.as_mut() {
            embed.overlay_shown = false;
            embed.play_requested_at = None;
            embed.play_attempts = 0;
            embed.error_reported = false;
            embed.last_error.clear();
        }
    });
    if let Some(error) = previous_error
        && ui.status_read.get_untracked() == error
    {
        ui.status.set(String::new());
    }
    apply_target(ui);
}

pub(crate) fn load_media(ui: Ui, name: Option<String>) {
    let remote = name
        .as_deref()
        .is_some_and(|name| MediaLink::parse(name).is_some());
    if remote {
        load_video(ui, None);
        load_embed(ui, name);
    } else {
        destroy_embed();
        load_video(ui, name);
    }
}

pub(crate) fn detach_media(ui: Ui) {
    reset_player_load(ui);
    if let Some(video) = ui.video.get_untracked() {
        let _ = video.pause();
        let _ = video.remove_attribute("src");
        video.load();
    }
    clear_loaded_video();
    destroy_embed();
}

pub(crate) fn clear_loaded_media() {
    clear_loaded_video();
    destroy_embed();
}

pub(crate) fn load_video(ui: Ui, name: Option<String>) {
    if ui.detached.get_untracked() {
        return;
    }
    let Some(video) = ui.video.get_untracked() else {
        return;
    };
    let changed = LOADED.with_borrow_mut(|loaded| {
        if *loaded == name {
            return false;
        }
        loaded.clone_from(&name);
        true
    });
    if changed {
        reset_player_load(ui);
        let _ = video.pause();
        if let Some(file) = name {
            video.set_src(&format!("/media/{}", encode(&file)));
        } else {
            let _ = video.remove_attribute("src");
            video.load();
        }
    }
}

pub(crate) fn apply_state(ui: Ui, value: &Value, received: f64) {
    if value["partial"] == true {
        let previous =
            PLAYER.with_borrow(|player| player.target.as_ref().and_then(|state| state.revision));
        if previous.and_then(|revision| revision.checked_add(1)) != value["revision"].as_u64() {
            probe_clock(ui);
            return;
        }
    }
    let name = value["current"].as_str().map(str::to_owned);
    let position = value["position"].as_f64().unwrap_or(0.0).max(0.0);
    let playing = value["playing"].as_bool().unwrap_or(false);
    let target = PlaybackTarget {
        position,
        playing,
        revision: value["revision"].as_u64(),
        position_revision: value["position_revision"].as_u64(),
        media_id: value["media_id"].as_u64(),
        server_time: value["server_time"].as_f64(),
        received,
        break_seconds: value["break_remaining_ms"]
            .as_f64()
            .map(|ms| ms / 1000.0)
            .or_else(|| value["schedule"]["break_remaining_seconds"].as_f64()),
    };
    PLAYER.with_borrow_mut(|player| player.target = Some(target));
    let index = value["current_index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok());
    batch(|| {
        if value["queue"].is_array() {
            let queue = string_list(&value["queue"]);
            if ui.queue.with_untracked(|current| *current != queue) {
                ui.queue.set(queue);
            }
        }
        if value["schedule"].is_object()
            && ui
                .schedule
                .with_untracked(|state| *state != value["schedule"])
        {
            ui.schedule.set(value["schedule"].clone());
        }
        if ui.current.with_untracked(|current| *current != name) {
            ui.current.set(name.clone());
        }
        if ui.current_index.get_untracked() != index {
            ui.current_index.set(index);
        }
        ui.playing.set(playing);
        ui.stopped.set(value["stopped"].as_bool().unwrap_or(false));
        if !ui.scrubbing.get_untracked() {
            ui.position.set(position);
        }
    });
    load_media(ui, name);
    apply_target(ui);
}

pub(crate) fn current_media_id() -> Option<u64> {
    PLAYER.with_borrow(|player| player.target.as_ref().and_then(|state| state.media_id))
}
pub(crate) fn reset_clock() {
    PLAYER.with_borrow_mut(|player| {
        player.clock = Clock::default();
        player.applied_position_revision = None;
    });
}
pub(crate) fn observe_clock(sent: f64, server: f64, received: f64) {
    PLAYER.with_borrow_mut(|player| player.clock.observe(sent, server, received));
}
pub(crate) fn clear_target() {
    PLAYER.with_borrow_mut(|player| player.target = None);
}
pub(crate) fn clear_loaded_video() {
    LOADED.with(|slot| *slot.borrow_mut() = None);
}
