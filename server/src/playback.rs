use crate::chat::MovieChat;
use crate::schedule::{Plan, PlannedNight, now_ms};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SavedPlayback {
    pub queue: Vec<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub durations_ms: HashMap<String, u64>,
    pub current: Option<String>,
    pub current_index: Option<usize>,
    pub plan: Option<Plan>,
    pub clock: Option<PlaybackClock>,
    pub movie_chat: Option<MovieChat>,
    pub nights: Vec<PlannedNight>,
}

#[derive(Serialize, Deserialize)]
pub struct PlaybackClock {
    pub playing: bool,
    pub stopped: bool,
    position: f64,
    recorded_at_ms: i64,
}

impl PlaybackClock {
    pub fn restored_position(&self, now: i64) -> f64 {
        let elapsed = if self.playing {
            now.saturating_sub(self.recorded_at_ms).max(0) as f64 / 1000.0
        } else {
            0.0
        };
        self.position.max(0.0) + elapsed
    }
}

impl SavedPlayback {
    pub fn load(root: &Path) -> io::Result<Self> {
        match fs::read(root.join("config/playlist.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone)]
pub struct Playback {
    pub playing: bool,
    pub stopped: bool,
    pub position: f64,
    pub changed: Instant,
    pub queue: Vec<String>,
    pub plan: Plan,
    pub nights: Vec<PlannedNight>,
    pub durations_ms: HashMap<String, u64>,
    pub position_revision: u64,
    pub media_id: u64,
    pub current_index: Option<usize>,
    pub movie_chat: MovieChat,
}

impl Playback {
    pub fn current(&self) -> Option<&String> {
        self.current_index.and_then(|index| self.queue.get(index))
    }

    pub fn position_now(&self) -> f64 {
        self.position_at(Instant::now())
    }

    pub fn position_at(&self, now: Instant) -> f64 {
        self.position
            + if self.playing {
                now.saturating_duration_since(self.changed).as_secs_f64()
            } else {
                0.0
            }
    }

    pub fn update_movie_chat(&mut self, previous_media_id: u64, root: &Path) -> io::Result<bool> {
        let file = self
            .current_index
            .and_then(|i| self.queue.get(i))
            .map(String::as_str);
        let same_screening = self.media_id == previous_media_id
            && !self.stopped
            && file.is_some()
            && file == self.movie_chat.active_file();
        self.movie_chat
            .transition(root, same_screening, file.filter(|_| self.playing))
    }

    pub fn persist(&self, root: &Path) -> io::Result<()> {
        let saved = SavedPlayback {
            queue: self.queue.clone(),
            durations_ms: self.durations_ms.clone(),
            current: self.current().cloned(),
            current_index: self.current_index,
            movie_chat: Some(self.movie_chat.clone()),
            plan: Some(self.plan.clone()),
            nights: self.nights.clone(),
            clock: Some(PlaybackClock {
                playing: self.playing,
                stopped: self.stopped,
                position: self.position_now(),
                recorded_at_ms: now_ms(),
            }),
        };
        let bytes = serde_json::to_vec_pretty(&saved).map_err(io::Error::other)?;
        let temp = root.join("config/playlist.json.tmp");
        let mut file = File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, root.join("config/playlist.json"))
    }

    pub fn append(&mut self, name: String, duration_ms: Option<u64>) {
        if let Some(ms) = duration_ms {
            self.durations_ms.insert(name.clone(), ms);
        }
        self.queue.push(name);
        self.plan.breaks_after.push(0);
        if self.queue.len() == 1 {
            self.current_index = Some(0);
            self.reset_media_clock(0.0);
            self.playing = false;
        }
    }

    pub fn remove(&mut self, index: usize) {
        let removed = self.queue.remove(index);
        self.plan.breaks_after.remove(index);
        if self.current_index == Some(index) {
            self.current_index = self.queue.iter().position(|name| name == &removed);
            if self.current_index.is_none() {
                self.playing = false;
                self.stopped = true;
                self.reset_media_clock(0.0);
                if self.plan.pending_index.is_none() && !self.queue.is_empty() {
                    self.current_index = Some(index.min(self.queue.len() - 1));
                    if self.plan.started && index == self.queue.len() {
                        self.cancel_schedule();
                    }
                }
                self.plan.record(false, 0.0);
            }
        } else {
            self.current_index = self
                .current_index
                .map(|active| active - usize::from(active > index));
        }
        if let Some(pending) = self.plan.pending_index {
            let successor = pending - usize::from(pending > index);
            if successor < self.queue.len() {
                self.plan.pending_index = Some(successor);
            } else {
                self.cancel_schedule();
            }
        }
        self.plan.normalize(self.queue.len());
    }

    pub fn move_entry(&mut self, from: usize, to: usize) {
        let file = self.queue.remove(from);
        self.queue.insert(to, file);
        let pause = self.plan.breaks_after.remove(from);
        self.plan.breaks_after.insert(to, pause);
        let remap = |index| {
            if index == from {
                to
            } else if from < index && index <= to {
                index - 1
            } else if to <= index && index < from {
                index + 1
            } else {
                index
            }
        };
        self.current_index = self.current_index.map(remap);
        self.plan.pending_index = self.plan.pending_index.map(remap);
    }

    pub fn select(&mut self, index: usize) {
        self.start(index, 0.0);
    }

    fn start(&mut self, index: usize, position: f64) {
        self.current_index = Some(index);
        self.reset_media_clock(position);
        self.playing = true;
        self.stopped = false;
        if self.plan.enabled && self.plan.started {
            self.plan.break_until_ms = None;
            self.plan.pending_index = None;
            self.plan.record(true, position);
        }
    }

    pub fn cancel_schedule(&mut self) {
        self.plan.enabled = false;
        self.plan.started = false;
        self.plan.break_until_ms = None;
        self.plan.pending_index = None;
    }

    pub fn arm(&mut self, start_ms: i64, durations_ms: HashMap<String, u64>) {
        self.durations_ms = durations_ms;
        self.plan = Plan {
            enabled: true,
            start_ms: Some(start_ms),
            paused: true,
            night_name: self.plan.night_name.clone(),
            breaks_after: self.plan.breaks_after.clone(),
            ..Plan::default()
        };
        self.current_index = Some(0);
        self.playing = false;
        self.stopped = false;
        self.reset_media_clock(0.0);
    }

    pub fn reset_media_clock(&mut self, position: f64) {
        self.anchor(position);
        self.position_revision += 1;
        self.media_id += 1;
    }

    fn anchor(&mut self, position: f64) {
        self.position = position;
        self.changed = Instant::now();
    }

    fn duration(&self) -> Option<f64> {
        self.current()
            .and_then(|name| self.durations_ms.get(name))
            .map(|&ms| ms as f64 / 1000.0)
    }

    pub fn control(&mut self, action: &str, target: Option<f64>) -> bool {
        if let Some(index) = self.plan.pending_index {
            match action {
                "play" | "toggle" => self.select(index),
                "stop" => self.cancel_schedule(),
                _ => return false,
            }
            return true;
        }
        let Some(index) = self.current_index else {
            return false;
        };
        let position = self.position_now();
        let duration = self.duration();
        match action {
            "seek" => {
                let Some(target) = target.filter(|target| (0.0..=864000.0).contains(target)) else {
                    return false;
                };
                self.anchor(target.min(duration.unwrap_or(target)));
            }
            "stop" => {
                self.anchor(position);
                self.playing = false;
                self.stopped = true;
                if self.plan.started {
                    self.cancel_schedule();
                }
            }
            "play" | "pause" | "toggle" => {
                let playing = action == "play" || (action == "toggle" && !self.playing);
                if playing && duration.is_some_and(|end| position >= end) {
                    self.select(index);
                    return true;
                }
                self.anchor(position);
                self.playing = playing;
                self.stopped = false;
            }
            _ => return false,
        }
        self.position_revision += 1;
        self.plan.record(self.playing, self.position);
        true
    }

    // Browsers can report the end of files whose duration MediaInfo couldn't read.
    pub fn finish_unmeasured(&mut self, duration: f64) -> bool {
        if !self.playing
            || self.duration().is_some()
            || !(0.0..=172800.0).contains(&duration)
            || duration <= 0.0
            || self.position_now() < duration - 0.25
        {
            return false;
        }
        let Some(file) = self.current().cloned() else {
            return false;
        };
        let millis = (duration * 1000.0).round().max(1.0) as u64;
        self.durations_ms.insert(file, millis);
        let end = millis as f64 / 1000.0;
        self.finish(self.position_now() - end, now_ms());
        true
    }

    fn next_night(&self) -> Option<(usize, i64)> {
        if (self.playing && !self.plan.preview) || (self.plan.enabled && self.plan.started) {
            return None;
        }
        self.nights
            .iter()
            .enumerate()
            .filter(|(_, night)| !night.queue.is_empty())
            .filter_map(|(index, night)| Some((index, night.start_ms?)))
            .filter(|&(_, start)| {
                !self.plan.enabled || self.plan.start_ms.is_none_or(|armed| start < armed)
            })
            .min_by_key(|&(_, start)| start)
    }

    pub fn has_active_night(&self) -> bool {
        !self.queue.is_empty()
            && !self.plan.preview
            && (self.playing || self.plan.enabled || (!self.stopped && self.position_now() > 0.0))
    }

    pub fn preview_movie(&mut self, movie: String, duration: Option<u64>) {
        self.plan = Plan {
            preview: true,
            breaks_after: vec![0],
            ..Plan::default()
        };
        self.queue = vec![movie.clone()];
        self.durations_ms = duration
            .map(|duration| (movie, duration))
            .into_iter()
            .collect();
        self.start(0, 0.0);
    }

    pub fn migrate_legacy_lineup(&mut self) -> bool {
        if self.current_index.is_none()
            || self.plan.night_id.is_some()
            || self.plan.preview
            || self.playing
            || self.plan.started
            || self.movie_chat.active_file().is_some()
            || (!self.stopped && self.position > 0.0)
        {
            return false;
        }
        self.save_pending_lineup();
        self.plan = Plan::default();
        self.current_index = None;
        self.position = 0.0;
        true
    }

    pub fn clear_saved_finished_movie(&mut self) -> bool {
        let at_end = self.stopped && self.duration().is_some_and(|end| self.position >= end);
        let in_break = self.plan.break_until_ms.is_some();
        if self.current_index.is_none() || self.playing || !(at_end || in_break) {
            return false;
        }
        self.clear_selection();
        true
    }

    fn save_pending_lineup(&mut self) {
        let start_ms = self.plan.start_ms.filter(|_| self.plan.enabled);
        let id = self
            .plan
            .night_id
            .clone()
            .unwrap_or_else(|| format!("legacy-{}", start_ms.unwrap_or_else(now_ms)));
        self.nights.push(PlannedNight {
            id,
            name: self.plan.night_name.clone(),
            invite_token: self.plan.invite_token.take(),
            start_ms,
            queue: std::mem::take(&mut self.queue),
            breaks_after: std::mem::take(&mut self.plan.breaks_after),
            durations_ms: std::mem::take(&mut self.durations_ms),
        });
        self.nights
            .sort_by_key(|night| (night.start_ms.is_none(), night.start_ms));
    }

    pub fn start_night(&mut self, index: usize, start_ms: i64) {
        let night = self.nights.remove(index);
        if self.plan.enabled && !self.queue.is_empty() {
            self.save_pending_lineup();
        }
        self.queue = night.queue;
        self.plan.breaks_after = night.breaks_after;
        self.arm(start_ms, night.durations_ms);
        self.plan.night_id = Some(night.id);
        self.plan.night_name = night.name;
        self.plan.invite_token = night.invite_token;
        self.plan.started = true;
        self.start(0, 0.0);
    }

    pub fn next_transition_in(&self) -> Option<Duration> {
        let armed = self
            .plan
            .start_ms
            .filter(|_| self.plan.enabled && !self.plan.started);
        let wall_time = [
            self.next_night().map(|(_, start)| start),
            armed,
            self.plan.break_until_ms,
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|deadline| {
            // Recheck calendar deadlines if the system clock changes while waiting.
            Duration::from_millis(deadline.saturating_sub(now_ms()).clamp(0, 1000) as u64)
        });
        let movie_end = self
            .duration()
            .filter(|_| self.playing && self.plan.break_until_ms.is_none())
            .map(|end| Duration::from_secs_f64((end - self.position_now()).max(0.0)));
        wall_time.into_iter().chain(movie_end).min()
    }

    #[cfg(test)]
    pub fn transition_due(&self) -> bool {
        self.next_transition_in() == Some(Duration::ZERO)
    }

    pub fn advance(&mut self) -> bool {
        let now = now_ms();
        if let Some((index, start)) = self.next_night().filter(|&(_, start)| start <= now) {
            self.start_night(index, start);
        } else if self.armed_start_due(now) {
            let late_ms = now.saturating_sub(self.plan.start_ms.unwrap_or(now)).max(0);
            self.plan.started = true;
            self.start(0, late_ms as f64 / 1000.0);
        } else if let Some(until) = self.plan.break_until_ms.filter(|&end| end <= now) {
            if let Some(index) = self.plan.pending_index {
                self.start(index, now.saturating_sub(until).max(0) as f64 / 1000.0);
            } else {
                self.cancel_schedule();
            }
        } else if let Some(end) = self
            .duration()
            .filter(|&end| self.playing && self.position_now() >= end)
        {
            self.finish(self.position_now() - end, now);
        } else {
            return false;
        }
        true
    }

    fn armed_start_due(&self, now: i64) -> bool {
        self.plan.enabled
            && !self.plan.started
            && self.plan.start_ms.is_some_and(|start| now >= start)
    }

    fn finish(&mut self, overrun: f64, now: i64) {
        if self.plan.enabled
            && self.plan.started
            && let Some(index) = self.current_index
            && index + 1 < self.queue.len()
        {
            let pause = self.plan.breaks_after[index] as f64;
            if overrun >= pause || pause == 0.0 {
                self.start(index + 1, (overrun - pause).max(0.0));
                return;
            }
            self.plan.break_until_ms =
                Some(now.saturating_add(((pause - overrun) * 1000.0) as i64));
            self.plan.pending_index = Some(index + 1);
        } else if self.plan.started {
            self.cancel_schedule();
        }
        self.clear_selection();
    }

    fn clear_selection(&mut self) {
        self.current_index = None;
        self.playing = false;
        self.stopped = true;
        self.reset_media_clock(0.0);
        self.plan.record(false, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room_playback() -> Playback {
        Playback {
            playing: true,
            stopped: false,
            position: 0.0,
            changed: Instant::now(),
            nights: Vec::new(),
            queue: vec!["repeat.mp4".into(), "repeat.mp4".into(), "final.mp4".into()],
            plan: Plan {
                enabled: true,
                started: true,
                breaks_after: vec![10, 20, 30],
                ..Plan::default()
            },
            durations_ms: HashMap::new(),
            position_revision: 0,
            media_id: 0,
            current_index: Some(1),
            movie_chat: MovieChat::default(),
        }
    }

    #[test]
    fn migration_keeps_the_original_lineup_and_scheduled_start() {
        let mut playback = room_playback();
        let start = now_ms() + 90_000;
        playback.arm(start, HashMap::from([("repeat.mp4".into(), 60_000)]));
        playback.plan.night_name = "Friday".into();
        assert!(playback.migrate_legacy_lineup());
        assert!(!playback.migrate_legacy_lineup());
        assert!(playback.queue.is_empty());
        assert!(!playback.plan.enabled);
        let night = &playback.nights[0];
        assert_eq!(night.start_ms, Some(start));
        assert_eq!(night.name, "Friday");
        assert_eq!(night.queue, ["repeat.mp4", "repeat.mp4", "final.mp4"]);
        assert_eq!(night.breaks_after, [10, 20, 30]);
        assert_eq!(night.durations_ms["repeat.mp4"], 60_000);
    }

    #[test]
    fn appending_a_movie_preserves_an_explicit_break_and_its_start_time() {
        let mut playback = room_playback();
        let start = now_ms() + 3_600_000;
        let durations =
            HashMap::from([("repeat.mp4".into(), 60_000), ("final.mp4".into(), 90_000)]);
        playback.arm(start, durations);
        playback.plan.breaks_after = vec![300, 120, 900];
        playback.append("new.mp4".into(), Some(60_000));
        assert_eq!(playback.plan.breaks_after, vec![300, 120, 900, 0]);
        assert_eq!(playback.plan.start_ms, Some(start));
        let timeline =
            playback
                .plan
                .timeline(&playback.queue, &playback.durations_ms, None, false, 0.0);
        assert_eq!(timeline.last().unwrap()["start_ms"], start + 1_530_000);
    }

    #[test]
    fn movie_nights_run_in_order_without_interrupting_a_running_night() {
        let mut playback = room_playback();
        playback.cancel_schedule();
        playback.playing = false;
        let now = now_ms();
        let make_night = |id: &str, file: &str, start_ms| PlannedNight {
            invite_token: None,
            id: id.into(),
            name: id.into(),
            start_ms: Some(start_ms),
            queue: vec![file.into()],
            breaks_after: vec![0],
            durations_ms: HashMap::from([(file.into(), 60_000)]),
        };
        playback.nights = vec![
            make_night("first", "a.mp4", now - 200),
            make_night("second", "b.mp4", now - 100),
        ];
        playback.arm(now + 100_000, playback.durations_ms.clone());

        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current().map(String::as_str), Some("a.mp4"));
        assert_eq!(playback.nights.len(), 2);
        assert_eq!(playback.nights[1].start_ms, Some(now + 100_000));
        assert!(!playback.transition_due());

        playback.finish(0.0, now);
        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current().map(String::as_str), Some("b.mp4"));
        assert_eq!(playback.nights.len(), 1);
        assert!(!playback.transition_due());
    }

    #[test]
    fn a_preview_keeps_the_lineup_and_yields_to_its_scheduled_start() {
        let mut playback = room_playback();
        let start = now_ms() + 60_000;
        playback.nights.push(PlannedNight {
            invite_token: None,
            id: "friday".into(),
            name: "Friday".into(),
            start_ms: Some(start),
            queue: vec!["first.mp4".into(), "second.mp4".into()],
            breaks_after: vec![900, 0],
            durations_ms: HashMap::new(),
        });
        playback.preview_movie("second.mp4".into(), Some(60_000));
        assert!(!playback.has_active_night());
        assert_eq!(playback.current().unwrap(), "second.mp4");
        assert_eq!(playback.nights[0].start_ms, Some(start));
        assert_eq!(playback.nights[0].breaks_after, [900, 0]);
        assert!(playback.control("stop", None));
        assert!(!playback.migrate_legacy_lineup());
        playback.preview_movie("second.mp4".into(), Some(60_000));
        playback.nights[0].start_ms = Some(now_ms() - 1);
        playback.advance();
        assert_eq!(playback.current().unwrap(), "first.mp4");
        assert!(playback.has_active_night());
        assert_eq!(playback.plan.night_name, "Friday");
    }

    #[test]
    fn early_playback_does_not_consume_the_scheduled_start() {
        let mut playback = room_playback();
        let start = now_ms() + 3_600_000;
        playback.arm(start, HashMap::from([("final.mp4".into(), 10_000)]));
        playback.select(2);
        assert!(playback.playing);
        assert!(!playback.plan.started);
        assert!(playback.control("stop", None));
        assert!(playback.plan.enabled);
        assert_eq!(playback.plan.start_ms, Some(start));

        playback.select(2);
        playback.changed -= std::time::Duration::from_secs(11);
        assert!(playback.transition_due());
        playback.advance();
        assert!(!playback.playing);
        assert_eq!(playback.current(), None);
        assert!(playback.plan.enabled);
        assert!(!playback.plan.started);
        assert_eq!(playback.plan.start_ms, Some(start));

        playback.plan.start_ms = Some(now_ms() - 1);
        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current_index, Some(0));
        assert!(playback.plan.started && playback.playing);
    }

    #[test]
    fn seek_keeps_the_media_identity_until_the_movie_finishes() {
        let mut playback = room_playback();
        playback.cancel_schedule();
        playback.durations_ms.insert("repeat.mp4".into(), 2_350);

        assert!(playback.control("seek", Some(2.2)));
        assert_eq!(playback.media_id, 0);
        assert_eq!(playback.position_revision, 1);
        assert!(!playback.transition_due());

        playback.changed -= std::time::Duration::from_millis(200);
        assert!(playback.transition_due());
        playback.advance();
        assert!(!playback.playing);
        assert_eq!(playback.current_index, None);
        assert_eq!(playback.position, 0.0);
        assert_eq!(playback.position_revision, 2);
        assert_eq!(playback.media_id, 1);
        assert!(!playback.control("play", None));
        playback.append("another.mp4".into(), Some(5_000));
        assert_eq!(playback.current_index, None);
    }

    #[test]
    fn scheduled_start_and_rollover_carry_forward_timer_delay() {
        let mut playback = room_playback();
        let durations =
            HashMap::from([("repeat.mp4".into(), 10_000), ("final.mp4".into(), 20_000)]);
        playback.plan.breaks_after[0] = 0;
        playback.arm(now_ms() - 500, durations);
        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current_index, Some(0));
        assert!(playback.position >= 0.5);

        playback.position = 10.25;
        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current_index, Some(1));
        assert!(playback.position >= 0.25);
        assert!(playback.playing);
    }

