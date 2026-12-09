use leptos::prelude::*;

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Edit,
    Remove,
    Delete,
    Up,
    Down,
    Play,
    Pause,
    Stop,
    Previous,
    Next,
    Volume,
    Muted,
    Popout,
    Fullscreen,
}

#[component]
pub(crate) fn ActionIcon(icon: Icon) -> impl IntoView {
    use Icon::*;
    let path = match icon {
        Edit => "m4 16 12-12a2 2 0 0 1 4 4L8 20l-5 1zM14 6l4 4",
        Remove => "m6 6 12 12M18 6 6 18",
        Delete => "M3 6h18M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7m4-7v7",
        Up => "m5 12 7-7 7 7M12 5v14",
        Down => "m5 12 7 7 7-7M12 5v14",
        Play => "M7 4v16l13-8z",
        Pause => "M8 5v14M16 5v14",
        Stop => "M5 5h14v14H5z",
        Previous => "M18 5 8 12l10 7zM5 5v14",
        Next => "m6 5 10 7-10 7zM19 5v14",
        Volume => "M3 9h4l5-5v16l-5-5H3zM16 8a6 6 0 0 1 0 8m3-11a10 10 0 0 1 0 14",
        Muted => "M3 9h4l5-5v16l-5-5H3zM16 9l6 6m0-6-6 6",
        Popout => "M14 4h6v6m0-6-9 9M10 5H4v15h15v-6",
        Fullscreen => "M4 9V4h5m6 0h5v5m0 6v5h-5m-6 0H4v-5",
    };
    view! { <svg class="action-icon" viewBox="0 0 24 24" aria-hidden="true"><path d=path /></svg> }
}
