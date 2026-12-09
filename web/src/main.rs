mod app;
mod browser;
mod chat;
mod clients;
mod connection;
mod diagnostics;
mod emoji;
mod emotes;
mod icons;
mod invites;
mod library;
mod moderation;
mod passkeys;
mod player;
mod playlist;
mod playlist_settings;
mod state;
mod sync;
mod timezone;
mod users;

use app::App;
use leptos::prelude::*;

fn main() {
    let path = web_sys::window()
        .and_then(|window| window.location().pathname().ok())
        .unwrap_or_default();
    if let Some(token) = path.strip_prefix("/night/") {
        let token = token.to_owned();
        leptos::mount::mount_to_body(move || view! { <invites::InvitePage token /> });
    } else {
        leptos::mount::mount_to_body(|| view! { <App /> });
    }
}