    #[test]
    fn duplicate_entries_keep_their_identity_when_moved_and_saved() {
        let mut playback = room_playback();
        playback.move_entry(0, 2);
        assert_eq!(playback.current_index, Some(0));
        assert_eq!(playback.plan.breaks_after, vec![20, 30, 10]);
        playback.move_entry(0, 2);
        assert_eq!(playback.current_index, Some(2));
        assert_eq!(playback.plan.breaks_after, vec![30, 10, 20]);

        let root = crate::tests::scratch("duplicate-entry");
        playback.persist(&root).unwrap();
        let saved = SavedPlayback::load(&root).unwrap();
        assert_eq!(saved.current_index, Some(2));
        assert_eq!(saved.plan.unwrap().breaks_after, vec![30, 10, 20]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_clock_preserves_pause_and_resume_position() {
        let root = crate::tests::scratch("playback-clock");
        let mut playback = room_playback();
        playback.position = 25.0;
        playback.playing = false;
        playback.stopped = true;
        playback.persist(&root).unwrap();
        let paused = SavedPlayback::load(&root).unwrap().clock.unwrap();
        assert!(paused.stopped);
        assert_eq!(
            paused.restored_position(paused.recorded_at_ms + 4_000),
            25.0
        );

        playback.playing = true;
        playback.stopped = false;
        playback.changed = Instant::now();
        playback.persist(&root).unwrap();
        let playing = SavedPlayback::load(&root).unwrap().clock.unwrap();
        let restored = playing.restored_position(playing.recorded_at_ms + 4_000);
        assert!(playing.playing);
        assert!((29.0..30.0).contains(&restored));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn browser_measured_movie_clears_its_selection_and_saves_its_duration() {
        let root = crate::tests::scratch("browser-duration");
        let mut playback = room_playback();
        playback.cancel_schedule();
        playback.position = 10.0;
        assert!(playback.finish_unmeasured(10.0008));
        assert_eq!(playback.position, 0.0);
        assert_eq!(playback.current(), None);
        playback.persist(&root).unwrap();
        let saved = SavedPlayback::load(&root).unwrap();
        assert_eq!(saved.durations_ms["repeat.mp4"], 10_001);
        assert_eq!(saved.current_index, None);
        assert_eq!(saved.current, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restored_selection_is_cleared_only_for_a_finished_movie() {
        let mut playback = room_playback();
        playback.cancel_schedule();
        playback.playing = false;
        playback.durations_ms.insert("repeat.mp4".into(), 60_000);
        playback.position = 60.0;
        assert!(!playback.clear_saved_finished_movie());

        playback.stopped = true;
        playback.position = 55.0;
        assert!(!playback.clear_saved_finished_movie());

        playback.position = 60.0;
        assert!(playback.clear_saved_finished_movie());
        assert_eq!(playback.current(), None);
        assert_eq!(playback.position, 0.0);
        assert!(!playback.migrate_legacy_lineup());
        assert!(playback.nights.is_empty());
    }

    #[test]
    fn removing_the_current_movie_leaves_the_next_entry_playable() {
        let mut playback = room_playback();
        playback.queue[1] = "only-copy.webm".into();
        playback.remove(1);
        assert_eq!(playback.current().unwrap(), "final.mp4");
        assert!(playback.stopped && !playback.playing);
        assert!(playback.control("play", None));
        assert!(playback.playing && playback.plan.started);
    }

    #[test]
    fn idle_room_waits_for_a_change_and_seeking_updates_the_end_deadline() {
        let mut playback = room_playback();
        playback.cancel_schedule();
        playback.playing = false;
        playback.durations_ms.insert("repeat.mp4".into(), 60_000);
        assert_eq!(playback.next_transition_in(), None);
        playback.control("play", None);
        assert!(playback.next_transition_in().unwrap() > Duration::from_secs(59));
        playback.control("seek", Some(59.5));
        assert!(playback.next_transition_in().unwrap() <= Duration::from_millis(500));
        playback.control("pause", None);
        assert_eq!(playback.next_transition_in(), None);
    }

    #[test]
    fn pending_entry_tracks_moves_and_deletions_before_it() {
        let mut playback = room_playback();
        playback.playing = false;
        playback.plan.pending_index = Some(2);
        playback.plan.break_until_ms = Some(now_ms().saturating_sub(1));
        playback.move_entry(2, 1);
        assert_eq!(playback.plan.pending_index, Some(1));
        playback.remove(0);
        assert_eq!(playback.plan.pending_index, Some(0));
        assert!(playback.transition_due());
        playback.advance();
        assert_eq!(playback.current().unwrap(), "final.mp4");
        assert!(playback.playing);
    }

    #[test]
    fn removing_the_final_pending_entry_ends_the_intermission() {
        let mut playback = room_playback();
        playback.plan.pending_index = Some(2);
        playback.plan.break_until_ms = Some(now_ms());
        playback.playing = false;
        playback.remove(2);
        assert!(!playback.plan.enabled);
        assert_eq!(playback.plan.break_until_ms, None);
        assert_eq!(playback.plan.pending_index, None);
        assert!(!playback.transition_due());
    }
}
