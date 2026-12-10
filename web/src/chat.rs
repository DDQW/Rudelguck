use crate::{
    browser::local_datetime,
    connection::{load_older_chat, send_chat},
    emoji::EmojiPicker,
    playlist::movie_title,
    state::Ui,
};
use leptos::{html, prelude::*};
use serde_json::Value;
use std::sync::Arc;

#[component]
fn HostCrown() -> impl IntoView {
    view! { <span class="host-crown" role="img" aria-label="Host" title="Host">"👑"</span> }
}

const CHAT_PAGE_SIZE: usize = 100;
const HISTORY_LOAD_MARGIN: f64 = 160.0;

#[derive(Clone)]
struct ChatPage {
    key: u32,
    messages: ArcRwSignal<Vec<Arc<Value>>>,
    first_continues: ArcRwSignal<bool>,
}

impl ChatPage {
    fn new(key: u32, messages: Vec<Value>, first_continues: bool) -> Self {
        Self {
            key,
            messages: ArcRwSignal::new(messages.into_iter().map(Arc::new).collect()),
            first_continues: ArcRwSignal::new(first_continues),
        }
    }

    fn continues_with(&self, line: &Value) -> bool {
        self.messages
            .with_untracked(|messages| messages.last().is_some_and(|last| continues(last, line)))
    }
}

#[derive(Clone)]
struct PendingMessage {
    request_id: u32,
    draft: String,
    text: String,
    error: ArcRwSignal<Option<String>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ChatLog {
    pages: RwSignal<Vec<ChatPage>>,
    pending: RwSignal<Vec<PendingMessage>>,
    draft: RwSignal<String>,
    next_page: RwSignal<u32>,
    next_request: RwSignal<u32>,
    pub(crate) receipts: RwSignal<bool>,
}

impl ChatLog {
    pub(crate) fn new() -> Self {
        Self {
            pages: RwSignal::new(Vec::new()),
            pending: RwSignal::new(Vec::new()),
            draft: RwSignal::new(String::new()),
            next_page: RwSignal::new(0),
            next_request: RwSignal::new(0),
            receipts: RwSignal::new(false),
        }
    }

    pub(crate) fn reset(&self, history: Vec<Value>) {
        self.pages.set(vec![self.new_page(history, false)]);
    }

    fn new_page(&self, messages: Vec<Value>, first_continues: bool) -> ChatPage {
        let key = self.next_page.get_untracked();
        self.next_page.set(key.wrapping_add(1));
        ChatPage::new(key, messages, first_continues)
    }

    pub(crate) fn append(&self, line: Value) {
        let last = self.pages.with_untracked(|pages| pages.last().cloned());
        if let Some(page) = &last
            && page.messages.with_untracked(Vec::len) < CHAT_PAGE_SIZE
        {
            page.messages
                .update(|messages| messages.push(Arc::new(line)));
        } else {
            let first_continues = last.is_some_and(|page| page.continues_with(&line));
            let page = self.new_page(vec![line], first_continues);
            self.pages.update(|pages| pages.push(page));
        }
    }

    pub(crate) fn prepend(&self, history: Vec<Value>) {
        if let Some(page) = self.pages.with_untracked(|pages| pages.first().cloned()) {
            let first_continues = page.messages.with_untracked(|messages| {
                history
                    .last()
                    .zip(messages.first())
                    .is_some_and(|(previous, first)| continues(previous, first))
            });
            page.first_continues.set(first_continues);
        }
        let page = self.new_page(history, false);
        self.pages.update(|pages| pages.insert(0, page));
    }

    pub(crate) fn request_id(&self) -> u32 {
        self.next_request.update(|id| *id = id.wrapping_add(1));
        self.next_request.get_untracked()
    }

    pub(crate) fn pending(&self, request_id: u32, draft: String, text: String) {
        self.pending.update(|pending| {
            pending.push(PendingMessage {
                request_id,
                draft,
                text,
                error: ArcRwSignal::new(None),
            })
        });
    }

    pub(crate) fn receipt(&self, request_id: u32, error: Option<&str>) {
        if let Some(error) = error {
            self.pending.with_untracked(|pending| {
                if let Some(message) = pending
                    .iter()
                    .find(|message| message.request_id == request_id)
                {
                    message.error.set(Some(error.to_owned()));
                }
            });
        } else {
            self.remove_pending(request_id);
        }
    }

