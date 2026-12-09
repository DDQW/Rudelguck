use gloo_net::http::{Request, Response};
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::{JsFuture, spawn_local};

#[wasm_bindgen(inline_js = r#"
function b64urlToBuffer(value) {
    const padded = value + "=".repeat((4 - (value.length % 4)) % 4);
    const binary = atob(padded.replace(/-/g, "+").replace(/_/g, "/"));
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    return bytes.buffer;
}

function bufferToB64url(buffer) {
    const bytes = new Uint8Array(buffer);
    let binary = "";
    for (const byte of bytes) binary += String.fromCharCode(byte);
    return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function prepareCreation(publicKey) {
    const prepared = { ...publicKey };
    prepared.challenge = b64urlToBuffer(publicKey.challenge);
    prepared.user = { ...publicKey.user, id: b64urlToBuffer(publicKey.user.id) };
    if (publicKey.excludeCredentials) {
        prepared.excludeCredentials = publicKey.excludeCredentials.map((entry) => ({
            ...entry,
            id: b64urlToBuffer(entry.id),
        }));
    }
    return prepared;
}

function prepareRequest(publicKey) {
    const prepared = { ...publicKey };
    prepared.challenge = b64urlToBuffer(publicKey.challenge);
    if (publicKey.allowCredentials) {
        prepared.allowCredentials = publicKey.allowCredentials.map((entry) => ({
            ...entry,
            id: b64urlToBuffer(entry.id),
        }));
    }
    return prepared;
}

function serializeAttestation(credential) {
    const response = credential.response;
    return {
        id: credential.id,
        rawId: bufferToB64url(credential.rawId),
        type: credential.type,
        response: {
            attestationObject: bufferToB64url(response.attestationObject),
            clientDataJSON: bufferToB64url(response.clientDataJSON),
            transports: response.getTransports ? response.getTransports() : undefined,
        },
        clientExtensionResults: credential.getClientExtensionResults ? credential.getClientExtensionResults() : {},
    };
}

function serializeAssertion(credential) {
    const response = credential.response;
    return {
        id: credential.id,
        rawId: bufferToB64url(credential.rawId),
        type: credential.type,
        response: {
            authenticatorData: bufferToB64url(response.authenticatorData),
            clientDataJSON: bufferToB64url(response.clientDataJSON),
            signature: bufferToB64url(response.signature),
            userHandle: response.userHandle ? bufferToB64url(response.userHandle) : null,
        },
        clientExtensionResults: credential.getClientExtensionResults ? credential.getClientExtensionResults() : {},
    };
}

export function passkey_supported() {
    return typeof PublicKeyCredential !== "undefined" && !!navigator.credentials;
}

export async function passkey_create(optionsJson) {
    try {
        const options = JSON.parse(optionsJson);
        const credential = await navigator.credentials.create({
            publicKey: prepareCreation(options.publicKey),
        });
        if (!credential) throw new Error("No passkey was created.");
        return JSON.stringify({ ok: true, credential: serializeAttestation(credential) });
    } catch (error) {
        return JSON.stringify({ ok: false, error: error && error.message ? error.message : String(error) });
    }
}

export async function passkey_get(optionsJson) {
    try {
        const options = JSON.parse(optionsJson);
        const credential = await navigator.credentials.get({
            publicKey: prepareRequest(options.publicKey),
        });
        if (!credential) throw new Error("No passkey was returned.");
        return JSON.stringify({ ok: true, credential: serializeAssertion(credential) });
    } catch (error) {
        return JSON.stringify({ ok: false, error: error && error.message ? error.message : String(error) });
    }
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = passkey_supported)]
    fn js_supported() -> bool;
    #[wasm_bindgen(js_name = passkey_create, catch)]
    fn js_create(options: &str) -> Result<js_sys::Promise, JsValue>;
    #[wasm_bindgen(js_name = passkey_get, catch)]
    fn js_get(options: &str) -> Result<js_sys::Promise, JsValue>;
}

pub(crate) fn supported() -> bool {
    js_supported()
}

pub(crate) async fn create(options: &str) -> Result<Value, String> {
    credential(js_create(options)).await
}

pub(crate) async fn get(options: &str) -> Result<Value, String> {
    credential(js_get(options)).await
}

async fn credential(promise: Result<js_sys::Promise, JsValue>) -> Result<Value, String> {
    let promise = promise.map_err(js_message)?;
    let value = JsFuture::from(promise).await.map_err(js_message)?;
    let text = value
        .as_string()
        .ok_or_else(|| "The passkey prompt returned an invalid response.".to_owned())?;
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|_| "The passkey prompt returned an invalid response.".to_owned())?;
    if parsed["ok"].as_bool() == Some(true) {
        Ok(parsed["credential"].clone())
    } else {
        Err(parsed["error"]
            .as_str()
            .unwrap_or("The passkey prompt failed.")
            .to_owned())
    }
}

