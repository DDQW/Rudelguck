# Rudelguck

Rudelguck has a Leptos browser client in `web/` and an Axum server in `server/`. Start with the feature you want to change.

| To edit | Open |
| --- | --- |
| Page title, stylesheet order, or script loading | [HTML entry point](web/index.html) |
| Room header, sign-in forms, room and account settings, or player controls | [Room view](web/src/app.rs) |
| Participant list, message composer, chat history, or message appearance | [Chat view](web/src/chat.rs) and [chat styles](web/assets/styles/chat.css) |
| Registered users list | [Registered users view](web/src/users.rs) and [users styles](web/assets/styles/users.css) |
| Room emote settings, emoji picker, or chat images | [Emote settings](web/src/emotes.rs), [emoji picker](web/src/emoji.rs), and [server emotes](server/src/emotes.rs) |
| Playlist rows, schedule times, or movie links | [Playlist view](web/src/playlist.rs) and [playlist styles](web/assets/styles/playlist.css) |
| Web-video links, embedded providers, and synchronized iframe playback | [Media library](web/src/library.rs), [video player](web/src/player.rs), and [embed bridge](web/assets/scripts/embeds.js) |
| YouTube, Vimeo, and Dailymotion link parsing | [Shared media links](shared/src/lib.rs) |
| Host queue controls, scheduling, uploads, or metadata editor | [Playlist settings view](web/src/playlist_settings.rs), [library requests](web/src/library.rs), and [settings styles](web/assets/styles/settings.css) |
| Shared colors, spacing, or control defaults | [Base styles](web/assets/styles/base.css) |
| Responsive layout or feature-specific styling | [Styles directory](web/assets/styles/). Each file includes the media queries for its feature. |
| Chat resizing, playlist toggle, or panel dismissal | [Layout script](web/assets/scripts/layout.js) and [floating playlist script](web/assets/scripts/floating-playlist.js) |
| Browser playback, drift correction, or room messages | [Video player](web/src/player.rs), [clock synchronization](web/src/sync.rs), and [connection handling](web/src/connection.rs) |

## Server

[main.rs](server/src/main.rs) registers the routes and owns shared room state. Follow a route to its handler or open a feature module directly.

| Feature | Source |
| --- | --- |
| Login, logout, guest access, and host sessions | [auth.rs](server/src/auth.rs) and [sessions.rs](server/src/sessions.rs) |
| Registered viewer accounts and moderation | [identity.rs](server/src/identity.rs) |
| Optional host passkeys | [passkey.rs](server/src/passkey.rs) |
| Library, uploads, metadata, and file serving | [media.rs](server/src/media.rs) |
| Chat storage, participant colors, and message history | [chat.rs](server/src/chat.rs) |
| WebSocket messages and room broadcasts | [socket.rs](server/src/socket.rs) |
| Playback state, queue changes, and scheduled starts | [playback.rs](server/src/playback.rs) and [schedule.rs](server/src/schedule.rs) |
| Host-only client diagnostics | [clients.rs](server/src/clients.rs) and [socket.rs](server/src/socket.rs) |

## Connected clients

Sign in at `/admin`, open **Room settings**, and select **Clients** for live connection, browser, device, and playback diagnostics. **Download CSV** exports the current table. Diagnostics are kept in memory for active connections. Optional browser metrics depend on browser support, and the socket peer address may belong to a reverse proxy.

## Viewer identity and moderation

Viewers can join with a nickname, open **Viewer settings → Account**, and select **Create account** after entering a password. This reserves their nickname case-insensitively. On another device, select **Sign in with a password** and enter the same nickname and password. Viewers can also reserve a nickname for their current browser without creating an account.

The host can grant or remove the **Co-host** role under **Room settings → Moderation**, including for registered viewers who are offline. Signed-in co-hosts can play, pause, and seek the shared video. Room settings, the playlist, and moderation require the host account.

The host can manage viewer restrictions from **Moderation** in **Room settings**. A ban disconnects the viewer and blocks room access. A shadowban lets the viewer see their own new chat messages in the current connection while keeping them out of public chat and history. Restrictions persist across service restarts and apply to the viewer's browser identity. Clearing browser cookies can create a new identity.

The host can review every registered account under **Room settings → Users**. The page shows each nickname, viewer or co-host role, restriction status, registration date, and whether the account is currently in the room. It refreshes when opened and on demand. Account management stays under **Moderation**.

## Sign-in protection

