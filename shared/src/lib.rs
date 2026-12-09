//! Recognizes the web video links Rudelguck can embed in a playlist.
//!
//! Playlist entries are still plain strings. Uploaded movies are file names and
//! web videos are stored as one canonical URL per provider, so the queue,
//! schedule, durations, and metadata all keep working without a second format.

/// A video host with an embeddable, synchronizable player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    YouTube,
    Vimeo,
    Dailymotion,
}

impl Provider {
    pub const fn key(self) -> &'static str {
        match self {
            Self::YouTube => "youtube",
            Self::Vimeo => "vimeo",
            Self::Dailymotion => "dailymotion",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::Vimeo => "Vimeo",
            Self::Dailymotion => "Dailymotion",
        }
    }
}

/// A recognized video link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaLink {
    pub provider: Provider,
    pub id: String,
    /// Vimeo unlisted-video key, when the link carries one.
    pub access_key: Option<String>,
}

impl MediaLink {
    /// Parses a pasted link, accepting the usual share, short, and embed forms.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        if input.is_empty()
            || input.len() > 500
            || input.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let input = input.split('#').next().unwrap_or(input);
        let rest = if let Some(rest) = input
            .strip_prefix("https://")
            .or_else(|| input.strip_prefix("http://"))
        {
            rest
        } else if input.contains("://") {
            return None;
        } else {
            input
        };
        let (authority, target) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.is_empty() || authority.contains('@') || authority.contains(':') {
            return None;
        }
        let host = authority.to_ascii_lowercase();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let segments = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();

        match host.as_str() {
            "youtu.be" => Self::youtube(segments.first().copied()),
            "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com" => Self::youtube_path(&segments, query),
            "vimeo.com" | "www.vimeo.com" | "player.vimeo.com" => Self::vimeo(&segments, query),
            "dai.ly" => Self::dailymotion(segments.first().copied()),
            "dailymotion.com" | "www.dailymotion.com" => Self::dailymotion_path(&segments),
            "geo.dailymotion.com" => Self::dailymotion(query_value(query, "video")),
            _ => None,
        }
    }

    fn youtube_path(segments: &[&str], query: &str) -> Option<Self> {
        let id = match segments {
            ["watch", ..] => query_value(query, "v"),
            ["shorts", id, ..] | ["embed", id, ..] | ["live", id, ..] | ["v", id, ..] => Some(*id),
            _ => None,
        };
        Self::youtube(id)
    }

    fn youtube(id: Option<&str>) -> Option<Self> {
        let id = id?;
        if !valid_token(id, 11, 11) {
            return None;
        }
        Some(Self {
            provider: Provider::YouTube,
            id: id.to_owned(),
            access_key: None,
        })
    }

    fn vimeo(segments: &[&str], query: &str) -> Option<Self> {
        let (id, embedded_key) = match segments {
            ["video", id, rest, ..] => (*id, Some(*rest)),
            ["video", id, ..] => (*id, None),
            [id, rest, ..] => (*id, Some(*rest)),
            [id] => (*id, None),
            _ => return None,
        };
        if !(5..=15).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let key = query_value(query, "h")
            .or(embedded_key)
            .filter(|key| valid_token(key, 6, 32))
            .map(str::to_owned);
        Some(Self {
            provider: Provider::Vimeo,
            id: id.to_owned(),
            access_key: key,
        })
    }

    fn dailymotion_path(segments: &[&str]) -> Option<Self> {
        let id = match segments {
            ["embed", "video", id, ..] | ["video", id, ..] => *id,
            _ => return None,
        };
        Self::dailymotion(Some(id))
    }

    fn dailymotion(id: Option<&str>) -> Option<Self> {
        let id = id?;
        let id = id.split_once('_').map_or(id, |(id, _)| id);
        if !valid_token(id, 4, 32) || !id.bytes().any(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        Some(Self {
            provider: Provider::Dailymotion,
            id: id.to_owned(),
            access_key: None,
        })
    }

    /// The URL stored in the playlist and used as the metadata and duration key.
    pub fn canonical(&self) -> String {
        match self.provider {
            Provider::YouTube => format!("https://www.youtube.com/watch?v={}", self.id),
            Provider::Vimeo => match &self.access_key {
                Some(key) => format!("https://vimeo.com/{}/{}", self.id, key),
                None => format!("https://vimeo.com/{}", self.id),
            },
            Provider::Dailymotion => {
                format!("https://www.dailymotion.com/video/{}", self.id)
            }
        }
    }

    /// A readable label for links that have no saved display title.
    pub fn fallback_title(&self) -> String {
        format!("{} · {}", self.provider.label(), self.id)
    }
}

/// Parses an entry and returns its canonical playlist form.
pub fn canonical_entry(entry: &str) -> Option<String> {
    MediaLink::parse(entry).map(|link| link.canonical())
}

/// True when an entry is a supported web video rather than an uploaded file.
pub fn is_remote(entry: &str) -> bool {
    MediaLink::parse(entry).is_some()
}

/// The display title to use when the saved metadata title is empty.
pub fn fallback_title(entry: &str) -> Option<String> {
    MediaLink::parse(entry).map(|link| link.fallback_title())
}

fn valid_token(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == key).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical(input: &str) -> String {
        canonical_entry(input).unwrap_or_default()
    }

    #[test]
    fn youtube_share_short_and_embed_links_share_one_canonical_form() {
        for input in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?feature=share&v=dQw4w9WgXcQ&t=42",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?autoplay=1",
            "youtube.com/watch?v=dQw4w9WgXcQ",
        ] {
            assert_eq!(
                canonical(input),
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "{input}"
            );
        }
    }

    #[test]
    fn vimeo_links_keep_an_unlisted_key() {
        assert_eq!(
            canonical("https://vimeo.com/76979871"),
            "https://vimeo.com/76979871"
        );
        assert_eq!(
            canonical("https://player.vimeo.com/video/76979871?h=abc123def4"),
            "https://vimeo.com/76979871/abc123def4"
        );
        assert_eq!(
            canonical("https://vimeo.com/76979871/abc123def4"),
            "https://vimeo.com/76979871/abc123def4"
        );
    }

    #[test]
    fn dailymotion_links_normalize_the_player_variants() {
        for input in [
            "https://www.dailymotion.com/video/x84sh87",
            "https://dai.ly/x84sh87",
            "https://www.dailymotion.com/embed/video/x84sh87?autoplay=1",
            "https://geo.dailymotion.com/player/x8lr5.html?video=x84sh87",
            "https://www.dailymotion.com/video/x84sh87_title-slug",
        ] {
            assert_eq!(
                canonical(input),
                "https://www.dailymotion.com/video/x84sh87",
                "{input}"
            );
        }
    }

    #[test]
    fn unsupported_or_incomplete_links_are_rejected() {
        for input in [
            "",
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/watch?v=short",
            "https://vimeo.com/channels/staffpicks",
            "https://vimeo.com/notanumber",
            "https://www.dailymotion.com/user/name",
            "javascript:alert(1)",
            "https://youtu.be/dQw4w9WgXcQ extra",
        ] {
            assert_eq!(canonical_entry(input), None, "{input}");
        }
    }

    #[test]
    fn fallback_titles_name_the_host_and_id() {
        let link = MediaLink::parse("https://youtu.be/dQw4w9WgXcQ").unwrap();
        assert_eq!(link.fallback_title(), "YouTube · dQw4w9WgXcQ");
        assert!(is_remote("https://vimeo.com/76979871"));
        assert!(!is_remote("movie.mp4"));
    }
}