fn js_message(value: JsValue) -> String {
    value
        .as_string()
        .unwrap_or_else(|| format!("The passkey prompt failed: {value:?}"))
}

#[derive(Clone, Default, Deserialize)]
struct PasskeyStatus {
    configured: bool,
    required: bool,
    #[serde(default = "default_max")]
    max: usize,
    #[serde(default)]
    passkeys: Vec<PasskeyInfo>,
}

#[derive(Clone, Deserialize)]
struct PasskeyInfo {
    id: String,
    name: String,
}

fn default_max() -> usize {
    8
}

async fn load_status() -> Result<PasskeyStatus, String> {
    let response = Request::get("/api/admin/passkeys")
        .send()
        .await
        .map_err(|_| "Could not load passkeys.".to_owned())?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    response
        .json()
        .await
        .map_err(|_| "Could not load passkeys.".to_owned())
}

async fn add_passkey(name: &str) -> Result<(), String> {
    let response = Request::post("/api/admin/passkeys/options")
        .send()
        .await
        .map_err(|_| "Could not start passkey setup.".to_owned())?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    let options: Value = response
        .json()
        .await
        .map_err(|_| "Could not start passkey setup.".to_owned())?;
    let credential = create(&options.to_string()).await?;
    let response = Request::post("/api/admin/passkeys")
        .json(&json!({"name":name,"credential":credential}))
        .map_err(|_| "Could not prepare passkey setup.".to_owned())?
        .send()
        .await
        .map_err(|_| "Could not save passkey.".to_owned())?;
    if response.ok() {
        Ok(())
    } else {
        Err(response_error(response).await)
    }
}

async fn remove_passkey(id: &str) -> Result<(), String> {
    let response = Request::delete(&format!("/api/admin/passkeys/{id}"))
        .send()
        .await
        .map_err(|_| "Could not remove passkey.".to_owned())?;
    if response.ok() {
        Ok(())
    } else {
        Err(response_error(response).await)
    }
}

async fn set_policy(require: bool) -> Result<(), String> {
    let response = Request::post("/api/admin/passkey-policy")
        .json(&json!({"require":require}))
        .map_err(|_| "Could not save the passkey setting.".to_owned())?
        .send()
        .await
        .map_err(|_| "Could not save the passkey setting.".to_owned())?;
    if response.ok() {
        Ok(())
    } else {
        Err(response_error(response).await)
    }
}

async fn revoke_sessions() -> Result<(), String> {
    let response = Request::post("/api/admin/sessions/revoke-all")
        .send()
        .await
        .map_err(|_| "Could not sign out host devices.".to_owned())?;
    if response.ok() {
        Ok(())
    } else {
        Err(response_error(response).await)
    }
}

async fn response_error(response: Response) -> String {
    let status = response.status();
    let message = response.text().await.unwrap_or_default();
    if message.is_empty() {
        format!("Request failed ({status}).")
    } else {
        message
    }
}

