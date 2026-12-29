//! Triggers and Rules (ADR 0004): things that happen, and the Activities they start or end.
//! "A phone starts playing → start Music", "playback stops for 5 minutes → end Music".

use serde::{Deserialize, Serialize};

/// What happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// A player starts playing.
    #[default]
    Playing,
    /// A player stops playing.
    Stopped,
    PhoneConnected,
    PhoneDisconnected,
    /// A key on the TV remote (HDMI-CEC).
    RemoteKey,
}

impl Event {
    /// The event that undoes this one: it cancels a Rule of this one that still waits.
    pub fn opposite(self) -> Option<Event> {
        match self {
            Event::Playing => Some(Event::Stopped),
            Event::Stopped => Some(Event::Playing),
            Event::PhoneConnected => Some(Event::PhoneDisconnected),
            Event::PhoneDisconnected => Some(Event::PhoneConnected),
            Event::RemoteKey => None,
        }
    }
}

/// A Trigger: something that happened, with its origin (who did it), so a Session can tell
/// its own changes from someone else's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Trigger {
    pub event: Event,
    /// The player it happened on; "" when it is not about a player.
    pub player: String,
    /// "bluetooth" or "network" for playback.
    pub source: String,
    /// The key, for a remote key.
    pub key: String,
    /// Who did it: "bluetooth", "dlna", "cec:<port>".
    pub origin: String,
}

/// What a Rule does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Then {
    #[default]
    Start,
    End,
}

/// When `when` happens (on `player`, from `source`, with `key`; "" matches any), start or end
/// `activity`, after `after_secs` if the opposite event does not come first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub when: Event,
    pub player: String,
    pub source: String,
    pub key: String,
    pub then: Then,
    pub activity: String,
    pub after_secs: u32,
}

pub const MAX_RULES: usize = 50;
const MAX_DELAY_SECS: u32 = 24 * 3600;
const SOURCES: [&str; 4] = ["", "bluetooth", "network", "video"];

impl Rule {
    pub fn matches(&self, t: &Trigger) -> bool {
        let any_or = |want: &str, got: &str| want.is_empty() || want == got;
        self.when == t.event
            && any_or(&self.player, &t.player)
            && any_or(&self.source, &t.source)
            && any_or(&self.key, &t.key)
    }
}

/// Keep the Rules that can work: a known Activity, a known source, a key only for remote keys.
/// Returns how many were dropped.
pub fn sanitize(rules: &mut Vec<Rule>, known_activity: impl Fn(&str) -> bool) -> usize {
    let before = rules.len();
    rules.retain(|r| {
        known_activity(&r.activity)
            && SOURCES.contains(&r.source.as_str())
            && (r.when == Event::RemoteKey) == !r.key.is_empty()
            && r.key.len() <= 32
            && r.player.len() <= 64
    });
    rules.truncate(MAX_RULES);
    for r in rules.iter_mut() {
        r.after_secs = r.after_secs.min(MAX_DELAY_SECS);
    }
    before - rules.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(event: Event, player: &str, source: &str) -> Trigger {
        Trigger { event, player: player.into(), source: source.into(), ..Default::default() }
    }

    #[test]
    fn an_empty_field_matches_anything() {
        let rule = Rule { when: Event::Playing, activity: "music".into(), ..Default::default() };
        assert!(rule.matches(&trigger(Event::Playing, "kitchen", "bluetooth")));
        assert!(!rule.matches(&trigger(Event::Stopped, "kitchen", "bluetooth")));
        let phones_only = Rule { source: "bluetooth".into(), ..rule.clone() };
        assert!(!phones_only.matches(&trigger(Event::Playing, "kitchen", "network")));
        let kitchen = Rule { player: "kitchen".into(), ..rule };
        assert!(!kitchen.matches(&trigger(Event::Playing, "living", "bluetooth")));
    }

    #[test]
    fn a_remote_key_rule_names_its_key() {
        let rule = Rule { when: Event::RemoteKey, key: "red".into(), activity: "music".into(), ..Default::default() };
        let t = Trigger { event: Event::RemoteKey, key: "red".into(), ..Default::default() };
        assert!(rule.matches(&t));
        assert!(!rule.matches(&Trigger { key: "green".into(), ..t }));
    }

    #[test]
    fn rules_that_cannot_work_are_dropped() {
        let ok = Rule { activity: "music".into(), after_secs: 999_999, ..Default::default() };
        let mut rules = vec![
            ok.clone(),
            Rule { activity: "party".into(), ..Default::default() },
            Rule { source: "radio".into(), ..ok.clone() },
            Rule { when: Event::RemoteKey, ..ok.clone() },
            Rule { key: "red".into(), ..ok.clone() },
        ];
        assert_eq!(sanitize(&mut rules, |a| a == "music"), 4);
        assert_eq!(rules[0].after_secs, MAX_DELAY_SECS);
    }

    #[test]
    fn opposite_events_cancel_each_other() {
        assert_eq!(Event::Stopped.opposite(), Some(Event::Playing));
        assert_eq!(Event::RemoteKey.opposite(), None);
    }
}
