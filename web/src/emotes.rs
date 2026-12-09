use crate::browser::{local_get, local_set};
use leptos::prelude::*;
use std::collections::BTreeMap;

const STORAGE_KEY: &str = "rudelguck-custom-emotes";

pub(crate) fn saved_emotes() -> String {
    local_get(STORAGE_KEY).unwrap_or_default()
}

fn aliases(source: &str) -> Result<BTreeMap<&str, &str>, &'static str> {
    let mut aliases = BTreeMap::new();
    for line in source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let (code, value) = line
            .split_once(char::is_whitespace)
            .ok_or("Use :shortcode: followed by an emote.")?;
        let name = code
            .strip_prefix(':')
            .and_then(|code| code.strip_suffix(':'))
            .unwrap_or("");
        let value = value.trim();
        if name.is_empty()
            || name.len() > 24
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || value.is_empty()
            || value.chars().count() > 32
        {
            return Err(
                "Use 1–24 letters, numbers, underscores or hyphens in the shortcode and up to 32 characters for the emote.",
            );
        }
        if aliases.insert(name, value).is_some() {
            return Err("Each shortcode must be unique.");
        }
        if aliases.len() > 50 {
            return Err("You can save up to 50 shortcodes.");
        }
    }
    Ok(aliases)
}

pub(crate) fn expand(text: &str, source: &str, images: &Images) -> String {
    if !text.contains(':') {
        return text.to_owned();
    }
    let Ok(aliases) = aliases(source) else {
        return text.into();
    };
    let mut output = String::new();
    let mut rest = text;
    while let Some((prefix, suffix)) = rest.split_once(':') {
        output.push_str(prefix);
        if let Some((name, tail)) = suffix.split_once(':')
            && !images.contains_key(name)
            && let Some(value) = aliases.get(name)
        {
            output.push_str(value);
            rest = tail;
        } else {
            output.push(':');
            rest = suffix;
        }
    }
    output.push_str(rest);
    output
}

#[component]
pub(crate) fn TextAliases(emotes: RwSignal<String>) -> impl IntoView {
    let draft = RwSignal::new(emotes.get_untracked());
    let status = RwSignal::new("");
    view! {
        <form on:submit=move |event: web_sys::SubmitEvent| {
            event.prevent_default();
            let value = draft.get_untracked();
            match aliases(&value) {
                Ok(_) => {
                    local_set(STORAGE_KEY, &value);
                    emotes.set(value);
                    status.set("Shortcodes saved.");
                }
                Err(message) => status.set(message),
            }
        }>
            <div class="settings-row">
                <label for="rudelguck-shortcodes">"Text shortcuts"</label>
                <textarea id="rudelguck-shortcodes" maxlength="4000" rows="3"
                    placeholder=":wave: 👋" aria-describedby="rudelguck-shortcodes-help"
                    prop:value=move || draft.get()
                    on:input=move |event| draft.set(event_target_value(&event)) />
                <p class="field-help" id="rudelguck-shortcodes-help">"One shortcode and emote per line. Shortcodes expand when you send a message."</p>
            </div>
            <div class="settings-actions">
                <span class="settings-error" role="status">{move || status.get()}</span>
                <button type="submit" class="button-primary" aria-label="Save shortcodes">"Save shortcuts"</button>
            </div>
        </form>
    }
}

#[derive(Clone, serde::Deserialize)]
pub(crate) struct Emote {
    pub(crate) id: i64,
    owned: bool,
}

pub(crate) type Images = BTreeMap<String, Emote>;

pub(crate) fn image_url(id: i64) -> String {
    format!("/api/emote-images/{id}")
}

pub(crate) fn message_content(text: &str, images: &serde_json::Value) -> Vec<AnyView> {
    let mut pieces = Vec::new();
    let mut rest = text;
    let mut cursor = 0;
    while let Some(start) = rest[cursor..].find(':').map(|n| cursor + n) {
        let Some(end) = rest[start + 1..].find(':').map(|n| start + 1 + n) else {
            break;
        };
        if let Some(id) = images[&rest[start + 1..end]].as_i64() {
            crate::emoji::append_chat_text(&mut pieces, &rest[..start]);
            let code = rest[start..=end].to_owned();
            pieces.push(view! { <img class="inline-emote" src=image_url(id) alt=code.clone() title=code /> }.into_any());
            rest = &rest[end + 1..];
            cursor = 0;
        } else {
            cursor = end;
        }
    }
    crate::emoji::append_chat_text(&mut pieces, rest);
    pieces
}