    pub(crate) fn interrupted(&self) {
        self.pending.with_untracked(|pending| {
            for message in pending {
                if message.error.with_untracked(Option::is_none) {
                    message.error.set(Some("Delivery unconfirmed".into()));
                }
            }
        });
    }

    fn remove_pending(&self, request_id: u32) {
        self.pending
            .update(|pending| pending.retain(|message| message.request_id != request_id));
    }
}

fn sender(line: &Value) -> Option<(&str, bool)> {
    line["name"]
        .as_str()
        .filter(|_| line["movie_event"]["file"].as_str().is_none())
        .map(|name| (name, line["host"].as_bool().unwrap_or(false)))
}

fn continues(previous: &Value, line: &Value) -> bool {
    sender(line).is_some_and(|current| sender(previous) == Some(current))
}

fn chat_rows(messages: &[Arc<Value>], first_continues: bool) -> Vec<(Arc<Value>, bool)> {
    let mut previous_sender = None;
    messages
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let current = sender(line);
            let continuation = if index == 0 {
                first_continues
            } else {
                current.is_some() && current == previous_sender
            };
            previous_sender = current;
            (Arc::clone(line), continuation)
        })
        .collect()
}

#[component]
pub(crate) fn Chat(
    ui: Ui,
    users: ReadSignal<Vec<(String, bool, String)>>,
    name: ReadSignal<String>,
    member_list_open: ReadSignal<bool>,
    chat_done: ReadSignal<bool>,
    on_account: Callback<()>,
) -> impl IntoView {
    let scroller = NodeRef::<html::Div>::new();
    let messages = NodeRef::<html::Div>::new();
    // Older pages load when the top of the history is scrolled into view, so the chat
    // needs no separate "Earlier messages" control above the log.
    let on_scroll = move |_| {
        if chat_done.get_untracked() {
            return;
        }
        let Some((scroller, messages)) = scroller.get_untracked().zip(messages.get_untracked())
        else {
            return;
        };
        let offset =
            messages.get_bounding_client_rect().top() - scroller.get_bounding_client_rect().top();
        if offset > -HISTORY_LOAD_MARGIN {
            load_older_chat(ui);
        }
    };
    view! {
        <section class="chat">
            <div class="chat-main">
                <div class="users-pane" aria-label="Connected users" hidden=move || !member_list_open.get()>
                    <ul class="users-list">
                        {move || users.get().into_iter().map(|(nickname,host,color)| {
                            let selected_name=nickname.clone();
                            view! { <li class=if host {"user-host"} else {""} title=if host {"Host"} else {"Viewer"}
                                on:click=move |_| {
                                    if selected_name==name.get_untracked() {
                                        on_account.run(());
                                    }
                                }>
                                <participant-name class="user-name" data-name-color=color>{nickname}{host.then(|| view! { <HostCrown /> })}</participant-name>
                            </li> }
                        }).collect_view()}
                    </ul>
                </div>
                <div class="conversation">
                    <div class="chat-scroll" node_ref=scroller on:scroll=on_scroll>
                        <div class="chat-messages" role="list" node_ref=messages>
                            <For
                                each=move || ui.chat.pages.get()
                                key=|page| page.key
                                children=move |page| view! { <ChatPageRows page users /> }
                            />
                            <For
                                each=move || ui.chat.pending.get()
                                key=|message| message.request_id
                                children=move |message| view! { <PendingChatRow chat=ui.chat message /> }
                            />
                        </div>
                    </div>
                </div>
            </div>
        </section>
    }
}