Password sign-in is rate-limited per client and per account. A client gets a burst of 10 attempts, refilled at one per minute. After five failed attempts for the same host or viewer name, the next failure imposes a five-second block; each further failure doubles it up to five minutes. Successful sign-in clears the account delay, and password changes have their own small budget. Host and viewer password checks use separate single-slot gates, so a viewer flood cannot block host access. Throttled requests return `429` with `Retry-After`; a full gate returns `503`. The limiter lives in memory, so restarting the service clears it. Clients behind the same NAT share a client budget.

The client address is the TCP peer address. When that peer is a trusted proxy, Rudelguck reads the rightmost untrusted address from `X-Forwarded-For`; IPv6 clients are grouped by `/64`. Trusted proxies default to loopback (`127.0.0.1/32,::1/128`). Set `RUDELGUCK_TRUSTED_PROXIES` to a comma-separated list of IPs or CIDRs, or `none`, when the proxy is not local. The proxy must append the real client address:

```nginx
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

Do not use `$http_x_forwarded_for`; clients can supply that header themselves. If a loopback proxy does not send `X-Forwarded-For`, all clients share one limit and the server logs a warning.

Use a long random host password (for example `openssl rand -base64 32`) and keep it in a password manager. These limits bound guessing; they do not make a weak or reused secret safe.

## Passkeys (optional)

Host passkeys are an optional alternative to the password. They are not a second factor and do not require a code: one browser/device prompt signs you in. Password sign-in remains available unless you explicitly disable it.

Passkeys need a stable HTTPS origin. Configure both values in the service environment and restart Rudelguck:

```sh
RUDELGUCK_WEBAUTHN_RP_ID=rudelguck.example.com
RUDELGUCK_WEBAUTHN_ORIGIN=https://rudelguck.example.com
```

The RP ID must be the registrable domain without a scheme or path. The origin must match the address in the browser exactly, including the port when one is used. `http://localhost` works for development; a bare IP address will not work. Changing the domain later invalidates existing passkeys, so keep the password available as a fallback.

Sign in with the password, open **Room settings → Security**, name the device, and select **Add passkey**. Repeat for each device you want. Removing a passkey does not sign out existing sessions. The browser may ask for the device/account unlock (Face ID, Touch ID, Windows Hello, or a PIN); that prompt is local to the passkey and is not an extra Rudelguck code.

**Require a passkey for host sign-in** disables the host password form. Add at least one passkey first. To recover if all passkeys are lost, remove `config/host-passkey-only.txt` from the Rudelguck data directory (for example `/var/lib/rudelguck/config/host-passkey-only.txt`) and sign in with the password again. That takes effect without a restart. The setting is off by default.

**Sign out all host devices** revokes every host session, including the current browser. It does not remove passkeys or change the password.

Keep `config/host-passkey-user-id.txt` with the rest of the data directory. Deleting it gives passkeys a new account identity and can make existing credentials unusable.

## Movie nights

In **Settings → Playlist**, use **New night** and give it a name, start date, and 24-hour start time. Choose movies under that night. Use **Rename** next to a night. A lineup without a start time stays in the manager until you schedule it or choose **Play now**. The schedule shows local start times in the **Time** column. A break applies before the next movie, including one added later. Playing a movie early leaves the scheduled start armed.

Timed screenings need a known duration for each movie. Install the MediaInfo CLI (`mediainfo`) on the server so Rudelguck can read durations directly from uploaded files. You can save an untimed lineup with an unknown duration. During manual playback, the host’s player can supply that duration when the movie ends.

Select **Share invite** on a scheduled night with at least one movie, then **Copy link**. Anyone with the link can see that night’s lineup and local start time, download a calendar event, or open the room’s join screen. The link still works during the screening and follows edits to the schedule. Select **Revoke link** to disable it. Removing or unscheduling the night also disables the link. A calendar file is a snapshot of the schedule at the time of download.

## YouTube, Vimeo, and Dailymotion links

In **Settings → Playlist → Media library**, paste a YouTube, Vimeo, or Dailymotion link and select **Add link**. Web videos join uploaded files in the library and can be added to a movie night or the active lineup like any other movie.

Playback uses the provider's embedded player. The room's play, pause, seek, previous, next, and stop controls drive it, and every viewer follows the same position. Provider controls are hidden so a viewer cannot pull the room out of sync. Ads, regional restrictions, and videos whose owners disable embedding are controlled by the provider.

Select **Edit** on a link to set its display title and length. A scheduled movie night needs every movie to have a known length. Set the length while editing, or play the link once in the room so the browser can report its duration when it ends. A lineup without a start time can keep an unknown length.

