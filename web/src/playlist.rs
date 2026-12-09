use crate::{
    browser::local_datetime,
    timezone::{schedule_date_formatter, schedule_formatter, start_time},
};
use leptos::prelude::*;
use serde_json::Value;

pub(crate) fn movie_title(file: &str, info: &Value) -> String {
    if let Some(title) = info["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return title.to_owned();
    }
    if let Some(title) = rudelguck_media::fallback_title(file) {
        return title;
    }

    let mut stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    while let Some((prefix, suffix)) = stem.rsplit_once(['-', '_', '.']) {
        if !matches!(
            suffix.to_ascii_lowercase().as_str(),
            "cropped"
                | "av1"
                | "hevc"
                | "x264"
                | "x265"
                | "h264"
                | "h265"
                | "1080p"
                | "720p"
                | "2160p"
        ) {
            break;
        }
        stem = prefix;
    }
    let title = stem.replace(['.', '_'], " ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Untitled movie".into()
    } else {
        title
    }
}

fn rating_label(provider: &str, score: &Value) -> String {
    score
        .as_f64()
        .filter(|score| (0.0..=10.0).contains(score))
        .map_or_else(
            || provider.to_owned(),
            |score| format!("{provider} {score:.1}/10"),
        )
}

#[component]
pub(crate) fn Playlist(
    schedule: RwSignal<Value>,
    metadata: ReadSignal<Value>,
    current_index: RwSignal<Option<usize>>,
) -> impl IntoView {
    let title = "Schedule";
    view! {
        <section class="playlist" aria-label=title>
            <ScheduleList schedule metadata current_index />
        </section>
    }
}

#[component]
fn ScheduleList(
    schedule: RwSignal<Value>,
    metadata: ReadSignal<Value>,
    current_index: RwSignal<Option<usize>>,
) -> impl IntoView {
    view! {
        <div class="playlist-scroll">
            {move || {
                let state = schedule.get();
                let has_entries = |night: &Value| {
                    night["timeline"].as_array().is_some_and(|entries| !entries.is_empty())
                };
                let planned = state["nights"].as_array().into_iter().flatten()
                    .filter(|night| night["start_ms"].is_i64() && has_entries(night));
                let groups = std::iter::once(&state).filter(|night| has_entries(night))
                    .map(|night| (night, false))
                    .chain(planned.map(|night| (night, true)))
                    .map(|(night, planned)| view! {
                        <ScheduleNight night=night.clone() metadata current_index planned />
                    }).collect_view();
                if groups.is_empty() {
                    view! { <p class="upcoming-empty">"Nothing scheduled yet."</p> }.into_any()
                } else {
                    view! {
                        <table class="schedule-table" aria-label="Screening times">
                            {groups}
                        </table>
                    }.into_any()
                }
            }}
        </div>
    }
}

#[component]
fn ScheduleNight(
    night: Value,
    metadata: ReadSignal<Value>,
    current_index: RwSignal<Option<usize>>,
    planned: bool,
) -> impl IntoView {
    let formatter = schedule_formatter();
    let date_formatter = schedule_date_formatter();
    let name = night["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or(planned.then_some("Movie night"))
        .map(str::to_owned);
    let started = night["started"] == true;

    view! {
        <tbody>
            {move || {
                let meta = metadata.get();
                let mut previous_day = String::new();
                night["timeline"].as_array().into_iter().flatten().enumerate().map(|(position, entry)| {
                    let is_break = entry["kind"] == "break";
                    let index = entry["index"].as_u64().map(|index| index as usize);
                    let active = move || !is_break && !planned && started
                        && index.is_some() && current_index.get() == index;
                    let file = entry["name"].as_str().unwrap_or("");
                    let info = &meta["items"][file];
                    let local_start = entry["start_ms"].as_i64().map(local_datetime).unwrap_or_default();
                    let (day, clock) = local_start.split_once('T').unwrap_or(("", "TBD"));
                    let date = if !day.is_empty() && day != previous_day {
                        previous_day = day.to_owned();
                        start_time(&date_formatter, entry)
                    } else {
                        None
                    };
                    let heading = name.clone().filter(|_| position == 0);
                    let start_label = start_time(&formatter, entry);
                    let clock = clock.to_owned();
                    let title = if is_break { "Intermission".to_owned() } else { movie_title(file, info) };
                    let length = match entry["duration_seconds"].as_u64() {
                        Some(0..=59) => "<1 min".to_owned(),
                        Some(seconds) => format!("{} min", seconds / 60),
                        None => "—".to_owned(),
                    };
                    let imdb = info["imdb"].as_str().unwrap_or("").to_owned();
                    let tmdb = info["tmdb"].as_str().unwrap_or("").to_owned();
                    let mc = info["metacritic"].as_str().unwrap_or("").to_owned();
                    let has_links = !is_break && !(imdb.is_empty() && tmdb.is_empty() && mc.is_empty());

                    view! {
                        {(date.is_some() || heading.is_some()).then(|| view! {
                            <tr class="schedule-group">
                                <th class="schedule-time">{date}</th>
                                <th class="schedule-night-name" colspan="2">{heading}</th>
                            </tr>
                        })}
                        <tr class="playlist-row" class:playlist-break=is_break class:active=active
                            aria-current=move || active().then_some("true")>
                            <td class="schedule-time">
                                {if local_start.is_empty() {
                                    clock.into_any()
                                } else {
                                    view! { <time datetime=local_start title=start_label>{clock}</time> }.into_any()
                                }}
                            </td>
                            <td>
                                <span class="playlist-item-title">{title}</span>
                                {has_links.then(|| view! {
                                    <div class="playlist-item-details">
                                        <a href=imdb.clone() hidden=imdb.is_empty() target="_blank" rel="noopener noreferrer">{rating_label("IMDb", &info["imdb_rating"])}</a>
                                        <a href=tmdb.clone() hidden=tmdb.is_empty() target="_blank" rel="noopener noreferrer">{rating_label("TMDB", &info["tmdb_rating"])}</a>
                                        <a href=mc.clone() hidden=mc.is_empty() target="_blank" rel="noopener noreferrer">"MC"</a>
                                    </div>
                                })}
                            </td>
                            <td class="schedule-duration">{length}</td>
                        </tr>
                    }
                }).collect_view()
            }}
        </tbody>
    }
}

#[component]
pub(crate) fn Upcoming(
    schedule: RwSignal<Value>,
    metadata: ReadSignal<Value>,
    current_index: RwSignal<Option<usize>>,
    intermission: RwSignal<Option<u64>>,
) -> impl IntoView {
    let title = "Upcoming";
    view! {
        <section class="upcoming" aria-label=title>
            <div class="upcoming-content">
                <p class="upcoming-intermission" hidden=move || intermission.with(Option::is_none)>
                    {move || intermission.get().map(|seconds| {
                        format!("Intermission · {:02}:{:02}", seconds / 60, seconds % 60)
                    })}
                </p>
                <ScheduleList schedule metadata current_index />
            </div>
        </section>
    }
}
