// Server timestamps and browser Performance.now() are milliseconds on independent clocks.
#[derive(Default)]
pub struct Clock {
    samples: Vec<Sample>,
}

struct Sample {
    received: f64,
    round_trip: f64,
    offset: f64,
}

impl Clock {
    pub fn observe(&mut self, sent: f64, server: f64, received: f64) {
        let round_trip = received - sent;
        if !(0.0..=2000.0).contains(&round_trip) || !server.is_finite() {
            return;
        }
        let offset = server - (sent + round_trip / 2.0);
        // A suspended browser's timer can stop while the server clock keeps running.
        if self.samples.last().is_some_and(|last| {
            (last.offset - offset).abs() > (last.round_trip + round_trip) / 2.0 + 100.0
        }) {
            self.samples.clear();
        }
        self.samples
            .retain(|sample| received - sample.received < 12_000.0);
        if self.samples.len() >= 8 {
            self.samples.remove(0);
        }
        self.samples.push(Sample {
            received,
            round_trip,
            offset,
        });
    }

    pub fn elapsed(&self, server_time: Option<f64>, received: f64, now: f64) -> f64 {
        let offset = self
            .samples
            .iter()
            .min_by(|a, b| a.round_trip.total_cmp(&b.round_trip))
            .map(|sample| sample.offset);
        let elapsed = match (server_time, offset) {
            (Some(server_time), Some(offset)) => now + offset - server_time,
            _ => now - received,
        };
        elapsed.max(0.0) / 1000.0
    }
}

pub fn should_seek(drift: f64, playing: bool, explicit: bool) -> bool {
    let threshold = if explicit {
        0.015
    } else if playing {
        0.60
    } else {
        // Browser privacy settings can round the reported position.
        0.12
    };
    drift.abs() > threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_playback_from_the_best_recent_clock_sample() {
        let mut clock = Clock::default();
        clock.observe(1000.0, 5060.0, 1120.0);
        clock.observe(2000.0, 6300.0, 2400.0); // A delayed sample must not shift the clock.
        assert_eq!(clock.elapsed(Some(6500.0), 2650.0, 3000.0), 0.5);
        assert_eq!(clock.elapsed(Some(6500.0), 2650.0, 17_000.0), 14.5);
        assert_eq!(Clock::default().elapsed(Some(6500.0), 2650.0, 3000.0), 0.35);
    }

    #[test]
    fn recalibrates_if_the_browser_clock_stops_during_suspend() {
        let mut clock = Clock::default();
        clock.observe(1000.0, 5010.0, 1020.0);
        clock.observe(2000.0, 16_050.0, 2100.0);
        assert_eq!(clock.elapsed(Some(16_050.0), 2100.0, 2150.0), 0.1);
    }

    #[test]
    fn explicit_seeks_snap_and_large_playing_drift_catches_up() {
        assert!(should_seek(0.12, true, true));
        assert!(should_seek(-0.18, false, false));
        assert!(!should_seek(0.06, false, false));
        assert!(should_seek(0.80, true, false));
        assert!(should_seek(-0.80, true, false));
    }

    #[test]
    fn normal_clock_jitter_does_not_trigger_a_seek() {
        for drift in [-0.15, 0.08, -0.04, 0.18, 0.12, -0.20, 0.26] {
            assert!(!should_seek(drift, true, false));
        }
    }
}