#[component]
pub(crate) fn CustomEmotes(
    images: RwSignal<Images>,
    connected: ReadSignal<bool>,
    emote_revision: RwSignal<u64>,
    aliases_text: RwSignal<String>,
) -> impl IntoView {
    use gloo_net::http::Request;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::spawn_local;
    use web_sys::{File, HtmlInputElement, Url};
    let code = RwSignal::new(String::new());
    let preview = RwSignal::new(String::new());
    let selected = RwSignal::new_local(None::<File>);
    let status = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let file_input = NodeRef::<leptos::html::Input>::new();
    let clear = move || {
        if let Some(input) = file_input.get_untracked() {
            input.set_value("");
        }
        let _ = Url::revoke_object_url(&preview.get_untracked());
        preview.set(String::new());
        selected.set(None);
        code.set(String::new());
    };
    Effect::new(move |_| {
        let revision = emote_revision.get();
        if connected.get() {
            spawn_local(async move {
                if let Ok(response) = Request::get("/api/emotes").send().await
                    && response.ok()
                    && let Ok(list) = response.json::<Images>().await
                    && connected.get_untracked()
                    && emote_revision.get_untracked() == revision
                {
                    images.set(list);
                }
            });
        } else {
            images.set(Images::new());
            clear();
        }
    });
    let choose = move |ev: web_sys::Event| {
        let Some(file) = ev
            .target()
            .and_then(|el| el.dyn_into::<HtmlInputElement>().ok())
            .and_then(|el| el.files())
            .and_then(|files| files.get(0))
        else {
            return;
        };
        clear();
        if !matches!(file.type_().as_str(), "image/png" | "image/gif" | "") {
            status.set("Choose a GIF or PNG image.".into());
            return;
        }
        if file.size() > 1048576.0 {
            status.set("Choose an image under 1 MiB.".into());
            return;
        }
        let Ok(url) = Url::create_object_url_with_blob(&file) else {
            status.set("Could not preview this image.".into());
            return;
        };
        let filename = file.name();
        let stem = filename
            .rsplit_once('.')
            .map_or(filename.as_str(), |(stem, _)| stem);
        let name = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .take(24)
            .collect();
        code.set(name);
        preview.set(url);
        selected.set(Some(file));
        status.set(String::new());
    };
    let upload = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let Some(file) = selected.get_untracked() else {
            return;
        };
        let name = code.get_untracked();
        let name = name.trim().trim_matches(':');
        if name.is_empty()
            || name.len() > 24
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            status.set("Use 1–24 letters, numbers, underscores or hyphens.".into());
            return;
        }
        let name = name.to_owned();
        busy.set(true);
        spawn_local(async move {
            let result = async {
                let response = Request::put(&format!("/api/emotes/{name}"))
                    .body(file)
                    .map_err(|_| "Could not open file.")?
                    .send()
                    .await
                    .map_err(|_| "Upload failed.")?;
                if !response.ok() {
                    return Err(response
                        .text()
                        .await
                        .unwrap_or_else(|_| "Upload failed.".into()));
                }
                clear();
                Ok(format!("Added :{name}:"))
            }
            .await;
            status.set(result.unwrap_or_else(|e: String| e));
            busy.set(false);
        });
    };
    let remove = move |id: i64| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            if Request::delete(&image_url(id))
                .send()
                .await
                .is_ok_and(|res| res.ok())
            {
                status.set(String::new());
            } else {
                status.set("Could not remove this emote.".into());
            }
            busy.set(false);
        });
    };
    view! {
        <div class="settings-row emote-settings">
            <span class="settings-label">"Room emotes"</span>
            <div class="emote-editor">
                <div class="emote-library" hidden=move || images.with(Images::is_empty)>
                    {move || images.get().into_iter().map(|(name,emote)| view! {
                        <div class="saved-emote">
                            <img src=image_url(emote.id) alt="" /><span>{format!(":{name}:")}</span>
                            {emote.owned.then(|| view! {
                                <button type="button" disabled=move || busy.get() || !connected.get() title=format!("Remove :{name}:") aria-label=format!("Remove :{name}:") on:click=move |_| remove(emote.id)><crate::icons::ActionIcon icon=crate::icons::Icon::Remove /></button>
                            })}
                        </div>
                    }).collect_view()}
                </div>
                <div class="emote-file-row">
                    <button type="button" class="text-action" disabled=move || busy.get() || !connected.get() on:click=move |_| { if let Some(input)=file_input.get_untracked(){input.click();} }>
                        {move || if selected.with(Option::is_some) {"Change image"} else {"Choose image…"}}
                    </button>
                    <input hidden type="file" node_ref=file_input aria-label="Emote image" accept="image/png,image/gif,.gif,.png" on:change=choose />
                    <small>"GIF or PNG · up to 1 MiB · 960 × 960 px"</small>
                </div>
                <form class="emote-draft" hidden=move || selected.with(Option::is_none) on:submit=upload>
                    {move || (!preview.get().is_empty()).then(|| view! { <img src=preview.get() alt="Emote preview" /> })}
                    <label>"Shortcode"<input aria-label="Emote shortcode" maxlength="26" prop:value=move || code.get() on:input=move |ev| code.set(event_target_value(&ev)) /></label>
                    <button class="text-action" type="submit" disabled=move || busy.get() || !connected.get()>"Add emote"</button>
                    <button type="button" title="Cancel upload" aria-label="Cancel upload" disabled=move || busy.get() on:click=move |_| {clear();status.set(String::new());}><crate::icons::ActionIcon icon=crate::icons::Icon::Remove /></button>
                </form>
                <span class="field-help" role="status" hidden=move || status.with(String::is_empty)>{move || status.get()}</span>
                <Show when=move || !aliases_text.with(String::is_empty)>
                    <details class="legacy-aliases"><summary>"Saved text shortcuts"</summary><TextAliases emotes=aliases_text /></details>
                </Show>
            </div>
        </div>
    }
}
