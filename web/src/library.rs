use crate::{browser::encode, state::Ui};
use gloo_net::http::{Request, Response};
use leptos::prelude::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Blob, File, HtmlInputElement};

#[derive(Deserialize)]
struct UploadProgress {
    id: String,
    offset: u64,
    size: u64,
    chunk_size: u64,
    prefix: String,
    complete: bool,
}

const INTERRUPTED: &str = "Upload interrupted. Resume to continue from saved progress.";

async fn read_progress(
    response: Result<Response, gloo_net::Error>,
) -> Result<UploadProgress, String> {
    let response = response.map_err(|_| INTERRUPTED)?;
    if !response.ok() {
        let code = response.status();
        return Err(response
            .text()
            .await
            .ok()
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| format!("Upload failed (HTTP {code}).")));
    }
    response.json().await.map_err(|_| INTERRUPTED.into())
}

fn slice(file: &File, start: u64, length: u64) -> Result<Blob, &'static str> {
    file.slice_with_f64_and_f64(start as f64, (start + length) as f64)
        .map_err(|_| "Could not read the selected video.")
}

async fn transfer(file: File, status: WriteSignal<String>) -> Result<(), String> {
    let name = file.name();
    let size = file.size() as u64;
    let endpoint = format!("/api/uploads/{}", encode(&name));
    let _ = status.try_set(format!("Checking upload progress for {name}…"));
    let begin = Request::post(&endpoint)
        .json(&serde_json::json!({"size":size}))
        .map_err(|_| "Could not start the upload.")?;
    let mut progress = read_progress(begin.send().await).await?;

    if progress.size != size
        || progress.offset > size
        || !(1..=16 * 1024 * 1024).contains(&progress.chunk_size)
        || (progress.offset != size && progress.offset % progress.chunk_size != 0)
    {
        return Err("The server returned invalid upload progress.".into());
    }
    if progress.offset > 0 {
        // Check the acknowledged bytes before continuing with a reselected or retried file.
        let mut prefix = [0; 32];
        let mut checked = 0;
        while checked < progress.offset {
            let length = progress.chunk_size.min(progress.offset - checked);
            let blob = slice(&file, checked, length)?;
            let chunk = JsFuture::from(blob.array_buffer())
                .await
                .map_err(|_| "Could not read the selected video.")?;
            let mut digest = Sha256::new();
            digest.update(prefix);
            digest.update(js_sys::Uint8Array::new(&chunk).to_vec());
            prefix = digest.finalize().into();
            checked += length;
            let _ = status.try_set(format!(
                "Checking saved bytes for {name} · {}%",
                checked * 100 / progress.offset
            ));
        }
        if hex::encode(prefix) != progress.prefix {
            return Err(if progress.complete {
                format!("A different file named {name} is already in the library.")
            } else {
                "This file differs from the saved upload. Choose the original file or discard the partial upload.".into()
            });
        }
    }

    while !progress.complete && progress.offset < size {
        let shown = progress.offset * 100 / size;
        let _ = status.try_set(format!("Uploading {name} · {shown}%"));
        let length = progress.chunk_size.min(size - progress.offset);
        let chunk = slice(&file, progress.offset, length)?;
        let request = Request::patch(&endpoint)
            .header("Upload-Id", &progress.id)
            .header("Upload-Offset", &progress.offset.to_string())
            .header("Upload-Prefix", &progress.prefix)
            .body(chunk)
            .map_err(|_| INTERRUPTED)?;
        let next = read_progress(request.send().await).await?;
        if next.id != progress.id
            || next.offset != progress.offset + length
            || next.size != size
            || next.chunk_size != progress.chunk_size
        {
            return Err("The server returned invalid upload progress.".into());
        }
        progress = next;
    }
    if !progress.complete || progress.offset != size {
        return Err(INTERRUPTED.into());
    }
    let _ = status.try_set(format!("Uploaded {name}"));
    Ok(())
}

#[component]
pub(crate) fn MovieUpload(status: WriteSignal<String>, ui: Ui) -> impl IntoView {
    let selected = RwSignal::new_local(None::<File>);
    let busy = RwSignal::new(false);
    let partial = RwSignal::new(false);
    let start = move |file: File| {
        if busy.get_untracked() {
            return;
        }
        if ![".mp4", ".webm"]
            .iter()
            .any(|extension| file.name().to_ascii_lowercase().ends_with(extension))
        {
            status.set("Only WebM and MP4 files are supported.".into());
            return;
        }
        selected.set(Some(file.clone()));
        busy.set(true);
        partial.set(false);
        spawn_local(async move {
            match transfer(file, status).await {
                Ok(()) => {
                    let _ = selected.try_set(None);
                    refresh_library(ui);
                }
                Err(message) => {
                    let _ = status.try_set(message);
                    let _ = partial.try_set(true);
                }
            }
            let _ = busy.try_set(false);
        });
    };
    view! {
        <div class="manager-upload" on:dragover=move |event: web_sys::DragEvent| event.prevent_default()
            on:drop=move |event: web_sys::DragEvent| {
                event.prevent_default();
                if let Some(file)=event.data_transfer().and_then(|data|data.files()).and_then(|files|files.get(0)) {
                    start(file);
                }
            }>
            <label class="upload-file-button" title="Upload or resume a video">"Upload"
                <input type="file" accept=".webm,.mp4,video/webm,video/mp4" disabled=move || busy.get()
                    on:change=move |event| {
                        if let Some(input) = event.target().and_then(|target| target.dyn_into::<HtmlInputElement>().ok()) {
                            let file = input.files().and_then(|files| files.get(0));
                            input.set_value("");
                            if let Some(file) = file { start(file); }
                        }
                    } />
            </label>
            <span class="upload-hint">"To resume after leaving, choose the same file."</span>
            <button type="button" class="button-compact text-action" hidden=move || !partial.get()
                disabled=move || busy.get() on:click=move |_| {
                    if let Some(file) = selected.get_untracked() { start(file); }
                }>"Resume upload"</button>
            <button type="button" class="button-compact danger-action" hidden=move || !partial.get()
                disabled=move || busy.get() on:click=move |_| {
                    let Some(file) = selected.get_untracked() else { return };
                    let name = file.name();
                    let confirmed = web_sys::window().is_some_and(|window| window.confirm_with_message(
                        &format!("Discard saved upload progress for {name}?")).unwrap_or_default());
                    if !confirmed { return; }
                    busy.set(true);
                    spawn_local(async move {
                        let endpoint = format!("/api/uploads/{}", encode(&name));
                        if Request::delete(&endpoint).send().await.is_ok_and(|response| response.ok()) {
                            let _ = status.try_set("Requested upload progress was cleared.".into());
                            let _ = partial.try_set(false);
                            let _ = selected.try_set(None);
                        } else {
                            let _ = status.try_set("Could not discard the partial upload. Try again.".into());
                        }
                        let _ = busy.try_set(false);
                    });
                }>"Discard partial upload"</button>
        </div>
    }
}

