//! Setup problems: the cause and the fix, shown on the web page, in the log and in Home Assistant.

use serde::Serialize;

const HELP: &str = "https://github.com/rosenkolev/mediadeck/blob/main/docs/troubleshooting.md";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Something does not work.
    Error,
    /// Works, but not as it should.
    Warning,
    /// Good to know.
    Info,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub id: String,
    pub level: Level,
    pub title: String,
    pub detail: String,
    /// Commands or settings that fix it, one per line.
    pub fix: Vec<String>,
    /// Link to the troubleshooting section.
    pub help: String,
}

impl Problem {
    pub fn new(id: &str, level: Level, title: impl Into<String>, detail: impl Into<String>) -> Problem {
        Problem {
            id: id.into(),
            level,
            title: title.into(),
            detail: detail.into(),
            fix: Vec::new(),
            help: String::new(),
        }
    }

    pub fn fix(mut self, lines: &[&str]) -> Problem {
        self.fix = lines.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn fix_owned(mut self, lines: Vec<String>) -> Problem {
        self.fix = lines;
        self
    }

    pub fn help(mut self, anchor: &str) -> Problem {
        self.help = format!("{HELP}#{anchor}");
        self
    }
}

/// A phone's audio goes to another program on the host. `id`: "other_sink" (found by the
/// checks) or "other_sink_stream" (seen when a phone connected).
pub fn other_sink(id: &str, device: &str, who: &str) -> Problem {
    Problem::new(
        id,
        Level::Error,
        "Another program takes the phone's audio",
        format!(
            "{device}: the sound goes to {who} on the host, not to this app. \
             Only one program can be the Bluetooth speaker."
        ),
    )
    .fix(&[
        "# bluez-alsa:",
        "sudo systemctl disable --now bluealsa bluealsa-aplay",
        "# PipeWire (desktop): keep headsets working, stop being a speaker:",
        "mkdir -p ~/.config/wireplumber/wireplumber.conf.d",
        "echo 'monitor.bluez.properties = { bluez5.roles = [ a2dp_source hfp_ag hsp_ag bap_source ] }' > ~/.config/wireplumber/wireplumber.conf.d/90-no-speaker.conf",
        "systemctl --user restart wireplumber",
        "# PulseAudio: stop its Bluetooth speaker until it restarts (headsets stop too):",
        "pactl unload-module module-bluetooth-discover",
        "# for good: put # before load-module module-bluetooth-discover in /etc/pulse/default.pa",
        "# or keep the host's Bluetooth as it is: plug in a second adapter (USB dongle) for MediaDeck",
        "# and choose it in Settings, Bluetooth adapter (BT_ADAPTER=hci1)",
    ])
    .help("another-program-takes-the-phones-audio")
}

/// The problems now, most severe first.
#[derive(Clone, Debug, Default)]
pub struct ProblemList {
    list: Vec<Problem>,
}

impl ProblemList {
    /// Add or update a problem. False: it was there already, unchanged.
    pub fn set(&mut self, p: Problem) -> bool {
        if self.list.contains(&p) {
            return false;
        }
        self.list.retain(|o| o.id != p.id);
        self.list.push(p);
        self.list.sort_by_key(|p| p.level);
        true
    }

    /// Remove the problems `keep` refuses, and return them.
    pub fn retain(&mut self, keep: impl Fn(&Problem) -> bool) -> Vec<Problem> {
        let (kept, removed) = std::mem::take(&mut self.list).into_iter().partition(|p| keep(p));
        self.list = kept;
        removed
    }

    pub fn all(&self) -> &[Problem] {
        &self.list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(id: &str, level: Level) -> Problem {
        Problem::new(id, level, id, "")
    }

    #[test]
    fn most_severe_first_and_each_once() {
        let mut list = ProblemList::default();
        assert!(list.set(problem("a", Level::Info)));
        assert!(list.set(problem("b", Level::Error)));
        assert!(!list.set(problem("b", Level::Error)));
        assert!(list.set(problem("a", Level::Warning)));
        let ids: Vec<_> = list.all().iter().map(|p| (p.id.as_str(), p.level)).collect();
        assert_eq!(ids, [("b", Level::Error), ("a", Level::Warning)]);
    }

    #[test]
    fn retain_returns_what_was_solved() {
        let mut list = ProblemList::default();
        list.set(problem("a", Level::Info));
        list.set(problem("b", Level::Info));
        let solved = list.retain(|p| p.id != "a");
        assert_eq!((solved.len(), list.all().len()), (1, 1));
    }
}
