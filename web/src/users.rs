use gloo_net::http::Request;
use js_sys::Date;
use leptos::prelude::*;
use serde_json::Value;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::spawn_local;

fn registered_time(value: &Value) -> (String, String) {
    let Some(timestamp) = value.as_f64().filter(|timestamp| *timestamp > 0.0) else {
        return ("—".into(), String::new());
    };
    let date = Date::new(&JsValue::from_f64(timestamp));
    let display = date
        .to_locale_date_string("en", &JsValue::UNDEFINED)
        .as_string()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "—".into());
    let full = date
        .to_locale_string("en", &JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_default();
    (display, full)
}

#[component]
pub(crate) fn RegisteredUsers(open: Memo<bool>) -> impl IntoView {
    let users = RwSignal::new(Vec::<Value>::new());
    let loaded = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let refresh = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = match Request::get("/api/admin/users").send().await {
                Ok(response) if response.ok() => response
                    .json::<Vec<Value>>()
                    .await
                    .map_err(|_| "Could not read registered users."),
                Ok(response) if response.status() == 403 => Err("Host sign-in required."),
                _ => Err("Could not load registered users."),
            };
            match result {
                Ok(list) => {
                    users.set(list);
                    error.set(String::new());
                }
                Err(message) => {
                    users.set(Vec::new());
                    error.set(message.into());
                }
            }
            loaded.set(true);
            busy.set(false);
        });
    };
    Effect::new(move |_| {
        if open.get() {
            refresh();
        }
    });
    let count = move || users.with(Vec::len);
    let summary = move || {
        if !loaded.get() {
            return if busy.get() {
                "Loading registered users…".into()
            } else {
                String::new()
            };
        }
        let count = count();
        format!(
            "{count} registered {}",
            if count == 1 { "user" } else { "users" }
        )
    };
    view! {
        <section class="manager-tab-content users-panel" hidden=move || !open.get() aria-labelledby="users-title">
            <div class="users-heading">
                <div>
                    <h3 id="users-title">"Registered users"</h3>
                    <p class="users-summary">{summary}</p>
                </div>
                <button type="button" class="button-compact" title="Refresh registered users"
                    aria-label="Refresh registered users" disabled=move || busy.get()
                    on:click=move |_| refresh()>"Refresh"</button>
            </div>
            <p class="users-error" role="status" hidden=move || error.get().is_empty()>{move || error.get()}</p>
            <div class="manager-scroll users-scroll">
                <p class="users-empty" hidden=move || !loaded.get() || busy.get() || count() != 0 || !error.get().is_empty()>
                    "No registered users yet."
                </p>
                <table class="users-table" aria-labelledby="users-title" hidden=move || count() == 0>
                    <thead>
                        <tr>
                            <th scope="col">"Name"</th>
                            <th scope="col">"Role"</th>
                            <th scope="col">"Status"</th>
                            <th scope="col">"Registered"</th>
                        </tr>
                    </thead>
                    <tbody>
                        {move || users.get().into_iter().map(|user| {
                            let name = user["name"].as_str().unwrap_or_default().to_owned();
                            let name_tooltip = name.clone();
                            let cohost = user["cohost"].as_bool().unwrap_or(false);
                            let action = user["action"].as_str().unwrap_or_default();
                            let online = user["online"].as_bool().unwrap_or(false);
                            let (status, status_class) = match action {
                                "ban" => ("Banned", "users-status users-status-restricted"),
                                "shadowban" => ("Shadowbanned", "users-status users-status-restricted"),
                                _ => ("Active", "users-status"),
                            };
                            let (registered, registered_title) = registered_time(&user["registered_at"]);
                            view! {
                                <tr>
                                    <th scope="row" class="users-name" title=name_tooltip>
                                        {name}
                                        <Show when=move || online>
                                            <span class="users-online-label">
                                                <span class="users-presence" aria-hidden="true"></span>
                                                "Online"
                                            </span>
                                        </Show>
                                    </th>
                                    <td>{if cohost { "Co-host" } else { "Viewer" }}</td>
                                    <td class=status_class>{status}</td>
                                    <td class="users-registered" title=registered_title>{registered}</td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
            </div>
            <p class="users-note" hidden=move || count() == 0>
                "Accounts are created from a viewer’s Account settings. Roles and restrictions are managed under Moderation."
            </p>
        </section>
    }
}
