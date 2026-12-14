use std::{collections::VecDeque, time::Duration};

use tokio::time::Instant;

const MAX_MARKERS: usize = 32;

pub(super) struct Marker {
    pub alias: u32,
    pub due: Instant,
    pub name: String,
}

pub(super) struct Playout {
    tail: Instant,
    markers: VecDeque<Marker>,
    next_alias: u32,
}

impl Playout {
    pub fn new(now: Instant) -> Self {
        Self {
            tail: now,
            markers: VecDeque::new(),
            next_alias: 1,
        }
    }

    pub fn audio(&mut self, now: Instant, bytes: usize) {
        self.tail = self.tail.max(now) + Duration::from_micros(bytes as u64 * 125);
    }

    pub fn checkpoint(&mut self, now: Instant, name: String) -> Option<(u32, Instant)> {
        if self.markers.len() == MAX_MARKERS {
            return None;
        }
        let alias = self.next_alias;
        self.next_alias += 1;
        let due = self.tail.max(now);
        self.markers.push_back(Marker { alias, due, name });
        Some((alias, due))
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.markers.front().map(|marker| marker.due)
    }

    pub fn ready(&mut self, now: Instant) -> Option<Marker> {
        self.next_due().filter(|&due| due <= now)?;
        self.markers.pop_front()
    }

    pub fn clear(&mut self, now: Instant) -> Vec<u32> {
        let mut cancelled = Vec::new();
        self.markers.retain(|marker| {
            if marker.due > now {
                cancelled.push(marker.alias);
                false
            } else {
                true
            }
        });
        self.tail = now;
        cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_bytes_set_playout_and_clear_spares_a_mature_marker() {
        let start = Instant::now();
        let mut playout = Playout::new(start);
        playout.audio(start, 160);
        let (a1, mature) = playout.checkpoint(start, "first".into()).unwrap();
        assert_eq!(mature, start + Duration::from_millis(20));
        playout.audio(start + Duration::from_millis(5), 80);
        let (a2, later) = playout.checkpoint(start, "second".into()).unwrap();
        assert_eq!(later, start + Duration::from_millis(30));
        assert!(playout.ready(mature - Duration::from_micros(1)).is_none());
        assert_eq!(playout.clear(mature), [a2]);
        assert_eq!(playout.ready(mature).unwrap().alias, a1);
        assert!(playout.ready(later).is_none());

        let resumed = start + Duration::from_millis(60);
        playout.audio(resumed, 160);
        let (_, due) = playout.checkpoint(resumed, "fresh".into()).unwrap();
        assert_eq!(due, resumed + Duration::from_millis(20));
    }

    #[test]
    fn queue_is_bounded_and_cancelled_slots_can_be_reused() {
        let start = Instant::now();
        let mut playout = Playout::new(start);
        playout.audio(start, 160);
        for alias in 1..=MAX_MARKERS {
            assert_eq!(
                playout.checkpoint(start, "marker".into()).unwrap().0 as usize,
                alias
            );
        }
        assert!(playout.checkpoint(start, "excess".into()).is_none());
        assert_eq!(playout.clear(start).len(), MAX_MARKERS);
        assert_eq!(
            playout.checkpoint(start, "new".into()).unwrap().0 as usize,
            MAX_MARKERS + 1
        );
    }
}
