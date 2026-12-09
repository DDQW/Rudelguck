//! Server-owned movie-night schedule. No transcoding; metadata is read with MediaInfo.
use futures_util::{StreamExt, stream};
use rudelguck_media::MediaLink;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{process::Command, time::timeout};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Plan {
    pub start_ms: Option<i64>,
    pub night_id: Option<String>,
    pub night_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_token: Option<String>,
    pub preview: bool,
    pub enabled: bool,
    pub started: bool,
    pub breaks_after: Vec<u64>,
    pub break_until_ms: Option<i64>,
    pub pending_index: Option<usize>,
    pub current_started_ms: Option<i64>,
    pub paused_position: f64,
    pub paused: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PlannedNight {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_token: Option<String>,
    pub start_ms: Option<i64>,
    pub queue: Vec<String>,
    pub breaks_after: Vec<u64>,
    pub durations_ms: HashMap<String, u64>,
}

impl PlannedNight {
    pub fn snapshot(&self) -> Value {
        let plan = Plan {
            enabled: self.start_ms.is_some(),
            start_ms: self.start_ms,
            breaks_after: self.breaks_after.clone(),
            ..Plan::default()
        };
        json!({
            "id": self.id, "name": self.name, "start_ms": self.start_ms, "queue": self.queue,
            "breaks_after": self.breaks_after,
            "timeline": plan.timeline(&self.queue, &self.durations_ms, None, false, 0.0)
        })
    }
}

impl Plan {
    pub fn load(root: &Path, len: usize) -> io::Result<Self> {
        let mut plan: Plan = match fs::read(root.join("config/schedule.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error),
        };
        plan.normalize(len);
        Ok(plan)
    }
    pub fn normalize(&mut self, len: usize) {
        self.breaks_after.resize(len, 0);
        self.breaks_after.truncate(len);
        for value in &mut self.breaks_after {
            *value = (*value).min(6 * 3600);
        }
        if self.pending_index.is_some_and(|idx| idx >= len) {
            self.pending_index = None;
            self.break_until_ms = None;
        }
        if len == 0 {
            self.enabled = false;
            self.started = false;
        }
    }
    pub fn record(&mut self, playing: bool, position: f64) {
        if !self.enabled {
            return;
        }
        let now = now_ms();
        self.paused = !playing;
        self.paused_position = position.max(0.0);
        self.current_started_ms = if playing {
            Some(now.saturating_sub((position.max(0.0) * 1000.0) as i64))
        } else {
            None
        };
    }
    pub fn timeline(
        &self,
        queue: &[String],
        durations: &HashMap<String, u64>,
        current_index: Option<usize>,
        playing: bool,
        position: f64,
    ) -> Vec<Value> {
        let now = now_ms();
        let mut cursor = if self.enabled { self.start_ms } else { None };
        let mut entries = Vec::with_capacity(queue.len() * 2);
        for (idx, name) in queue.iter().enumerate() {
            if self.enabled && self.pending_index == Some(idx) {
                cursor = self.break_until_ms;
            }
            let pause_seconds = self.breaks_after.get(idx).copied().unwrap_or(0);
            let break_start = self
                .break_until_ms
                .filter(|_| self.pending_index == Some(idx + 1))
                .map(|end| end.saturating_sub((pause_seconds * 1000) as i64));
            let duration_ms = durations.get(name).copied().map(|ms| ms as i64);
            if let Some((start, duration)) = break_start.zip(duration_ms) {
                cursor = Some(start.saturating_sub(duration));
            } else if self.enabled && self.started && current_index == Some(idx) {
                let played_ms = (position.max(0.0) * 1000.0) as i64;
                cursor = Some(break_start.unwrap_or(now).saturating_sub(played_ms));
            }
            entries.push(json!({"kind":"movie", "index":idx, "name":name,
                "start_ms":cursor, "duration_seconds":duration_ms.map(|ms| ms / 1000)}));
            cursor =
                cursor.and_then(|start| duration_ms.map(|duration| start.saturating_add(duration)));
            if self.enabled && self.started && current_index == Some(idx) && !playing {
                // A paused film has no fixed end time; the estimate slips with the clock.
                cursor = duration_ms.map(|duration| {
                    now.saturating_add(duration.saturating_sub((position.max(0.0) * 1000.0) as i64))
                });
            }
            if pause_seconds > 0 && idx + 1 < queue.len() {
                cursor = break_start.or(cursor);
                entries.push(json!({"kind":"break", "after_index":idx,
                    "duration_seconds":pause_seconds, "start_ms":cursor}));
                cursor = cursor.map(|start| start.saturating_add((pause_seconds * 1000) as i64));
            }
        }
        entries
    }
}

// Reading metadata does not re-encode, remux or otherwise modify the media file.
// MediaInfo returns General/Duration in milliseconds.
pub async fn read_duration_ms(path: &Path) -> Option<u64> {
    let md = tokio::fs::symlink_metadata(path).await.ok()?;
    if !md.file_type().is_file() {
        return None;
    }
    let mut command = Command::new("mediainfo");
    command
        .kill_on_drop(true)
        .arg("--Inform=General;%Duration%")
        .arg(path);
    let output = timeout(Duration::from_secs(10), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let raw: f64 = text.trim().parse().ok()?;
    if !raw.is_finite() || !(1.0..=172_800_000.0).contains(&raw) {
        return None;
    }
    Some(raw.round() as u64)
}

pub async fn read_queue_durations(root: &Path, queue: &[String]) -> HashMap<String, u64> {
    let media = root.join("media");
    let names: HashSet<_> = queue
        .iter()
        .filter(|name| MediaLink::parse(name).is_none())
        .cloned()
        .collect();
    stream::iter(names)
        .map(|name| {
            let path = media.join(&name);
            async move {
                read_duration_ms(&path)
                    .await
                    .map(|duration| (name, duration))
            }
        })
        .buffer_unordered(2)
        .filter_map(std::future::ready)
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeline_accounts_for_durations_and_breaks() {
        let start = 1_800_000_000_000i64;
        let plan = Plan {
            start_ms: Some(start),
            enabled: true,
            breaks_after: vec![900, 0],
            ..Plan::default()
        };
        let queue = vec!["a.webm".to_owned(), "b.mp4".to_owned()];
        let durations = HashMap::from([
            ("a.webm".to_owned(), 7_199_999),
            ("b.mp4".to_owned(), 5_400_000),
        ]);
        let entries = plan.timeline(&queue, &durations, None, false, 0.0);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["start_ms"], start);
        assert_eq!(entries[0]["duration_seconds"], 7_199);
        assert_eq!(entries[1]["kind"], "break");
        assert_eq!(entries[1]["start_ms"], start + 7_199_999);
        assert_eq!(entries[2]["start_ms"], start + 8_099_999);
    }
    #[test]
    fn intermission_keeps_both_adjacent_start_times_anchored() {
        let break_end = now_ms() + 200_000;
        let plan = Plan {
            enabled: true,
            started: true,
            break_until_ms: Some(break_end),
            pending_index: Some(1),
            breaks_after: vec![300, 0],
            ..Plan::default()
        };
        let queue = vec!["a.webm".to_owned(), "b.webm".to_owned()];
        let durations =
            HashMap::from([("a.webm".to_owned(), 90_000), ("b.webm".to_owned(), 60_000)]);
        let entries = plan.timeline(&queue, &durations, None, false, 0.0);
        assert_eq!(entries[0]["start_ms"], break_end - 390_000);
        assert_eq!(entries[1]["start_ms"], break_end - 300_000);
        assert_eq!(entries[2]["start_ms"], break_end);
    }
    #[test]
    fn normalization_keeps_breaks_aligned_to_queue() {
        let mut plan = Plan {
            breaks_after: vec![60, 120, 180],
            ..Plan::default()
        };
        plan.normalize(2);
        assert_eq!(plan.breaks_after, vec![60, 120]);
        plan.normalize(3);
        assert_eq!(plan.breaks_after, vec![60, 120, 0]);
    }
}
