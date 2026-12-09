use crate::state::Ui;
use js_sys::{Array, Intl::DateTimeFormat, Object, Reflect};
use leptos::prelude::*;
use serde_json::{Value, json};
use wasm_bindgen::JsValue;

fn property(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

pub(crate) fn profile(window: &web_sys::Window) -> Value {
    let navigator = window.navigator();
    let location = window.location();
    let view = match location.pathname().ok().as_deref() {
        _ if location
            .search()
            .is_ok_and(|query| query.contains("player=1")) =>
        {
            "Pop-out player"
        }
        Some("/admin") => "Admin room",
        _ => "Room",
    };
    let screen = window.screen().ok().and_then(|screen| {
        Some(format!(
            "{} × {}",
            screen.width().ok()?,
            screen.height().ok()?
        ))
    });
    let timezone = DateTimeFormat::new(&Array::new(), &Object::new()).resolved_options();
    let languages = navigator
        .languages()
        .iter()
        .filter_map(|lang| lang.as_string())
        .collect::<Vec<_>>()
        .join(", ");
    json!({
        "view": view,
        "platform": navigator.platform().ok(),
        "languages": languages,
        "timezone": property(&timezone, "timeZone").as_string(),
        "cpu": navigator.hardware_concurrency(),
        "memory": property(&navigator, "deviceMemory").as_f64(),
        "touch": navigator.max_touch_points(),
        "screen": screen,
        "pixel_ratio": window.device_pixel_ratio(),
    })
}

fn rounded(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub(crate) fn status(ui: Ui) -> Value {
    let Some(window) = web_sys::window() else {
        return Value::Null;
    };
    let viewport = window.inner_width().ok().and_then(|width| {
        Some(format!(
            "{} × {}",
            width.as_f64()?,
            window.inner_height().ok()?.as_f64()?
        ))
    });
    let navigator = window.navigator();
    let connection = property(&navigator, "connection");
    let mut diagnostics = json!({
        "viewport": viewport,
        "visibility": window.document().map(|doc| if doc.hidden() { "Hidden" } else { "Visible" }),
        "online": navigator.on_line(),
        "network": property(&connection, "effectiveType").as_string(),
        "downlink": property(&connection, "downlink").as_f64(),
        "network_rtt": property(&connection, "rtt").as_f64(),
        "save_data": property(&connection, "saveData").as_bool(),
        "media": ui.current.get_untracked(),
    });

    let player_state = if ui.detached.get_untracked() {
        "Detached"
    } else if let Some(video) = ui.video.get_untracked() {
        let error = video.error();
        let position = video.current_time();
        let buffered = video.buffered();
        let buffer = (0..buffered.length()).find_map(|index| {
            let start = buffered.start(index).ok()?;
            let end = buffered.end(index).ok()?;
            (start <= position && position <= end).then_some(end - position)
        });
        let player_state = if error.is_some() {
            "Error"
        } else if !video.has_attribute("src") {
            "No media"
        } else if ui.overlay.get_untracked() {
            "Autoplay blocked"
        } else if video.ended() {
            "Ended"
        } else if video.seeking() {
            "Seeking"
        } else if video.paused() {
            "Paused"
        } else if video.ready_state() < 3 {
            "Buffering"
        } else {
            "Playing"
        };
        if video.has_attribute("src") {
            diagnostics["position"] = json!(rounded(position));
            diagnostics["duration"] = json!(rounded(video.duration()));
            diagnostics["buffer"] = json!(buffer.map(rounded));
            diagnostics["rate"] = json!(rounded(video.playback_rate()));
            diagnostics["volume"] = json!(rounded(video.volume() * 100.0));
            diagnostics["muted"] = json!(video.muted());
            diagnostics["ready"] = json!(
                [
                    "No data",
                    "Metadata",
                    "Current frame",
                    "Future frames",
                    "Enough data"
                ]
                .get(usize::from(video.ready_state()))
            );
            diagnostics["media_network"] = json!(
                ["Empty", "Idle", "Loading", "No source"].get(usize::from(video.network_state()))
            );
            diagnostics["media_error"] = json!(error.map(|error| error.code()));
            if video.video_width() > 0 {
                diagnostics["resolution"] = json!(format!(
                    "{} × {}",
                    video.video_width(),
                    video.video_height()
                ));
            }
        }
        player_state
    } else {
        "No player"
    };
    diagnostics["player"] = json!(player_state);
    diagnostics
}
