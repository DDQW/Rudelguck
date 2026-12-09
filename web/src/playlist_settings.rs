use crate::icons::{ActionIcon, Icon};
use crate::{
    browser::{encode, local_datetime},
    connection::send,
    library::{MovieUpload, WebVideoAdd, delete_file, delete_web_video, refresh_library},
    playlist::movie_title,
    state::Ui,
    timezone::{browser_zone, schedule_formatter, start_time},
};
use leptos::prelude::*;
use rudelguck_media::MediaLink;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

#[component]
pub(crate) fn PlaylistSettings(
    ui: Ui,
    metadata: ReadSignal<Value>,
    files: ReadSignal<Vec<String>>,
    settings_tab: ReadSignal<String>,
    role: ReadSignal<String>,
    status: ReadSignal<String>,
) -> impl IntoView {
    let is_host = move || role.get() == "host";
    let schedule = ui.schedule;
    let (edit_file, set_edit_file) = signal(None::<String>);
    let (edit_title, set_edit_title) = signal(String::new());
    let (edit_imdb, set_edit_imdb) = signal(String::new());
    let (edit_tmdb, set_edit_tmdb) = signal(String::new());
    let imdb_rating = RwSignal::new(String::new());
    let tmdb_rating = RwSignal::new(String::new());
    let (edit_metacritic, set_edit_metacritic) = signal(String::new());
    let (edit_duration, set_edit_duration) = signal(String::new());
    let (edit_status, set_edit_status) = signal(String::new());
    let (link_status, set_link_status) = signal(String::new());
    let drafts = RwSignal::new(Vec::<String>::new());
    let nights = move || {
        let (mut saved, active) = schedule.with(|state| {
            let ids = state["nights"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|night| night["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            (ids, state["night_id"].as_str().map(str::to_owned))
        });
        for draft in drafts.get() {
            if !saved.contains(&draft) && active.as_ref() != Some(&draft) {
                saved.push(draft);
            }
        }
        saved
    };
    Effect::new(move |_| {
        schedule.with(|state| {
            if let Some(saved) = state["nights"].as_array() {
                drafts.update(|drafts| {
                    drafts.retain(|id| !saved.iter().any(|night| night["id"] == *id))
                });
            }
        });
    });
    let (upload_progress, set_upload_progress) = signal(String::new());
    let open_metadata = move |file: String| {
        let current = metadata.get_untracked();
        let meta = &current["items"][file.as_str()];
        set_edit_title.set(meta["title"].as_str().unwrap_or_default().to_owned());
        imdb_rating.set(
            meta["imdb_rating"]
                .as_f64()
                .map(|score| score.to_string())
                .unwrap_or_default(),
        );
        tmdb_rating.set(
            meta["tmdb_rating"]
                .as_f64()
                .map(|score| score.to_string())
                .unwrap_or_default(),
        );
        set_edit_imdb.set(meta["imdb"].as_str().unwrap_or("").to_string());
        set_edit_tmdb.set(meta["tmdb"].as_str().unwrap_or("").to_string());
        set_edit_metacritic.set(meta["metacritic"].as_str().unwrap_or("").to_string());
        set_edit_duration.set(
            meta["duration_ms"]
                .as_u64()
                .map(length_label)
                .unwrap_or_default(),
        );
        set_edit_status.set(String::new());
        set_edit_file.set(Some(file));
    };
    let save_metadata = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if !is_host() {
            return;
        }
        let Some(file) = edit_file.get_untracked() else {
            return;
        };
        if MediaLink::parse(&file).is_some() {
            let duration_seconds = match parse_length(&edit_duration.get_untracked()) {
                Ok(duration) => duration,
                Err(()) => {
                    set_edit_status.set("Enter a length such as 1:23:45 or 23:45.".into());
                    return;
                }
            };
            let payload = json!({
                "url": file,
                "title": edit_title.get_untracked().trim(),
                "duration_seconds": duration_seconds,
            });
            spawn_local(async move {
                let request = match gloo_net::http::Request::post("/api/web-videos").json(&payload)
                {
                    Ok(request) => request,
                    Err(_) => {
                        set_edit_status.set("Could not save".into());
                        return;
                    }
                };
                match request.send().await {
                    Ok(response) if response.ok() => {
                        if let Ok(updated) = response.json::<Value>().await {
                            ui.metadata
                                .set(json!({"items":updated["metadata"].clone()}));
                        }
                        set_edit_file.set(None);
                    }
                    Ok(response) => {
                        let message = response.text().await.unwrap_or_default();
                        set_edit_status.set(if message.is_empty() {
                            format!("Could not save (HTTP {})", response.status().clone())
                        } else {
                            message
                        });
                    }
                    Err(_) => set_edit_status.set("Could not save".into()),
                }
            });
            return;
        }
        let parse_rating = |draft: String, link: &str| -> Result<Option<f64>, ()> {
            if draft.trim().is_empty() {
                return Ok(None);
            }
            draft
                .parse::<f64>()
                .ok()
                .filter(|score| (0.0..=10.0).contains(score) && !link.is_empty())
                .map(Some)
                .ok_or(())
        };
        let imdb = edit_imdb.get_untracked();
        let tmdb = edit_tmdb.get_untracked();
        let (Ok(imdb_score), Ok(tmdb_score)) = (
            parse_rating(imdb_rating.get_untracked(), imdb.trim()),
            parse_rating(tmdb_rating.get_untracked(), tmdb.trim()),
        ) else {
            set_edit_status.set("Ratings need a matching link and a score from 0 to 10.".into());
            return;
        };
        let payload = json!({"title":edit_title.get_untracked().trim(),
            "imdb":imdb.trim(), "imdb_rating":imdb_score,
            "tmdb":tmdb.trim(), "tmdb_rating":tmdb_score,
            "metacritic":edit_metacritic.get_untracked().trim()});
        spawn_local(async move {
            let request = match gloo_net::http::Request::post(&format!(
                "/api/media/metadata/{}",
                encode(&file)
            ))
            .json(&payload)
            {
                Ok(req) => req,
                Err(_) => {
                    set_edit_status.set("Invalid metadata".into());
                    return;
                }
            };
            match request.send().await {
                Ok(response) if response.ok() => {
                    if let Ok(updated) = response.json::<Value>().await {
                        ui.metadata.set(updated);
                    }
                    set_edit_file.set(None);
                }
                Ok(response) => {
                    set_edit_status.set(format!("Could not save (HTTP {})", response.status()))
                }
                Err(_) => set_edit_status.set("Could not save".into()),
            }
        });
    };
    let editing_remote = Signal::derive(move || {
        edit_file.with(|file| {
            file.as_deref()
                .is_some_and(|file| MediaLink::parse(file).is_some())
        })
    });
    view! {
        <div class="manager-tab-content playlist-settings" hidden=move || settings_tab.get() != "playlist" || !is_host()>
        <datalist id="rudelguck-schedule-times">
            {(0..24).flat_map(|hour| [0, 15, 30, 45].map(move |minute| format!("{hour:02}:{minute:02}")))
                .map(|clock| view! { <option value=clock></option> }).collect_view()}
        </datalist>
        <div class="playlist-manager-columns" hidden=move || edit_file.get().is_some()>
            <div class="manager-column">
                <div class="manager-scroll schedule-editor">
                    <div class="manager-heading">
                        <div><h3>"Movie nights"</h3><small>{browser_zone()}</small></div>
                        <button type="button" title="New movie night" aria-label="New movie night" class="button-compact"
                            on:click=move |_| {
                                let id = format!("night-{}-{:x}", js_sys::Date::now() as i64, (js_sys::Math::random() * u64::MAX as f64) as u64);
                                drafts.update(|drafts| drafts.push(id));
                            }>"New night"</button>
                    </div>
                    <Show when=move || schedule.with(|plan|plan["active_night"]==true)>
                        <NightEditor id=String::new() active=true schedule metadata files drafts open_metadata=Callback::new(open_metadata) />
                    </Show>
                    <For each=nights key=|id|id.clone() children=move |id|view! {
                        <NightEditor id schedule metadata files drafts open_metadata=Callback::new(open_metadata) />
                    }/>
                    <p class="lineup-empty" hidden=move || !nights().is_empty() || schedule.with(|plan|plan["active_night"]==true)>
                        "Choose New night to start a lineup."
                    </p>
                </div>
            </div>
            <section class="manager-column">
                <div class="manager-heading"><h3>"Media library"</h3><button class="button-compact" title="Refresh library" aria-label="Refresh library" on:click=move |_| refresh_library(ui)>"Refresh"</button></div>
                <div class="manager-scroll">
                    {move || files.get().into_iter().map(|file| {
                        let delete=file.clone();
                        let edit_name=file.clone();
                        let title_file=file.clone();
                        let remote=MediaLink::parse(&file).is_some();
                        view! {<div class="manager-row">
                            <span class="manager-filename" title=file.clone()>{move || metadata.with(|data| movie_title(&title_file, &data["items"][title_file.as_str()]))}</span>
                            <div class="manager-actions">
                                <button class="button-compact" title="Edit title and links" aria-label="Edit title and links" on:click=move |_| open_metadata(edit_name.clone())><ActionIcon icon=Icon::Edit /></button>
                                <button class="button-compact danger-action" title="Delete from library" aria-label="Delete from library" on:click=move |_| {
                                    if remote {
                                        let title=metadata.with_untracked(|data| movie_title(&delete, &data["items"][delete.as_str()]));
                                        delete_web_video(delete.clone(), title, ui, set_upload_progress);
                                    } else {
                                        delete_file(delete.clone(),ui,set_upload_progress);
                                    }
                                }><ActionIcon icon=Icon::Delete /></button>
                            </div>
                        </div>}
                    }).collect_view()}
                </div>
                <WebVideoAdd status=set_link_status ui />
                <div class="manager-status" hidden=move || link_status.with(String::is_empty) role="status">{move || link_status.get()}</div>
                <MovieUpload status=set_upload_progress ui />
            </section>
        </div>
        <div class="manager-status" hidden=move || status.with(String::is_empty) role="status">{move || status.get()}</div>
        <div class="manager-status" hidden=move || edit_file.get().is_some() || upload_progress.get().is_empty() role="status">{move || upload_progress.get()}</div>
        <form class="media-metadata-editor" hidden=move || edit_file.get().is_none() on:submit=save_metadata>
            <div class="metadata-editor-heading"><strong>{move || edit_file.get().unwrap_or_default()}</strong>
                <button type="button" class="button-compact" on:click=move |_| set_edit_file.set(None)>"Close"</button></div>
            <label class="metadata-wide">"Display title"<input maxlength="160" aria-label="Display title"
                placeholder=move || edit_file.with(|file| file.as_ref().map(|file| movie_title(file, &Value::Null))) prop:value=move || edit_title.get()
                on:input=move |e|set_edit_title.set(event_target_value(&e)) /></label>
            <label hidden=move || !editing_remote.get()>"Length (h:mm:ss or mm:ss)"<input aria-label="Video length" placeholder="e.g. 1:23:45"
                prop:value=move || edit_duration.get() on:input=move |e|set_edit_duration.set(event_target_value(&e)) /></label>
            <label hidden=editing_remote>"IMDb link"<input aria-label="IMDb URL" placeholder="https://www.imdb.com/title/..." prop:value=move || edit_imdb.get()
                on:input=move |e|set_edit_imdb.set(event_target_value(&e)) /></label>
            <label hidden=editing_remote>"Rating / 10"<input aria-label="IMDb rating (out of 10)" type="number" min="0" max="10" step="0.1" prop:value=move || imdb_rating.get()
                on:input=move |e|imdb_rating.set(event_target_value(&e)) /></label>
            <label hidden=editing_remote>"TMDB link"<input aria-label="TMDB URL" placeholder="https://www.themoviedb.org/movie/..." prop:value=move || edit_tmdb.get()
                on:input=move |e|set_edit_tmdb.set(event_target_value(&e)) /></label>
            <label hidden=editing_remote>"Rating / 10"<input aria-label="TMDB rating (out of 10)" type="number" min="0" max="10" step="0.1" prop:value=move || tmdb_rating.get()
                on:input=move |e|tmdb_rating.set(event_target_value(&e)) /></label>
            <label class="metadata-wide" hidden=editing_remote>"Metacritic link"<input aria-label="Metacritic URL" placeholder="https://www.metacritic.com/movie/..." prop:value=move || edit_metacritic.get()
                on:input=move |e|set_edit_metacritic.set(event_target_value(&e)) /></label>
            <div class="metadata-editor-footer"><span role="status">{move || edit_status.get()}</span><button class="button-primary" type="submit">"Save"</button></div>
        </form>
        </div>
    }
}

fn length_label(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

fn parse_length(input: &str) -> Result<Option<u64>, ()> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let parts = input.split(':').collect::<Vec<_>>();
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(());
    }
    let seconds = match parts.as_slice() {
        [seconds] => seconds.parse::<u64>().map_err(|_| ())?,
        [minutes, seconds] => {
            let seconds = seconds.parse::<u64>().map_err(|_| ())?;
            if seconds >= 60 {
                return Err(());
            }
            minutes
                .parse::<u64>()
                .map_err(|_| ())?
                .checked_mul(60)
                .and_then(|minutes| minutes.checked_add(seconds))
                .ok_or(())?
        }
        [hours, minutes, seconds] => {
            let minutes = minutes.parse::<u64>().map_err(|_| ())?;
            let seconds = seconds.parse::<u64>().map_err(|_| ())?;
            if minutes >= 60 || seconds >= 60 {
                return Err(());
            }
            hours
                .parse::<u64>()
                .map_err(|_| ())?
                .checked_mul(3600)
                .and_then(|hours| hours.checked_add(minutes * 60))
                .and_then(|time| time.checked_add(seconds))
                .ok_or(())?
        }
        _ => return Err(()),
    };
    if !(1..=172_800).contains(&seconds) {
        return Err(());
    }
    Ok(Some(seconds))
}

