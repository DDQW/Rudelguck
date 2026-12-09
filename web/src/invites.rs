use crate::{
    browser::encode,
    timezone::{format_timestamp, invite_formatter, schedule_formatter},
};
use gloo_net::http::Request;
use leptos::{html, prelude::*};
use serde::Deserialize;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

#[derive(Deserialize)]
struct Movie {
    title: String,
    start_ms: Option<i64>,
    break_after_seconds: u64,
}

#[derive(Deserialize)]
struct Invite {
    name: String,
    room: String,
    start_ms: i64,
    end_ms: Option<i64>,
    movies: Vec<Movie>,
}

fn calendar_text(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace("\r\n", "\\n")
        .replace(['\r', '\n'], "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn calendar_line(output: &mut String, line: &str) {
    let mut width = 0;
    for ch in line.chars() {
        if width + ch.len_utf8() > 75 {
            output.push_str("\r\n ");
            width = 1;
        }
        output.push(ch);
        width += ch.len_utf8();
    }
    output.push_str("\r\n");
}

fn utc_calendar_time(ms: i64) -> String {
    let iso = js_sys::Date::new(&JsValue::from_f64(ms as f64)).to_iso_string();
    let iso = iso.as_string().unwrap_or_default();
    iso.split('.')
        .next()
        .unwrap_or_default()
        .replace(['-', ':'], "")
        + "Z"
}

fn calendar(invite: &Invite, token: &str, url: &str) -> String {
    let mut content = String::new();
    let lines = invite
        .movies
        .iter()
        .map(|movie| movie.title.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for line in [
        "BEGIN:VCALENDAR".into(),
        "VERSION:2.0".into(),
        "PRODID:-//Rudelguck//Movie Night//EN".into(),
        "BEGIN:VEVENT".into(),
        format!("UID:{token}@rudelguck"),
        format!("DTSTAMP:{}", utc_calendar_time(js_sys::Date::now() as i64)),
        format!("DTSTART:{}", utc_calendar_time(invite.start_ms)),
        format!("SUMMARY:{}", calendar_text(&invite.name)),
        format!(
            "DESCRIPTION:{}",
            calendar_text(&format!("{lines}\n\nJoin at {url}"))
        ),
        format!("URL:{url}"),
    ] {
        calendar_line(&mut content, &line);
    }
    if let Some(end) = invite.end_ms {
        calendar_line(&mut content, &format!("DTEND:{}", utc_calendar_time(end)));
    }
    content.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    format!("data:text/calendar;charset=utf-8,{}", encode(&content))
}

#[component]
pub(crate) fn InvitePage(token: String) -> impl IntoView {
    let state = RwSignal::new_local(None::<Result<Invite, &'static str>>);
    let requested = token.clone();
    spawn_local(async move {
        let invite = match Request::get(&format!("/api/movie-night-invites/{}", encode(&requested)))
            .send()
            .await
        {
            Ok(response) if response.ok() => response
                .json::<Invite>()
                .await
                .map_err(|_| "Could not read the invitation."),
            Ok(response) if response.status() == 404 => {
                Err("This invitation is no longer available.")
            }
            _ => Err("Could not load the invitation. Reload to try again."),
        };
        if let Ok(invite) = &invite
            && let Some(document) = web_sys::window().and_then(|window| window.document())
        {
            document.set_title(&format!("{} · Rudelguck", invite.name));
        }
        state.set(Some(invite));
    });
    view! {
        <main class="night-invite-page">
            <section class="night-invite-card" aria-label="Movie-night invitation">
                {move || state.with(|data| match data {
                    Some(Ok(invite)) => {
                        let format = schedule_formatter();
                        let start = format_timestamp(&invite_formatter(), invite.start_ms).unwrap_or_default();
                        let url = web_sys::window().and_then(|window| window.location().origin().ok())
                            .map(|origin| format!("{origin}/night/{token}")).unwrap_or_default();
                        let entries = invite.movies.iter().map(|movie| {
                            let time = movie.start_ms.and_then(|ms| format_timestamp(&format, ms));
                            let pause = movie.break_after_seconds;
                            view! {
                                <li>
                                    <strong>{movie.title.clone()}</strong>
                                    {time.map(|time| view! { <span>{time}</span> })}
                                    {(pause > 0).then(|| view! { <small>{format!("{} min intermission follows", pause.div_ceil(60))}</small> })}
                                </li>
                            }
                        }).collect_view();
                        view! {
                            <header><p>{invite.room.clone()}</p><h1>{invite.name.clone()}</h1>
                                <p class="night-invite-time">{start}" · Your local time"</p></header>
                            <h2>"Lineup"</h2>
                            <ol class="night-invite-lineup">{entries}</ol>
                            <div class="night-invite-actions">
                                <a class="button-primary" href="/">"Join room"</a>
                                <a class="night-calendar-link" href=calendar(invite, &token, &url) download="rudelguck-movie-night.ics">"Add to calendar"</a>
                            </div>
                        }.into_any()
                    },
                    Some(Err(message)) => view! { <h1>"Movie-night invitation"</h1><p role="status">{*message}</p><a href="/">"Go to Rudelguck"</a> }.into_any(),
                    None => view! { <p role="status">"Loading invitation…"</p> }.into_any(),
                })}
            </section>
        </main>
    }
}

#[component]
pub(crate) fn ShareNight(id: Signal<Option<String>>) -> impl IntoView {
    let link = RwSignal::new(String::new());
    let status = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let field = NodeRef::<html::Input>::new();
    Effect::new(move |_| {
        id.track();
        link.set(String::new());
        status.set(String::new());
    });
    let update = move |revoke: bool| {
        let Some(night) = id.get_untracked() else {
            return;
        };
        busy.set(true);
        status.set(String::new());
        spawn_local(async move {
            let endpoint = format!("/api/admin/movie-nights/{}/invite", encode(&night));
            let response = if revoke {
                Request::delete(&endpoint)
            } else {
                Request::post(&endpoint)
            }
            .send()
            .await;
            #[derive(Deserialize)]
            struct Link {
                path: String,
            }
            let result = match response {
                Ok(response) if response.ok() && revoke => Ok(None),
                Ok(response) if response.ok() => response
                    .json::<Link>()
                    .await
                    .map(Some)
                    .map_err(|_| "Could not read the invite link.".to_owned()),
                Ok(response) => Err(response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Could not update the invite link.".into())),
                Err(_) => Err("Could not update the invite link. Try again.".into()),
            };
            if id.try_get_untracked().flatten().as_ref() != Some(&night) {
                let _ = busy.try_set(false);
                return;
            }
            match result {
                Ok(None) => {
                    link.set(String::new());
                    status.set("Invite link revoked.".into());
                }
                Ok(Some(data)) => {
                    let origin = web_sys::window()
                        .and_then(|window| window.location().origin().ok())
                        .unwrap_or_default();
                    link.set(format!("{origin}{}", data.path));
                }
                Err(error) => status.set(error),
            }
            busy.set(false);
        });
    };
    view! {
        <div class="night-share" hidden=move || id.with(Option::is_none)>
            <button type="button" class="button-compact text-action" disabled=move || busy.get()
                hidden=move || !link.with(String::is_empty) on:click=move |_| update(false)>"Share invite"</button>
            <div class="night-share-controls" hidden=move || link.with(String::is_empty)>
                <input node_ref=field readonly aria-label="Movie-night invite link" prop:value=move || link.get()
                    on:focus=move |_| { if let Some(input) = field.get_untracked() { input.select(); } } />
                <button type="button" class="button-compact text-action" on:click=move |_| {
                    let Some(window) = web_sys::window() else { return };
                    let value = link.get_untracked();
                    if let Some(input) = field.get_untracked() { let _ = input.focus(); input.select(); }
                    let clipboard = js_sys::Reflect::get(&window.navigator(), &"clipboard".into())
                        .ok().and_then(|value| value.dyn_into::<web_sys::Clipboard>().ok());
                    let Some(clipboard) = clipboard else {
                        status.set("Link selected. Copy it to share.".into());
                        return;
                    };
                    let write = clipboard.write_text(&value);
                    spawn_local(async move {
                        let message = if JsFuture::from(write).await.is_ok() { "Invite link copied." }
                            else { "Link selected. Copy it to share." };
                        let _ = status.try_set(message.into());
                    });
                }>"Copy link"</button>
                <a href=move || link.get() target="_blank" rel="noopener noreferrer">"Open invite"</a>
                <button type="button" class="button-compact text-action" disabled=move || busy.get()
                    on:click=move |_| update(true)>"Revoke link"</button>
            </div>
            <small role="status">{move || status.get()}</small>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_text_cannot_create_properties_and_folds_on_utf8_boundaries() {
        let text = format!(
            "DESCRIPTION:{}",
            calendar_text(&format!("{},;\\\r\nBEGIN:VEVENT", "🎬".repeat(36)))
        );
        let mut folded = String::new();
        calendar_line(&mut folded, &text);
        assert!(folded.split("\r\n").all(|line| line.len() <= 75));
        assert_eq!(folded.replace("\r\n ", "").trim_end(), text);
        assert!(text.ends_with("\\,\\;\\\\\\nBEGIN:VEVENT"));
    }
}
