use crate::chat::ChatLog;
use leptos::{html, prelude::*};
use serde_json::Value;

/// Room signals shared by the views, WebSocket handlers, and video player.
#[derive(Clone, Copy)]
pub(crate) struct Ui {
    pub(crate) video: NodeRef<html::Video>,
    pub(crate) embed_host: NodeRef<html::Div>,
    pub(crate) name: WriteSignal<String>,
    pub(crate) status: WriteSignal<String>,
    pub(crate) status_read: ReadSignal<String>,
    pub(crate) connected: WriteSignal<bool>,
    pub(crate) logged: WriteSignal<bool>,
    pub(crate) logged_read: ReadSignal<bool>,
    pub(crate) name_needed: RwSignal<bool>,
    pub(crate) registered: WriteSignal<bool>,
    pub(crate) role: WriteSignal<String>,
    pub(crate) role_read: ReadSignal<String>,
    pub(crate) viewers: WriteSignal<usize>,
    pub(crate) users: WriteSignal<Vec<(String, bool, String)>>,
    pub(crate) chat: ChatLog,
    pub(crate) emote_revision: RwSignal<u64>,
    pub(crate) chat_cursor: ReadSignal<Option<i64>>,
    pub(crate) chat_cursor_write: WriteSignal<Option<i64>>,
    pub(crate) chat_done_write: WriteSignal<bool>,
    pub(crate) chat_loading: RwSignal<bool>,
    pub(crate) queue: RwSignal<Vec<String>>,
    pub(crate) current_index: RwSignal<Option<usize>>,
    pub(crate) library: WriteSignal<Vec<String>>,
    pub(crate) current: RwSignal<Option<String>>,
    pub(crate) playing: WriteSignal<bool>,
    pub(crate) stopped: WriteSignal<bool>,
    pub(crate) intermission: RwSignal<Option<u64>>,
    pub(crate) position: WriteSignal<f64>,
    pub(crate) duration: WriteSignal<f64>,
    pub(crate) overlay: RwSignal<bool>,
    pub(crate) detached: ReadSignal<bool>,
    pub(crate) scrubbing: ReadSignal<bool>,
    pub(crate) room_name: WriteSignal<String>,
    pub(crate) schedule: RwSignal<Value>,
    pub(crate) metadata: WriteSignal<Value>,
    pub(crate) color: WriteSignal<String>,
}