fn normalize_clock(clock: &str) -> Option<String> {
    let clock = clock.trim();
    let (hours, minutes) = if let Some(parts) = clock.split_once(':') {
        parts
    } else if matches!(clock.len(), 3 | 4) && clock.bytes().all(|byte| byte.is_ascii_digit()) {
        clock.split_at(clock.len() - 2)
    } else {
        return None;
    };
    if !(1..=2).contains(&hours.len())
        || minutes.len() != 2
        || !hours
            .bytes()
            .chain(minutes.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let hours = hours.parse::<u8>().ok().filter(|&hours| hours < 24)?;
    let minutes = minutes.parse::<u8>().ok().filter(|&minutes| minutes < 60)?;
    Some(format!("{hours:02}:{minutes:02}"))
}

fn parse_start(day: &str, clock: &str) -> Result<Option<i64>, &'static str> {
    if clock.is_empty() {
        return Ok(None);
    }
    let Some(clock) = normalize_clock(clock) else {
        return Err("Enter a 24-hour time, for example 0200 or 02:00.");
    };
    if day.is_empty() {
        return Ok(None);
    }
    let value = format!("{day}T{clock}");
    let time = js_sys::Date::parse(&value) as i64;
    if time <= 0 || local_datetime(time) != value {
        return Err("Choose a valid date and time in your timezone.");
    }
    Ok(Some(time))
}

