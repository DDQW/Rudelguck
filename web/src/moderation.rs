use gloo_net::http::Request;
use leptos::prelude::*;
use serde_json::{Value, json};
use wasm_bindgen_futures::spawn_local;

async fn load_viewers() -> Result<Vec<Value>, ()> {
    let response = Request::get("/api/admin/moderation")
        .send()
        .await
        .map_err(|_| ())?;
    if !response.ok() {
        return Err(());
    }
    response.json().await.map_err(|_| ())
}

#[component]
pub(crate) fn Moderation(open: Memo<bool>) -> impl IntoView {
    let viewers = RwSignal::new(Vec::<Value>::new());
    let status = RwSignal::new("");
    let busy = RwSignal::new(false);
    let refresh = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match load_viewers().await {
                Ok(list) => {
                    viewers.set(list);
                    status.set("");
                }
                Err(()) => status.set("Could not load viewers."),
            }
            busy.set(false);
        });
    };
    Effect::new(move |_| {
        if open.get() {
            refresh();
        }
    });
    let update_viewer = move |path: &'static str, update: Value| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let saved = match Request::post(path).json(&update) {
                Ok(request) => request.send().await.is_ok_and(|response| response.ok()),
                Err(_) => false,
            };
            if saved {
                match load_viewers().await {
                    Ok(list) => {
                        viewers.set(list);
                        status.set("");
                    }
                    Err(()) => status.set("Action saved. Could not refresh viewers."),
                }
            } else {
                status.set("Could not update viewer.");
            }
            busy.set(false);
        });
    };
    let moderate = move |viewer: &str, action: &str| {
        update_viewer(
            "/api/admin/moderation",
            json!({"viewer":viewer,"action":action}),
        );
    };
    view! {
        <section class="manager-tab-content moderation-panel" hidden=move || !open.get()>
            <div class="manager-heading">
                <h3 id="moderation-title">"Viewers"</h3>
                <button type="button" class="button-compact" title="Refresh viewers" aria-label="Refresh viewers"
                    disabled=move || busy.get() on:click=move |_| refresh()>"Refresh"</button>
            </div>
            <div class="manager-scroll">
                <p class="moderation-empty" hidden=move || busy.get() || !status.get().is_empty() || !viewers.with(Vec::is_empty)>"No viewers yet."</p>
                <table class="moderation-table" aria-labelledby="moderation-title" hidden=move || viewers.with(Vec::is_empty)>
                    <thead>
                        <tr>
                            <th scope="col">"Name"</th>
                            <th scope="col">"Role"</th>
                            <th scope="col">"Status"</th>
                            <th scope="col">"Actions"</th>
                        </tr>
                    </thead>
                    <tbody>
                        {move || viewers.get().into_iter().map(|viewer| {
                            let id = viewer["viewer"].as_str().unwrap_or_default().to_owned();
                            let shadow_id = id.clone();
                            let restore_id = id.clone();
                            let role_id = id.clone();
                            let registered = viewer["registered"].as_bool().unwrap_or(false);
                            let cohost = viewer["cohost"].as_bool().unwrap_or(false);
                            let name = viewer["name"].as_str().unwrap_or_default().to_owned();
                            let name_tooltip = name.clone();
                            let action = match viewer["action"].as_str() {
                                Some("ban") => "Banned",
                                Some("shadowban") => "Shadowbanned",
                                _ => "",
                            };
                            view! {
                                <tr>
                                    <th scope="row" class="manager-filename" title=name_tooltip>{name}</th>
                                    <td>{if cohost { "Co-host" } else if registered { "Viewer" } else { "Guest" }}</td>
                                    <td>{action}</td>
                                    <td>
                                        <div class="manager-actions">
                                            <button type="button" class="button-compact"
                                                hidden=!registered disabled=move || busy.get()
                                                on:click=move |_| update_viewer("/api/admin/viewer-role", json!({"viewer":role_id,"cohost":!cohost}))>
                                                {if cohost { "Remove co-host" } else { "Make co-host" }}
                                            </button>
                                            <button type="button" class="button-compact danger-action" title="Ban" aria-label="Ban"
                                                disabled=move || busy.get() || action == "Banned" on:click=move |_| moderate(&id, "ban")>"Ban"</button>
                                            <button type="button" class="button-compact" title="Shadowban" aria-label="Shadowban"
                                                disabled=move || busy.get() || action == "Shadowbanned" on:click=move |_| moderate(&shadow_id, "shadowban")>"Shadowban"</button>
                                            <button type="button" class="button-compact" title="Lift restriction" aria-label="Lift restriction"
                                                hidden=action.is_empty() disabled=move || busy.get() on:click=move |_| moderate(&restore_id, "")>"Lift restriction"</button>
                                        </div>
                                    </td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
            </div>
            <p class="manager-status" hidden=move || status.get().is_empty() role="status">{move || status.get()}</p>
        </section>
    }
}