Dailymotion requires a Player ID for embedded playback. Create one in the Dailymotion Studio (or through the Dailymotion API) and set it on the server:

```sh
RUDELGUCK_DAILYMOTION_PLAYER_ID=your_player_id
```

The ID must contain only letters and digits. Without it, Rudelguck refuses Dailymotion links instead of adding one that cannot play. YouTube and Vimeo need no extra server configuration.

Rudelguck never downloads the video. The browser plays the provider's embed directly, so the provider's privacy policy and availability rules apply. Cross-origin embeds send the site origin to the provider, which Vimeo and Dailymotion use to authorize playback; the room path and invite tokens are not part of the referrer.

If a reverse proxy adds a Content-Security-Policy, allow scripts, frames, and media from the provider origins. Do not replace the page's referrer policy with `no-referrer`; provider playback checks need the site origin.

## Resumable movie uploads

Use **Upload** under **Settings → Playlist → Media library** to send an MP4 or WebM. After an interruption, select **Resume upload** or choose the same file again after reloading the page. Rudelguck checks the selected file against the saved bytes before resuming, including after a server restart. It publishes the video to the library when the transfer is complete.

Use **Discard partial upload** to clear saved progress for the selected file. Rudelguck clears progress older than seven days when a new upload is started. Uploads send chunks of up to 4 MiB. A reverse proxy must accept requests of that size and pass the `PATCH` method.

## Custom emotes

In **Settings → Account → Room emotes**, everyone in the room can browse the shared collection. Choose a GIF or PNG, enter a shortcode, and select **Add emote** to share it. Anyone can type its shortcode in chat or pick it from **Room emotes** in the emoji picker. If older emotes share a shortcode, settings and the picker show a distinct shortcode for each. Only the uploader can remove an emote. Previously sent images still appear in chat history. Personal text shortcuts are available under **Saved text shortcuts**.

## Build and test

Install Rust 1.89 or newer with `rustup` and install Trunk once with `cargo install --locked trunk`. Run these commands from the source directory.

```sh
rustup target add wasm32-unknown-unknown
cargo test --workspace --locked
(cd web && trunk build --release --locked)
```

Trunk puts the browser bundle in `web/dist/`. Make edits in `web/src/`, `web/assets/`, or `web/index.html` and rebuild. `cargo build --release --locked -p rudelguck-server` builds a server binary for the machine running Cargo. Build that binary on Appbox for its Linux environment.

## Deploy to Appbox

After building the browser bundle, run this from the local source directory. This uses the existing `ssh appbox` alias and briefly restarts `rudelguck.service`.

```sh
(
  set -e -o pipefail
  release=$(ssh appbox 'mktemp -d /opt/rudelguck/release.XXXXXXXX')
  printf 'Appbox release directory is %s\n' "$release"
  COPYFILE_DISABLE=1 tar -czf - AGENTS.md README.md Cargo.toml Cargo.lock \
    shared server web/Cargo.toml web/Trunk.toml web/index.html web/src web/assets web/dist |
    ssh appbox "mkdir '$release/source' && tar --no-same-owner -xzf - -C '$release/source'"

  ssh appbox bash -se -- "$release" <<'APPBOX'
set -o pipefail
release=$1
live=/opt/rudelguck
bin=/usr/local/bin/rudelguck-server
cd "$release/source"
CARGO_TARGET_DIR="$release/target" cargo build --release --locked -p rudelguck-server
test -s web/dist/rudelguck-client_bg.wasm
chmod -R a+rX web/dist
cp -a "$bin" "$release/previous-server"
install -m 0755 "$release/target/release/rudelguck-server" "$bin.next"

systemctl stop rudelguck
mv -T "$live/web/dist" "$release/previous-dist"
mv -T web/dist "$live/web/dist"
mv -Tf "$bin.next" "$bin"
restorecon "$bin"
restorecon -R "$live/web/dist"
systemctl start rudelguck
curl -fsS --retry 4 --retry-connrefused --retry-delay 1 http://127.0.0.1:3838/api/health
systemctl is-active rudelguck

mv -T "$live/source" "$release/previous-source"
mv -T "$release/source" "$live/source"
APPBOX
)
```

The health endpoint should return `rudelguck-ok`. Reload the room in your browser to check the change. Appbox keeps its database and settings in `/var/lib/rudelguck`. If the new service fails to start, stop it, restore `previous-server` to `/usr/local/bin/rudelguck-server` and `previous-dist` to `/opt/rudelguck/web/dist` from the printed release directory, then start the service again. Move the failed `dist` aside before restoring the previous one.