#[component]
fn StartFields(
    date: RwSignal<String>,
    clock: RwSignal<String>,
    save: Callback<()>,
) -> impl IntoView {
    view! {
        <input type="date" aria-label="Start date" prop:value=move || date.get()
            on:change=move |event| {date.set(event_target_value(&event)); save.run(());} />
        <input class="schedule-clock" aria-label="Start time (24-hour HH:MM)" maxlength="5" placeholder="HH:MM" inputmode="numeric"
            list="rudelguck-schedule-times" prop:value=move || clock.get()
            on:change=move |event| {
                let raw=event_target_value(&event);
                let value=normalize_clock(&raw).unwrap_or(raw);
                if let Some(input)=event.target().and_then(|target|target.dyn_into::<HtmlInputElement>().ok()) {
                    input.set_value(&value);
                }
                clock.set(value);save.run(());
            }
            on:keydown=move |event: web_sys::KeyboardEvent| {
                if event.key()=="Enter" && let Some(input)=event.target().and_then(|target|target.dyn_into::<HtmlInputElement>().ok()) {
                    let _=input.blur();
                }
            } />
    }
}

#[component]
fn NightEditor(
    id: String,
    schedule: RwSignal<Value>,
    files: ReadSignal<Vec<String>>,
    metadata: ReadSignal<Value>,
    drafts: RwSignal<Vec<String>>,
    open_metadata: Callback<String>,
    #[prop(optional)] active: bool,
) -> impl IntoView {
    let lookup_id = id.clone();
    let persisted = Memo::new(move |_| {
        schedule.with(|state| {
            if active {
                return state.clone();
            }
            state["nights"]
                .as_array()
                .and_then(|nights| nights.iter().find(|night| night["id"] == lookup_id))
                .cloned()
                .unwrap_or_default()
        })
    });
    let date = RwSignal::new(String::new());
    let clock = RwSignal::new(String::new());
    let lineup = RwSignal::new(Vec::<(String, u64)>::new());
    let status = RwSignal::new("");
    let add = NodeRef::<leptos::html::Select>::new();
    Effect::new(move |_| {
        persisted.with(|night| {
            if night.is_null() {
                return;
            }
            let local = night["start_ms"]
                .as_i64()
                .map(local_datetime)
                .unwrap_or_default();
            let (day, time) = local.split_once('T').unwrap_or_default();
            if night["start_ms"].is_i64() {
                date.set(day.into());
                clock.set(time.into());
            }
            lineup.set(
                crate::connection::string_list(&night["queue"])
                    .into_iter()
                    .enumerate()
                    .map(|(i, file)| (file, night["breaks_after"][i].as_u64().unwrap_or(0)))
                    .collect(),
            );
            status.set("");
        });
    });
    let save_id = id.clone();
    let save = Callback::new(move |_| {
        status.set("");
        let day = date.get_untracked();
        let time = clock.get_untracked();
        let unchanged = persisted.with_untracked(|night| {
            night["start_ms"]
                .as_i64()
                .filter(|start| local_datetime(*start) == format!("{day}T{time}"))
        });
        let start =
            match unchanged.map_or_else(|| parse_start(&day, &time), |start| Ok(Some(start))) {
                Ok(start) => start,
                Err(message) => {
                    status.set(message);
                    return;
                }
            };
        let movies = lineup.get_untracked();
        let (queue, breaks_after): (Vec<_>, Vec<_>) = movies.into_iter().unzip();
        if persisted.with_untracked(|night| {
            night["start_ms"] == json!(start)
                && night["queue"] == json!(queue)
                && night["breaks_after"] == json!(breaks_after)
        }) {
            return;
        }
        send(json!({"type":"schedule","action":"save_night","night":{
            "id":save_id,"start_ms":start,"queue":queue,"breaks_after":breaks_after
        }}));
    });
    let name = Signal::derive(move || {
        persisted.with(|night| night["name"].as_str().unwrap_or_default().to_owned())
    });
    let rename_id = id.clone();
    let rename = Callback::new(move |title: String| {
        let id = (!active).then_some(&rename_id);
        send(
            json!({"type":"schedule","action":"rename_night","id":id,"name":title,
            "create":persisted.with_untracked(Value::is_null)}),
        );
    });
    let play_id = id.clone();
    let invite_id = Memo::new(move |_| {
        persisted.with(|night| {
            let key = if active { "night_id" } else { "id" };
            if night["start_ms"].is_i64()
                && night["queue"]
                    .as_array()
                    .is_some_and(|queue| !queue.is_empty())
                && (!active || night["enabled"] == true)
            {
                night[key].as_str().map(str::to_owned)
            } else {
                None
            }
        })
    });
    view! {
        <section class="night-editor" class:active-night=active>
            <div class="night-editor-header">
                <NightName name fallback="Movie night" on_rename=rename />
                {if active {
                    view! { <span class="active-night-label">"In the room"</span> }.into_any()
                } else {
                    view! { <div class="schedule-fields"><StartFields date clock save /></div> }.into_any()
                }}
                <button type="button" class="button-compact danger-action" title="Remove movie night" aria-label="Remove movie night" hidden=active
                    on:click=move |_| {
                        send(json!({"type":"schedule","action":"remove_night","id":id}));
                        drafts.update(|drafts|drafts.retain(|draft|draft!=&id));
                    }><ActionIcon icon=Icon::Delete /></button>
            </div>
            <ol class="night-movies">
                {move || {
                    let movies=lineup.get();
                    let len=movies.len();
                    movies.into_iter().enumerate().map(|(index,(file,seconds))| {
                        let title=metadata.with(|data|movie_title(&file,&data["items"][file.as_str()]));
                        view! {
                            <li class="manager-row queue-row">
                                <div class="manager-movie">
                                    <span class="manager-filename" title=file.clone()>{title}</span>
                                    <MovieStart plan=persisted.into() index />
                                </div>
                                <label class="schedule-break-field" title="Break before the next movie">
                                    <span>"Break (min)"</span>
                                    <input type="number" min="0" max="360" step="1" aria-label="Break after movie"
                                        prop:value=(seconds/60).to_string()
                                        on:change=move |event| {
                                            if let Ok(minutes)=event_target_value(&event).parse::<u64>() && minutes<=360 {
                                                if active {send(json!({"type":"schedule","action":"break","index":index,"minutes":minutes}));}
                                                else {lineup.update(|items|items[index].1=minutes*60);save.run(());}
                                            }
                                        } />
                                </label>
                                <div class="manager-actions">
                                    <button type="button" title="Edit title and links" aria-label="Edit title and links"
                                        on:click=move |_|open_metadata.run(file.clone())><ActionIcon icon=Icon::Edit /></button>
                                    <button type="button" title="Move up" aria-label="Move up" disabled=index==0
                                        on:click=move |_|{if active {send(json!({"type":"playlist","action":"move","index":index,"to":index.saturating_sub(1)}));}
                                            else {lineup.update(|items|items.swap(index,index-1));save.run(());}}><ActionIcon icon=Icon::Up /></button>
                                    <button type="button" title="Move down" aria-label="Move down" disabled=index+1==len
                                        on:click=move |_|{if active {send(json!({"type":"playlist","action":"move","index":index,"to":index+1}));}
                                            else {lineup.update(|items|items.swap(index,index+1));save.run(());}}><ActionIcon icon=Icon::Down /></button>
                                    <button type="button" title="Remove from movie night" aria-label="Remove from movie night"
                                        on:click=move |_|{if active {send(json!({"type":"playlist","action":"remove","index":index}));}
                                            else {lineup.update(|items|{items.remove(index);});save.run(());}}><ActionIcon icon=Icon::Remove /></button>
                                </div>
                            </li>
                        }
                    }).collect_view()
                }}
            </ol>
            <form class="night-add-movie" on:submit=move |event:web_sys::SubmitEvent|{
                event.prevent_default();
                if let Some(select)=add.get_untracked() {
                    let file=select.value();
                    if !file.is_empty() && lineup.with_untracked(|items|items.len()<100) {
                        select.set_value("");
                        if active {send(json!({"type":"playlist","action":"add","name":file}));}
                        else {lineup.update(|items|items.push((file,0)));save.run(());}
                    }
                }
            }>
                <select node_ref=add required aria-label="Choose a movie">
                    <option value="">"Choose a movie"</option>
                    {move || files.get().into_iter().map(|file|{
                        let title=metadata.with(|data|movie_title(&file,&data["items"][file.as_str()]));
                        view!{<option value=file>{title}</option>}
                    }).collect_view()}
                </select>
                <button type="submit" class="text-action">"Add movie"</button>
            </form>
            <button type="button" class="button-compact text-action night-play-now"
                hidden=move || active || persisted.with(|night| night["queue"].as_array().is_none_or(Vec::is_empty))
                on:click=move |_|send(json!({"type":"schedule","action":"play_night","id":play_id}))>"Play now"</button>
            <Show when=move || invite_id.with(Option::is_some)>
                <crate::invites::ShareNight id=invite_id.into() />
            </Show>
            <p class="night-status settings-error" role="status" hidden=move || status.get().is_empty()>{move || status.get()}</p>
        </section>
    }
}
#[component]
fn NightName(
    name: Signal<String>,
    fallback: &'static str,
    on_rename: Callback<String>,
) -> impl IntoView {
    let editing = RwSignal::new(false);
    let draft = RwSignal::new(String::new());
    let field = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if editing.get()
            && let Some(input) = field.get()
        {
            let _ = input.focus();
            input.select();
        }
    });
    view! {
        <div class="night-title">
            <div class="night-title-label" hidden=move || editing.get()>
                <h3>{move || { let title=name.get(); if title.is_empty() {fallback.into()} else {title} }}</h3>
                <button type="button" class="button-compact text-action"
                    on:click=move |_|{draft.set(name.get_untracked());editing.set(true);}>"Rename"</button>
            </div>
            <form class="night-rename" hidden=move || !editing.get() on:submit=move |event:web_sys::SubmitEvent| {
                event.prevent_default();
                let title=draft.get_untracked().trim().to_owned();
                if title!=name.get_untracked() {on_rename.run(title);}
                editing.set(false);
            }>
                <input type="text" class="night-name" aria-label="Movie night name" maxlength="64" placeholder=fallback
                    node_ref=field prop:value=move || draft.get() on:input=move |event|draft.set(event_target_value(&event))
                    on:keydown=move |event:web_sys::KeyboardEvent| {
                        if event.key()=="Escape" {event.prevent_default();editing.set(false);}
                    } />
                <button type="submit" class="button-compact text-action">"Save"</button>
            </form>
        </div>
    }
}

