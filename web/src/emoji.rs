use crate::browser::{local_get, local_set};
use leptos::{html, prelude::*};
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};
use unicode_segmentation::UnicodeSegmentation;

const EMOJI_DATA: &str = include_str!("emoji-data.tsv");
static CHAT_EMOJIS: LazyLock<HashSet<Cow<'static, str>>> = LazyLock::new(|| {
    EMOJI_DATA
        .lines()
        .filter(|line| !line.starts_with('#'))
        .flat_map(|line| line.split('\t').skip(2))
        .map(without_emoji_selector)
        .collect()
});

fn without_emoji_selector(symbol: &str) -> Cow<'_, str> {
    if symbol.contains('\u{fe0f}') {
        Cow::Owned(symbol.replace('\u{fe0f}', ""))
    } else {
        Cow::Borrowed(symbol)
    }
}

fn chat_emojis(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.grapheme_indices(true).filter(|(_, symbol)| {
        !symbol.is_ascii() && CHAT_EMOJIS.contains(without_emoji_selector(symbol).as_ref())
    })
}

pub(crate) fn append_chat_text(pieces: &mut Vec<AnyView>, text: &str) {
    let mut plain_start = 0;
    for (start, symbol) in chat_emojis(text) {
        if plain_start < start {
            pieces.push(text[plain_start..start].to_owned().into_any());
        }
        pieces.push(view! { <span class="chat-emoji">{symbol.to_owned()}</span> }.into_any());
        plain_start = start + symbol.len();
    }
    if plain_start < text.len() {
        pieces.push(text[plain_start..].to_owned().into_any());
    }
}

#[cfg(test)]
mod tests {
    use super::chat_emojis;

    #[test]
    fn chat_recognizes_whole_emoji_without_matching_plain_text() {
        let text = "Hi 👩🏽‍💻 1️⃣ 🇩🇪 ❤ :wave: 123";
        assert_eq!(
            chat_emojis(text)
                .map(|(_, symbol)| symbol)
                .collect::<Vec<_>>(),
            ["👩🏽‍💻", "1️⃣", "🇩🇪", "❤"],
        );
    }
}

const GROUPS: &[(&str, &str)] = &[
    (
        "Smileys & Emotion",
        "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM8 10h.01M16 10h.01M8 14a4.5 4.5 0 0 0 8 0",
    ),
    (
        "People & Body",
        "M15.5 8a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0zM5 20v-1a5 5 0 0 1 5-5h4a5 5 0 0 1 5 5v1",
    ),
    (
        "Animals & Nature",
        "M4 12V5l5 3a9 9 0 0 1 6 0l5-3v7a8 8 0 0 1-16 0zM9 13h.01M15 13h.01M11 16h2",
    ),
    (
        "Food & Drink",
        "M4 10h16a7 7 0 0 0-7-5h-2a7 7 0 0 0-7 5zM4 14h16M4 17h16v1a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z",
    ),
    (
        "Travel & Places",
        "M3 16v-3l2-2 2-5h10l2 5 2 2v3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM5 11h14M6 17v2m12-2v2M7 14h.01M17 14h.01",
    ),
    (
        "Activities",
        "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM7 5c4 1 8 5 9 12M5 16c1-4 5-8 12-9M3 12h18",
    ),
    (
        "Objects",
        "M9 18h6m-5 3h4M8 15a6 6 0 1 1 8 0c-.7.6-1 1.3-1 2H9c0-.7-.3-1.4-1-2z",
    ),
    (
        "Symbols",
        "M12 20 4.5 13a4.5 4.5 0 0 1 6.3-6.4L12 8l1.2-1.4a4.5 4.5 0 0 1 6.3 6.4z",
    ),
    ("Flags", "M5 21V4m0 1c5-4 9 3 14 0v10c-5 3-9-4-14 0"),
];

const TONE_STORAGE_KEY: &str = "rudelguck-emoji-skin-tone";
const SKIN_TONES: &[(&str, &str)] = &[
    ("Light", "👍🏻"),
    ("Medium-light", "👍🏼"),
    ("Medium", "👍🏽"),
    ("Medium-dark", "👍🏾"),
    ("Dark", "👍🏿"),
];

pub(crate) fn saved_emoji_tone() -> usize {
    local_get(TONE_STORAGE_KEY)
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|tone| *tone < SKIN_TONES.len())
        .unwrap_or(0)
}