#[component]
pub(crate) fn PasskeySettings() -> impl IntoView {
    let data = RwSignal::new(None::<PasskeyStatus>);
    let status = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let label = RwSignal::new("This device".to_owned());
    let supported = supported();

    let refresh = move || {
        busy.set(true);
        spawn_local(async move {
            match load_status().await {
                Ok(next) => data.set(Some(next)),
                Err(error) => status.set(error),
            }
            busy.set(false);
        });
    };
    Effect::new(move |_| refresh());

    let add = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        status.set(String::new());
        let name = label.get_untracked();
        spawn_local(async move {
            match add_passkey(&name).await {
                Ok(()) => {
                    status.set("Passkey added.".to_owned());
                    busy.set(false);
                    refresh();
                }
                Err(error) => {
                    status.set(error);
                    busy.set(false);
                }
            }
        });
    };

    let remove = move |id: String| {
        let Some(window) = web_sys::window() else {
            return;
        };
        if !window
            .confirm_with_message("Remove this passkey?")
            .unwrap_or(false)
        {
            return;
        }
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        status.set(String::new());
        spawn_local(async move {
            match remove_passkey(&id).await {
                Ok(()) => {
                    status.set("Passkey removed.".to_owned());
                    busy.set(false);
                    refresh();
                }
                Err(error) => {
                    status.set(error);
                    busy.set(false);
                }
            }
        });
    };

    let toggle = move |event: web_sys::Event| {
        let require = event_target_checked(&event);
        if require
            && !web_sys::window()
                .and_then(|window| {
                    window
                        .confirm_with_message(
                            "Disable host password sign-in? Keep at least one working passkey.",
                        )
                        .ok()
                })
                .unwrap_or(false)
        {
            if let Some(input) = event
                .target()
                .and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
            {
                input.set_checked(false);
            }
            return;
        }
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        status.set(String::new());
        spawn_local(async move {
            match set_policy(require).await {
                Ok(()) => {
                    status.set("Passkey setting saved.".to_owned());
                    busy.set(false);
                    refresh();
                }
                Err(error) => {
                    status.set(error);
                    busy.set(false);
                    refresh();
                }
            }
        });
    };

    let revoke = move |_| {
        let Some(window) = web_sys::window() else {
            return;
        };
        if !window
            .confirm_with_message("Sign out every host browser, including this one?")
            .unwrap_or(false)
        {
            return;
        }
        busy.set(true);
        status.set(String::new());
        spawn_local(async move {
            match revoke_sessions().await {
                Ok(()) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().reload();
                    }
                }
                Err(error) => {
                    status.set(error);
                    busy.set(false);
                }
            }
        });
    };

    let configured = move || data.with(|data| data.as_ref().is_some_and(|data| data.configured));
    let required = move || data.with(|data| data.as_ref().is_some_and(|data| data.required));
    let empty =
        move || data.with(|data| data.as_ref().is_some_and(|data| data.passkeys.is_empty()));
    let max = move || data.with(|data| data.as_ref().map_or(8, |data| data.max));

    view! {
        <div class="settings-row passkey-settings">
            <label>"Passkeys"</label>
            <div class="passkey-controls">
                <p class="field-help" hidden=move || configured()>
                    "Passkeys are not configured on this server. Set RUDELGUCK_WEBAUTHN_RP_ID and RUDELGUCK_WEBAUTHN_ORIGIN, then restart Rudelguck."
                </p>
                <p class="field-help" hidden=move || !supported>
                    "This browser does not support passkeys. Use a modern browser over HTTPS."
                </p>
                <div hidden=move || !configured() || !supported>
                    <p class="field-help">"Use a passkey instead of the host password on this device."</p>
                    <ul class="passkey-list">
                        {move || data.get().map(|data| data.passkeys.into_iter().map(|entry| {
                            let id = entry.id.clone();
                            view! {
                                <li>
                                    <span>{entry.name}</span>
                                    <button type="button" class="button-compact danger-action"
                                        disabled=move || busy.get()
                                        on:click=move |_| remove(id.clone())>"Remove"</button>
                                </li>
                            }
                        }).collect::<Vec<_>>())}
                    </ul>
                    <p class="field-help" hidden=move || !empty()>"No passkeys registered yet."</p>
                    <div class="passkey-add">
                        <input aria-label="Passkey name" maxlength="40" placeholder="Passkey name"
                            prop:value=move || label.get()
                            on:input=move |event| label.set(event_target_value(&event)) />
                        <button type="button" class="button-compact"
                            disabled=move || busy.get() || data.with(|data| data.as_ref().is_some_and(|data| data.passkeys.len() >= data.max))
                            on:click=add>"Add passkey"</button>
                    </div>
                    <p class="field-help">
                        {move || format!("{} of {} passkeys used.", data.with(|data| data.as_ref().map_or(0, |data| data.passkeys.len())), max())}
                    </p>
                </div>
            </div>
        </div>
        <div class="settings-row">
            <label for="rudelguck-passkey-required">"Host sign-in"</label>
            <div class="passkey-controls">
                <label class="checkbox-row" for="rudelguck-passkey-required">
                    <input id="rudelguck-passkey-required" type="checkbox"
                        prop:checked=required
                        disabled=move || busy.get() || !configured() || (empty() && !required())
                        on:change=toggle />
                    <span>"Require a passkey for host sign-in"</span>
                </label>
                <p class="field-help">
                    "When enabled, the host password form stops working. To recover, remove config/host-passkey-only.txt on the server, then sign in with the password again."
                </p>
            </div>
        </div>
        <div class="settings-row">
            <label>"Host sessions"</label>
            <div class="passkey-controls">
                <button type="button" class="button-compact danger-action"
                    disabled=move || busy.get() on:click=revoke>"Sign out all host devices"</button>
                <p class="field-help">"Revokes every host session, including this browser."</p>
            </div>
        </div>
        <span class="field-help settings-error" role="status" hidden=move || status.with(String::is_empty)>{move || status.get()}</span>
    }
}
