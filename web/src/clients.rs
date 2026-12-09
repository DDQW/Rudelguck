use js_sys::{Array, Date};
use leptos::{
    leptos_dom::helpers::{set_interval_with_handle, set_timeout},
    prelude::*,
};
use serde_json::Value;
use std::time::Duration;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;
use web_sys::{Blob, BlobPropertyBag, HtmlElement, Url};

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn date_field(key: &str) -> bool {
    matches!(key, "connected_at" | "last_sync_at" | "last_pong_at")
}

fn field_text(key: &str, value: &Value, csv: bool) -> String {
    if date_field(key)
        && let Some(timestamp) = value.as_f64()
    {
        let date = Date::new(&JsValue::from_f64(timestamp));
        let text = if csv {
            date.to_iso_string()
        } else {
            date.to_locale_string("en", &JsValue::UNDEFINED)
        };
        return text.as_string().unwrap_or_default();
    }
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) if key == "socket_rtt" && !csv => {
            format!("{:.1}", number.as_f64().unwrap_or_default())
        }
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => if *flag { "Yes" } else { "No" }.into(),
        _ => String::new(),
    }
}

fn csv_field(text: &str, untrusted: bool) -> String {
    // Quoting escapes delimiters. A leading apostrophe keeps user text from becoming a formula.
    let formula = untrusted
        && (text.starts_with(['\t', '\r', '\n'])
            || text
                .trim_start()
                .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠']));
    format!(
        "\"{}{}\"",
        if formula { "'" } else { "" },
        text.replace('"', "\"\"")
    )
}

fn csv(data: &Value) -> String {
    let columns = array(&data["sections"])
        .iter()
        .flat_map(|section| array(&section["columns"]))
        .collect::<Vec<_>>();
    let mut output = String::from("\u{feff}");
    output.push_str(
        &columns
            .iter()
            .map(|column| csv_field(column["label"].as_str().unwrap_or_default(), false))
            .collect::<Vec<_>>()
            .join(","),
    );
    output.push_str("\r\n");
    for row in array(&data["clients"]) {
        output.push_str(
            &columns
                .iter()
                .map(|column| {
                    let key = column["key"].as_str().unwrap_or_default();
                    csv_field(&field_text(key, &row[key], true), row[key].is_string())
                })
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push_str("\r\n");
    }
    output
}

fn download_csv(data: &Value) -> Result<(), JsValue> {
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or(JsValue::NULL)?;
    let body = document.body().ok_or(JsValue::NULL)?;
    let link = document.create_element("a")?.dyn_into::<HtmlElement>()?;
    let options = BlobPropertyBag::new();
    options.set_type("text/csv;charset=utf-8");
    let parts = Array::of1(&JsValue::from_str(&csv(data)));
    let blob = Blob::new_with_str_sequence_and_options(&parts, &options)?;
    let url = Url::create_object_url_with_blob(&blob)?;
    let result = (|| {
        link.set_attribute("href", &url)?;
        link.set_attribute("download", "rudelguck-clients.csv")?;
        link.set_hidden(true);
        body.append_child(&link)?;
        link.click();
        link.remove();
        Ok(())
    })();
    set_timeout(
        move || {
            let _ = Url::revoke_object_url(&url);
        },
        Duration::from_secs(2),
    );
    result
}

#[component]
pub(crate) fn Clients() -> impl IntoView {
    let data = RwSignal::new(Value::Null);
    let busy = RwSignal::new(false);
    let error = RwSignal::new("");
    let refresh = move || {
        if busy.try_get_untracked() != Some(false) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = match gloo_net::http::Request::get("/api/admin/clients")
                .send()
                .await
            {
                Ok(response) if response.ok() => response
                    .json::<Value>()
                    .await
                    .map_err(|_| "Could not read client data."),
                Ok(response) if response.status() == 403 => Err("Host sign-in required."),
                _ => Err("Could not refresh client data."),
            };
            match result {
                Ok(snapshot) => {
                    let _ = data.try_set(snapshot);
                    let _ = error.try_set("");
                }
                Err(message) => {
                    let _ = data.try_set(Value::Null);
                    let _ = error.try_set(message);
                }
            }
            let _ = busy.try_set(false);
        });
    };
    refresh();
    if let Ok(timer) = set_interval_with_handle(refresh, Duration::from_secs(5)) {
        on_cleanup(move || timer.clear());
    }
    let count = move || data.with(|data| array(&data["clients"]).len());
    view! {
        <section class="manager-tab-content clients-panel" aria-labelledby="clients-title">
            <div class="clients-heading">
                <div>
                    <h2 id="clients-title">"Connected clients"</h2>
                    <p class="clients-summary">
                        {move || {
                            if data.with(Value::is_null) {
                                return if busy.get() { "Loading connections…".into() } else { String::new() };
                            }
                            let count = count();
                            format!("{count} active {}", if count == 1 { "connection" } else { "connections" })
                        }}
                    </p>
                </div>
                <div class="clients-actions">
                    <button type="button" disabled=move || busy.get() on:click=move |_| refresh()>"Refresh"</button>
                    <button type="button" class="button-primary" disabled=move || data.with(Value::is_null)
                        on:click=move |_| {
                            if data.with_untracked(download_csv).is_err() {
                                error.set("Could not download the CSV.");
                            }
                        }>"Download CSV"</button>
                </div>
            </div>
            <p class="clients-error" role="status" hidden=move || error.get().is_empty()>{move || error.get()}</p>
            <p class="clients-empty" hidden=move || data.with(Value::is_null) || count() != 0>"No clients are connected."</p>
            <div class="clients-table-scroll" role="region" aria-label="Client diagnostics table" tabindex="0"
                hidden=move || count() == 0>
                <table class="clients-table" aria-labelledby="clients-title">
                    <thead>
                        <tr>
                            {move || data.with(|data| array(&data["sections"]).iter().map(|section| {
                                let title = section["title"].as_str().unwrap_or_default().to_owned();
                                view! { <th scope="col">{title}</th> }
                            }).collect_view())}
                        </tr>
                    </thead>
                    <tbody>
                        {move || data.with(|data| array(&data["clients"]).iter().map(|row| {
                            let cells = array(&data["sections"]).iter().map(|section| {
                                let fields = array(&section["columns"]).iter().map(|column| {
                                    let key = column["key"].as_str().unwrap_or_default();
                                    let label = column["label"].as_str().unwrap_or_default().to_owned();
                                    let text = field_text(key, &row[key], false);
                                    let missing = text.is_empty();
                                    view! {
                                        <dt>{label}</dt>
                                        <dd class:clients-missing=missing class:clients-name=(key == "name")>
                                            {if missing { "—".into() } else { text }}
                                        </dd>
                                    }
                                }).collect_view();
                                view! { <td data-section=section["title"].as_str().unwrap_or_default().to_owned()><dl>{fields}</dl></td> }
                            }).collect_view();
                            view! { <tr>{cells}</tr> }
                        }).collect_view())}
                    </tbody>
                </table>
            </div>
            <p class="clients-note" hidden=move || count() == 0>
                "The socket peer may be a proxy. A dash means the value is unavailable."
            </p>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::csv_field;

    #[test]
    fn csv_quotes_text_and_neutralizes_formulas() {
        assert_eq!(
            csv_field("A,\"quoted\"\nname", true),
            "\"A,\"\"quoted\"\"\nname\""
        );
        assert_eq!(csv_field("  =1+1", true), "\"'  =1+1\"");
        assert_eq!(csv_field("@name", true), "\"'@name\"");
        assert_eq!(csv_field("-0.5", false), "\"-0.5\"");
    }
}