#[component]
pub(crate) fn WebVideoAdd(status: WriteSignal<String>, ui: Ui) -> impl IntoView {
    let (url, set_url) = signal(String::new());
    let busy = RwSignal::new(false);
    let add = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let value = url.get_untracked().trim().to_owned();
        if value.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        status.set(String::new());
        spawn_local(async move {
            let request = gloo_net::http::Request::post("/api/web-videos")
                .json(&serde_json::json!({"url":value}));
            match request {
                Ok(request) => match request.send().await {
                    Ok(response) if response.ok() => {
                        if let Ok(updated) = response.json::<serde_json::Value>().await {
                            ui.metadata
                                .set(serde_json::json!({"items":updated["metadata"].clone()}));
                        }
                        let _ = set_url.try_set(String::new());
                        let _ = status.try_set("Added the link to the library.".into());
                        refresh_library(ui);
                    }
                    Ok(response) => {
                        let message = response.text().await.unwrap_or_default();
                        let _ = status.try_set(if message.is_empty() {
                            "Could not add the video link.".into()
                        } else {
                            message
                        });
                    }
                    Err(_) => {
                        let _ = status.try_set("Could not add the video link. Try again.".into());
                    }
                },
                Err(_) => {
                    let _ = status.try_set("Could not add the video link.".into());
                }
            }
            let _ = busy.try_set(false);
        });
    };
    view! {
        <form class="web-video-add" on:submit=add>
            <input type="url" inputmode="url" spellcheck="false" maxlength="500" aria-label="Video link"
                placeholder="YouTube, Vimeo, or Dailymotion link" prop:value=move || url.get()
                on:input=move |event| set_url.set(event_target_value(&event)) />
            <button type="submit" class="button-compact text-action" disabled=move || busy.get()>"Add link"</button>
        </form>
    }
}

pub(crate) fn delete_web_video(url: String, title: String, ui: Ui, status: WriteSignal<String>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let prompt = format!("Remove {title} from the library and playlist?");
    if !window.confirm_with_message(&prompt).unwrap_or(false) {
        return;
    }
    spawn_local(async move {
        status.set("Removing…".into());
        let request = gloo_net::http::Request::delete("/api/web-videos")
            .json(&serde_json::json!({"url":url}));
        let result = match request {
            Ok(request) => request.send().await,
            Err(_) => {
                status.set("Could not remove the video link.".into());
                return;
            }
        };
        match result {
            Ok(response) if response.ok() => {
                status.set(String::new());
                refresh_library(ui);
            }
            Ok(response) => {
                let code = response.status();
                let text = response.text().await.unwrap_or_default();
                status.set(if text.is_empty() {
                    format!("Remove failed ({code})")
                } else {
                    text
                });
            }
            Err(_) => status.set("Could not remove the video link. Try again.".into()),
        }
    });
}

pub(crate) fn delete_file(name: String, ui: Ui, status: WriteSignal<String>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let prompt = format!("Permanently delete {name} from the server and playlist?");
    if !window.confirm_with_message(&prompt).unwrap_or(false) {
        return;
    }
    spawn_local(async move {
        status.set("Deleting…".into());
        match gloo_net::http::Request::delete(&format!("/media/{}", encode(&name)))
            .send()
            .await
        {
            Ok(response) if response.ok() => {
                status.set(String::new());
                refresh_library(ui);
            }
            Ok(response) => {
                let code = response.status();
                let text = response.text().await.unwrap_or_default();
                status.set(if text.is_empty() {
                    format!("Delete failed ({code})")
                } else {
                    text
                });
            }
            Err(_) => status.set("Delete failed. Try again.".into()),
        }
    });
}
pub(crate) fn refresh_library(ui: Ui) {
    #[derive(Deserialize)]
    struct Library {
        files: Vec<String>,
    }
    spawn_local(async move {
        if let Ok(response) = gloo_net::http::Request::get("/api/library").send().await
            && response.ok()
            && let Ok(library) = response.json::<Library>().await
        {
            ui.library.set(library.files);
        } else {
            ui.status
                .set("Could not refresh the media library. Try again.".into());
        }
    });
}
