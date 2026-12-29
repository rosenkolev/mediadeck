//! The HDMI-CEC messages on MQTT: other programs send commands (`cec::messages`) on a port's
//! `cmd` topic and get replies on `reply/<from>` ([ADR 0002](../../docs/adr/0002-tv-control-on-this-board-only.md)).

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Older versions kept a retained `info` of every port at `peerlink/<node>`; it is now cleared.
pub const DISCOVERY_ROOT: &str = "peerlink";

pub fn discovery_topic(node: &str) -> String {
    format!("{DISCOVERY_ROOT}/{node}")
}

/// Topic a gateway replies on for the sender `from`.
pub fn reply_topic(base: &str, from: &str) -> String {
    format!("{base}/reply/{from}")
}

/// Node names and senders: `[a-z0-9_-]{1,64}`, safe as one MQTT topic level.
pub fn valid_node(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

// ---------------------------------------------------------------- repeat filter

/// Drops a command delivered twice (MQTT QoS 1 may do that): remembers `(from, id)` for a
/// while, so `toggle` or `volume: "up"` never runs twice.
pub struct RepeatFilter {
    keep: Duration,
    seen: HashMap<(String, String), Instant>,
}

impl RepeatFilter {
    pub fn new(keep: Duration) -> RepeatFilter {
        RepeatFilter { keep, seen: HashMap::new() }
    }

    /// True the first time `(from, id)` is seen within the keep time.
    pub fn first(&mut self, from: &str, id: &str, now: Instant) -> bool {
        self.seen.retain(|_, at| now.duration_since(*at) < self.keep);
        let key = (from.to_string(), id.to_string());
        if self.seen.contains_key(&key) {
            return false;
        }
        self.seen.insert(key, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_filter_drops_second_delivery() {
        let mut f = RepeatFilter::new(Duration::from_secs(60));
        let t = Instant::now();
        assert!(f.first("ha", "1", t));
        assert!(!f.first("ha", "1", t + Duration::from_secs(5)));
        assert!(f.first("other", "1", t));
        assert!(f.first("ha", "1", t + Duration::from_secs(61)));
    }

    #[test]
    fn node_names() {
        assert!(valid_node("mediadeck_9a0c"));
        assert!(!valid_node("a/b"));
        assert!(!valid_node(""));
        assert!(!valid_node("Upper"));
    }
}