fn entries(tone: usize) -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    EMOJI_DATA.lines().filter_map(move |line| {
        let mut fields = line.split('\t');
        let group = fields.next()?;
        let name = fields.next()?;
        let first = fields.next()?;
        let symbol = if tone == 0 {
            first
        } else {
            fields.nth(tone - 1).unwrap_or(first)
        };
        Some((group, symbol, name))
    })
}

#[component]
pub(crate) fn EmojiTonePicker(tone: RwSignal<usize>) -> impl IntoView {
    view! {
        <div class="settings-row">
            <span class="emoji-tone-label" id="emoji-tone-label">"Emoji skin tone"</span>
            <div class="emoji-tone-options" role="group" aria-labelledby="emoji-tone-label">
                {SKIN_TONES.iter().enumerate().map(|(index, &(label, symbol))| view! {
                    <button type="button" title=label aria-label=label
                        aria-pressed=move || (tone.get() == index).to_string()
                        on:click=move |_| {
                            tone.set(index);
                            local_set(TONE_STORAGE_KEY, &index.to_string());
                        }>{symbol}</button>
                }).collect_view()}
            </div>
        </div>
    }
}

#[component]
pub(crate) fn EmojiPicker(
    on_pick: Callback<String>,
    tone: RwSignal<usize>,
    images: RwSignal<crate::emotes::Images>,
) -> impl IntoView {
    let picker = NodeRef::<html::Details>::new();
    let open = RwSignal::new(false);
    let category = RwSignal::new(GROUPS[0].0);
    let search = RwSignal::new(String::new());

    view! {
        <details class="chat-emoji-picker" node_ref=picker
            on:toggle=move |_| {
                open.set(picker.get_untracked().is_some_and(|element| element.open()));
            }>
            <summary title="Emojis" aria-label="Emojis"><span aria-hidden="true">"☺"</span></summary>
            <Show when=move || open.get()>
                <section class="chat-emoji-panel" aria-label="Emoji picker">
                    <input class="chat-emoji-search" type="search" aria-label="Search emojis" placeholder="Search emojis"
                        prop:value=move || search.get() on:input=move |event| search.set(event_target_value(&event)) />
                    {move || {
                        let query=search.get().trim_matches(':').to_lowercase();
                        let items=images.get().into_iter().filter(|(name,_)|name.to_lowercase().contains(&query)).map(|(name,emote)|{
                            let code=format!(":{name}:");
                            view! { <button type="button" title=code.clone() aria-label=code.clone() on:click=move |_| {
                                if let Some(details)=picker.get_untracked(){details.set_open(false);}
                                on_pick.run(code.clone());
                            }><img src=crate::emotes::image_url(emote.id) alt=name /></button> }
                        }).collect_view();
                        (!items.is_empty()).then(||view! { <div class="custom-emote-picker"><span>"Room emotes"</span><div>{items}</div></div> })
                    }}
                    <div class="chat-emoji-categories" role="group" aria-label="Emoji categories">
                        {GROUPS.iter().map(|&(group, icon)| view! {
                            <button type="button" title=group aria-label=group
                                aria-pressed=move || (category.get() == group && search.with(|text| text.trim().is_empty())).to_string()
                                on:click=move |_| {
                                    category.set(group);
                                    search.set(String::new());
                                }>
                                <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d=icon/></svg>
                            </button>
                        }).collect_view()}
                    </div>
                    {move || {
                        let category = category.get();
                        let search = search.get().to_lowercase();
                        let terms = search.split_whitespace().collect::<Vec<_>>();
                        let matches = entries(tone.get()).filter(|(group, _, name)| {
                            if terms.is_empty() {
                                *group == category
                            } else {
                                let name = name.to_lowercase();
                                terms.iter().all(|term| name.contains(term))
                            }
                        }).map(|(_, symbol, name)| {
                            view! {
                                <button type="button" title=name aria-label=name
                                    on:click=move |_| {
                                        if let Some(element) = picker.get_untracked() {
                                            element.set_open(false);
                                        }
                                        on_pick.run(symbol.to_owned());
                                    }>{symbol}</button>
                            }
                        }).collect_view();
                        if matches.is_empty() && images.with(|list| !list.keys().any(|name|name.to_lowercase().contains(search.trim_matches(':')))) {
                            view! { <p class="chat-emoji-empty">"No emojis found."</p> }.into_any()
                        } else {
                            view! { <div class="chat-emoji-grid">{matches}</div> }.into_any()
                        }
                    }}
                </section>
            </Show>
        </details>
    }
}