#[component]
fn ChatPageRows(page: ChatPage, users: ReadSignal<Vec<(String, bool, String)>>) -> impl IntoView {
    view! {
        <ul class="chat-page" role="presentation">
            <For
                each=move || {
                    let first_continues = page.first_continues.get();
                    page.messages.with(|messages| chat_rows(messages, first_continues))
                }
                // Prepending history can change whether this page starts with a sender heading.
                key=|(line, continuation)| (line["id"].as_i64(), *continuation)
                children=move |(line, continuation)| {
                    if let Some(file) = line["movie_event"]["file"].as_str() {
                        let label = line["name"].as_str().unwrap_or_default().to_owned();
                        let title = movie_title(file, &line["movie_event"]);
                        let time = line["timestamp_ms"].as_i64().map(|ms| {
                            let local = local_datetime(ms);
                            let clock = local.split_once('T').map(|(_, time)| time.to_owned());
                            let date = local.replace('T', " ");
                            view! { <time datetime=local title=date>{clock}</time> }
                        });
                        return view! { <li role="listitem" class="chat-movie-event">
                            <span>{label}" · "<strong>{title}</strong></span>
                            {time}
                        </li> }.into_any();
                    }
                    let heading = (!continuation).then(|| {
                        let nickname = line["name"].as_str().unwrap_or("Guest").to_string();
                        let host = line["host"].as_bool().unwrap_or(false);
                        let stored_color = line["color"].as_str().unwrap_or("#cad3e1").to_string();
                        let sender = nickname.clone();
                        let color = move || users.with(|members| {
                            members.iter()
                                .find(|(member_name, member_host, _)| member_name == &sender && *member_host == host)
                                .map(|(_, _, latest_color)| latest_color)
                                .unwrap_or(&stored_color)
                                .clone()
                        });
                        view! {
                            <participant-name class="chat-sender" data-name-color=color>{nickname}{host.then(|| view! { <HostCrown /> })}</participant-name>
                            <span class="chat-colon">": "</span>
                        }
                    });
                    let text = line["text"].as_str().unwrap_or_default();
                    view! {<li role="listitem" class="chat-entry" class:chat-continuation=continuation>
                        {heading}
                        <span class="chat-text">{crate::emotes::message_content(text, &line["emotes"])}</span>
                    </li>}.into_any()
                }
            />
        </ul>
    }
}

#[component]
fn PendingChatRow(chat: ChatLog, message: PendingMessage) -> impl IntoView {
    let error = message.error;
    let has_no_error = error.clone();
    let request_id = message.request_id;
    let restore_draft = move |_| {
        if chat.draft.with_untracked(String::is_empty) {
            chat.draft.set(message.draft.clone());
            chat.remove_pending(request_id);
        }
    };
    view! {
        <div role="listitem" class="chat-pending">
            <span class="chat-text">{message.text}</span>
            <span class="chat-delivery-status" role="status">
                {move || error.get().unwrap_or_else(|| "Sending…".into())}
            </span>
            <button type="button" class="text-action" hidden=move || has_no_error.with(Option::is_none)
                disabled=move || !chat.draft.with(String::is_empty)
                on:click=restore_draft>"Restore draft"</button>
        </div>
    }
}

#[component]
pub(crate) fn ChatComposer(
    ui: Ui,
    connected: ReadSignal<bool>,
    emoji_tone: RwSignal<usize>,
    emotes: RwSignal<String>,
    images: RwSignal<crate::emotes::Images>,
) -> impl IntoView {
    const MAX_LENGTH: u32 = 500;
    let message = ui.chat.draft;
    let composer = NodeRef::<html::Textarea>::new();
    let insert_emoji = Callback::new(move |emoji: String| {
        let Some(composer) = composer.get_untracked() else {
            return;
        };
        let length = composer.text_length();
        let start = composer.selection_start().ok().flatten().unwrap_or(length);
        let end = composer.selection_end().ok().flatten().unwrap_or(length);
        let remaining = length.saturating_sub(end.saturating_sub(start));
        if remaining + emoji.encode_utf16().count() as u32 <= MAX_LENGTH
            && composer
                .set_range_text_with_start_and_end_and_mode(&emoji, start, end, "end")
                .is_ok()
        {
            message.set(composer.value());
        }
        let _ = composer.focus();
    });

    view! {
        <div class="chat-composer" data-draft=move || message.get()>
            <textarea node_ref=composer aria-label="Chat message" placeholder="Message" maxlength=MAX_LENGTH rows="1"
                prop:value=move || message.get()
                on:input=move |e| message.set(event_target_value(&e))
                on:keydown=move |e: web_sys::KeyboardEvent| {
                    if e.key() == "Enter" && !e.shift_key() && !e.is_composing() {
                        e.prevent_default();
                        let text = message.get_untracked().trim().to_string();
                        if connected.get_untracked() && !text.is_empty() {
                            let expanded = emotes.with_untracked(|source| images.with_untracked(|list| crate::emotes::expand(&text, source, list)));
                            if send_chat(ui, text, expanded) {
                                message.set(String::new());
                            }
                        }
                    }
                }
            ></textarea>
            <EmojiPicker on_pick=insert_emoji tone=emoji_tone images />
        </div>
    }
}
