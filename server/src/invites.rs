use crate::{AppState, RoomChange, auth, current_room_name, media::load_movie_metadata};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::json;

type Error = (StatusCode, &'static str);
const NOT_FOUND: Error = (
    StatusCode::NOT_FOUND,
    "This movie-night invite is no longer available.",
);
const SAVE_ERROR: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Could not save the invite.",
);

fn require_host(headers: &HeaderMap, state: &AppState) -> Result<(), Error> {
    if auth::origin_ok(headers) && auth::role(headers, state) == Some(true) {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "Only the host can manage invites."))
    }
}

pub async fn create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    require_host(&headers, &state)?;
    let mut room = state.room.lock().await;
    let mut next = room.playback.clone();
    let invite_token = if next.plan.enabled
        && next.plan.night_id.as_deref() == Some(id.as_str())
        && next.plan.start_ms.is_some()
        && !next.queue.is_empty()
    {
        &mut next.plan.invite_token
    } else {
        let night = next
            .nights
            .iter_mut()
            .find(|night| night.id == id)
            .ok_or(NOT_FOUND)?;
        if night.start_ms.is_none() || night.queue.is_empty() {
            return Err((
                StatusCode::CONFLICT,
                "Schedule this movie night and add a film before sharing it.",
            ));
        }
        &mut night.invite_token
    };
    let token = if let Some(token) = invite_token {
        token.clone()
    } else {
        let mut bytes = [0; 24];
        getrandom::fill(&mut bytes).map_err(|_| SAVE_ERROR)?;
        let token = hex::encode(bytes);
        *invite_token = Some(token.clone());
        room.commit(next, &state.root, RoomChange::Full)
            .map_err(|_| SAVE_ERROR)?;
        token
    };
    Ok(private_json(json!({"path":format!("/night/{token}")})))
}

pub async fn revoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Error> {
    require_host(&headers, &state)?;
    let mut room = state.room.lock().await;
    let mut next = room.playback.clone();
    let previous = if next.plan.night_id.as_deref() == Some(id.as_str()) {
        next.plan.invite_token.take()
    } else {
        next.nights
            .iter_mut()
            .find(|night| night.id == id)
            .ok_or(NOT_FOUND)?
            .invite_token
            .take()
    };
    if previous.is_some() {
        room.commit(next, &state.root, RoomChange::Full)
            .map_err(|_| SAVE_ERROR)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Movie {
    title: String,
    start_ms: Option<i64>,
    break_after_seconds: u64,
}

pub async fn details(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    if token.len() != 48 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return NOT_FOUND.into_response();
    }
    let room = state.room.lock().await;
    let playback = &room.playback;
    let selected = if playback.plan.enabled && playback.plan.invite_token.as_ref() == Some(&token) {
        Some((
            playback.plan.night_name.clone(),
            playback.plan.start_ms,
            playback.queue.clone(),
            playback.plan.breaks_after.clone(),
            playback.durations_ms.clone(),
        ))
    } else {
        playback
            .nights
            .iter()
            .find(|night| night.invite_token.as_ref() == Some(&token))
            .map(|night| {
                (
                    night.name.clone(),
                    night.start_ms,
                    night.queue.clone(),
                    night.breaks_after.clone(),
                    night.durations_ms.clone(),
                )
            })
    };
    drop(room);
    let Some((name, Some(start), queue, breaks, durations)) =
        selected.filter(|night| !night.2.is_empty())
    else {
        return NOT_FOUND.into_response();
    };
    let metadata = load_movie_metadata(&state.root).unwrap_or_default();
    let mut cursor = Some(start);
    let movies = queue
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let title = metadata
                .get(file)
                .map(|metadata| metadata.title.trim())
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    rudelguck_media::fallback_title(file).unwrap_or_else(|| {
                        file.rsplit_once('.')
                            .map_or(file.as_str(), |(stem, _)| stem)
                            .replace(['.', '_'], " ")
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                });
            let break_after_seconds = if index + 1 < queue.len() {
                breaks.get(index).copied().unwrap_or_default().min(21_600)
            } else {
                0
            };
            let movie = Movie {
                title: if title.is_empty() {
                    "Untitled movie".into()
                } else {
                    title
                },
                start_ms: cursor,
                break_after_seconds,
            };
            cursor = cursor
                .zip(durations.get(file))
                .and_then(|(time, &duration)| {
                    i64::try_from(duration)
                        .ok()
                        .and_then(|duration| time.checked_add(duration))
                        .and_then(|end| end.checked_add(break_after_seconds as i64 * 1000))
                });
            movie
        })
        .collect::<Vec<_>>();
    private_json(json!({
        "name": if name.trim().is_empty() { "Movie night" } else { &name },
        "room": current_room_name(&state.root), "start_ms": start, "end_ms": cursor, "movies": movies
    }))
}

fn private_json(value: serde_json::Value) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Json(value),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        schedule::{PlannedNight, now_ms},
        tests::{host_fixture, scratch},
    };
    use axum::body::to_bytes;
    use serde_json::Value;
    use std::collections::HashMap;

    #[tokio::test]
    async fn a_link_survives_starting_and_revocation_disables_it() {
        let root = scratch("invite");
        let (state, host) = host_fixture(&root);
        let start = now_ms() + 10_000;
        {
            let mut room = state.room.lock().await;
            room.playback.nights.push(PlannedNight {
                id: "friday".into(),
                name: "Friday films".into(),
                start_ms: Some(start),
                invite_token: None,
                queue: vec!["a.mp4".into(), "b.mp4".into()],
                breaks_after: vec![180, 90],
                durations_ms: HashMap::from([("a.mp4".into(), 30_000), ("b.mp4".into(), 50_000)]),
            });
        }
        assert_eq!(
            create(
                State(state.clone()),
                Path("friday".into()),
                HeaderMap::new()
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        let response = create(State(state.clone()), Path("friday".into()), host.clone())
            .await
            .unwrap();
        let invite: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        let token = invite["path"]
            .as_str()
            .unwrap()
            .trim_start_matches("/night/")
            .to_owned();
        assert!(
            !state
                .room
                .lock()
                .await
                .snapshot()
                .to_string()
                .contains(&token)
        );
        {
            let mut room = state.room.lock().await;
            room.playback.start_night(0, start);
        }
        let public = || details(State(state.clone()), Path(token.clone()));
        let response = public().await;
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 10_000).await.unwrap()).unwrap();
        assert_eq!(body["end_ms"], start + 260_000);
        assert_eq!(body["movies"][1]["start_ms"], start + 210_000);
        assert_eq!(body["movies"][1]["break_after_seconds"], 0);
        assert_eq!(
            revoke(State(state.clone()), Path("friday".into()), host)
                .await
                .unwrap(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(public().await.status(), StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(root).unwrap();
    }
}