#[component]
fn MovieStart(plan: Signal<Value>, index: usize) -> impl IntoView {
    let time = move || {
        plan.with(|plan| {
            let entry = plan["timeline"].as_array()?.iter().find(|entry| {
                entry["kind"] == "movie" && entry["index"].as_u64() == Some(index as u64)
            })?;
            start_time(&schedule_formatter(), entry)
        })
    };
    view! {
        <small class="manager-movie-start" hidden=move || time().is_none()>{move || time()}</small>
    }
}

#[cfg(test)]
mod tests {
    use super::{length_label, normalize_clock, parse_length};

    #[test]
    fn video_lengths_accept_hours_minutes_or_plain_seconds() {
        assert_eq!(parse_length(""), Ok(None));
        assert_eq!(parse_length("1:23:45"), Ok(Some(5_025)));
        assert_eq!(parse_length("23:45"), Ok(Some(1_425)));
        assert_eq!(parse_length("90"), Ok(Some(90)));
        assert_eq!(length_label(5_025_000), "1:23:45");
        assert_eq!(length_label(1_425_000), "23:45");
        for invalid in ["0", "1:60", "1:60:00", "1:2:3:4", "-1", "1h"] {
            assert_eq!(parse_length(invalid), Err(()), "{invalid}");
        }
    }

    #[test]
    fn clock_accepts_compact_twenty_four_hour_times() {
        for (entered, expected) in [
            ("0200", "02:00"),
            ("200", "02:00"),
            ("2:00", "02:00"),
            ("23:59", "23:59"),
        ] {
            assert_eq!(normalize_clock(entered).as_deref(), Some(expected));
        }
        for invalid in ["24:00", "1260", "2:0", "💥", "12000"] {
            assert_eq!(normalize_clock(invalid), None);
        }
    }
}
