//! Activities, Devices and Connections (ADR 0004): named target states of the home theater,
//! the Devices they set, and how the Devices are cabled.
//!
//! An Activity runs as a Session of its own: starting one changes what it names and saves what
//! was there; ending it puts that back, except what another Session holds or someone else has
//! taken over since. Switching starts the new Activity first and then ends the old one, so a
//! field both name is never put back in between.

use serde::{Deserialize, Serialize};

/// Where a Device's state comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSource {
    /// The Device tells it (HDMI-CEC, IP).
    Reported,
    /// MediaDeck remembers what it last sent (infrared, radio).
    Assumed,
}

/// The kinds of Device an Activity sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Tv,
    /// A receiver or sound bar.
    AudioSystem,
    /// A player, recorder or tuner: an Android box, a satellite receiver.
    Source,
    /// This board, on one of its HDMI ports.
    Board,
}

/// A Device a Device control serves. `port` is the Device control's own id (an HDMI port);
/// `id` stays the same for as long as the Device is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Device {
    pub port: String,
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    /// On (true) or in standby (false); None when not known.
    pub power: Option<bool>,
    pub state: StateSource,
    /// The HDMI physical address, 0x1200 for 1.2.0.0.
    #[serde(skip)]
    pub address: Option<u16>,
}

impl Device {
    /// "port/id": unique across Device controls.
    pub fn key(&self) -> String {
        format!("{}/{}", self.port, self.id)
    }
}

/// A field of a Device an Activity sets, in the order fields are set: power first, because
/// Devices ignore most commands in standby.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Power,
    /// Which Device the TV shows (set on the HDMI bus).
    Source,
    /// The receiver plays the board's sound, without the TV.
    SystemAudio,
}

/// One field of one Device, as an Activity wants it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub port: String,
    /// The Device's id; "bus" for fields of the whole HDMI bus (the source).
    pub device: String,
    pub field: Field,
    pub value: String,
}

/// A named target state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub id: String,
    pub name: String,
    pub settings: Vec<Setting>,
    /// Ending it puts back what it changed. "All off" does not: ending it leaves things off.
    pub restore_on_end: bool,
}

pub const MUSIC: &str = "music";
pub const ALL_OFF: &str = "all_off";

/// The Session an Activity runs as.
pub fn session_name(activity: &str) -> String {
    format!("activity_{activity}")
}

/// The Activity a Session runs, if it runs one.
pub fn activity_of(session: &str) -> Option<&str> {
    session.strip_prefix("activity_")
}

/// The built-in Activities over the Devices found. "Music": on each HDMI port, the receiver
/// plays the board without waking the TV; with no receiver, the TV turns on and shows the
/// board. "All off": every TV and receiver goes to standby. An Activity with nothing to set is
/// left out.
pub fn builtin(devices: &[Device]) -> Vec<Activity> {
    let mut ports: Vec<&str> = Vec::new();
    for d in devices {
        if !ports.contains(&d.port.as_str()) {
            ports.push(&d.port);
        }
    }
    let setting = |port: &str, device: &str, field, value: &str| Setting {
        port: port.into(),
        device: device.into(),
        field,
        value: value.into(),
    };
    let mut music = Vec::new();
    let mut off = Vec::new();
    for port in ports {
        let on_port = || devices.iter().filter(move |d| d.port == port);
        let receiver = on_port().find(|d| d.kind == DeviceKind::AudioSystem);
        let tv = on_port().find(|d| d.kind == DeviceKind::Tv);
        match (receiver, tv) {
            (Some(r), _) => music.push(setting(port, &r.id, Field::SystemAudio, "on")),
            (None, Some(tv)) => {
                music.push(setting(port, &tv.id, Field::Power, "on"));
                music.push(setting(port, "bus", Field::Source, "board"));
            }
            (None, None) => {}
        }
        for d in on_port().filter(|d| matches!(d.kind, DeviceKind::Tv | DeviceKind::AudioSystem)) {
            off.push(setting(port, &d.id, Field::Power, "standby"));
        }
    }
    let activity = |id: &str, name: &str, settings: Vec<Setting>, restore_on_end| Activity {
        id: id.into(),
        name: name.into(),
        settings,
        restore_on_end,
    };
    [activity(MUSIC, "Music", music, true), activity(ALL_OFF, "All off", off, false)]
        .into_iter()
        .filter(|a| !a.settings.is_empty())
        .collect()
}

pub const MAX_OWN: usize = 20;
const MAX_SETTINGS: usize = 32;
pub const MAX_CONNECTIONS: usize = 32;
const NAME_CHARS: usize = 40;
const ID_CHARS: usize = 32;

/// An id the user's own Activity may have: [a-z0-9_], not a built-in one.
pub fn valid_id(id: &str) -> bool {
    (1..=ID_CHARS).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && id != MUSIC
        && id != ALL_OFF
}

fn valid_value(field: Field, value: &str) -> bool {
    match field {
        Field::Power => ["on", "standby"].contains(&value),
        Field::SystemAudio => ["on", "off"].contains(&value),
        Field::Source => (1..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()),
    }
}

fn valid_name(device: &str) -> bool {
    (1..=64).contains(&device.len()) && !device.chars().any(char::is_control)
}

/// Names Home Assistant's Activity select already uses: the built-in Activities and "None".
const RESERVED_NAMES: [&str; 3] = ["none", "music", "all off"];

/// Keep the user's own Activities that can run: a valid id and a name, both unique and not a
/// built-in one's, and settings with known values. Returns how many were dropped.
pub fn sanitize_own(list: &mut Vec<Activity>) -> usize {
    let before = list.len();
    let (mut ids, mut names) = (vec![MUSIC.to_string(), ALL_OFF.to_string()], Vec::new());
    list.retain_mut(|a| {
        a.name = a.name.trim().chars().take(NAME_CHARS).collect();
        a.settings.retain(|s| valid_name(&s.port) && valid_name(&s.device) && valid_value(s.field, &s.value));
        a.settings.truncate(MAX_SETTINGS);
        let name = a.name.to_lowercase();
        let keep = valid_id(&a.id)
            && !a.name.is_empty()
            && !a.settings.is_empty()
            && !ids.contains(&a.id)
            && !names.contains(&name)
            && !RESERVED_NAMES.contains(&name.as_str());
        if keep {
            ids.push(a.id.clone());
            names.push(name);
        }
        keep
    });
    list.truncate(MAX_OWN);
    before - list.len()
}

/// Keep the Connections the user drew that make sense. Returns how many were dropped.
pub fn sanitize_drawn(list: &mut Vec<Connection>) -> usize {
    let before = list.len();
    list.retain_mut(|c| {
        c.drawn = true;
        valid_name(&c.from) && valid_name(&c.to) && c.from != c.to && CABLES.contains(&c.cable.as_str())
    });
    list.truncate(MAX_CONNECTIONS);
    before - list.len()
}

/// One step of starting or ending Activities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Start(Activity),
    End { activity: String, restore: bool },
}

/// Switch to `to` from the Activities that run now (`running`, by id). Starting first means a
/// field both name is never put back in between; ending the others puts back only what `to`
/// does not hold.
pub fn switch(running: &[Activity], to: &Activity) -> Vec<Step> {
    let mut steps = vec![Step::Start(to.clone())];
    for a in running.iter().filter(|a| a.id != to.id) {
        steps.push(Step::End { activity: a.id.clone(), restore: a.restore_on_end });
    }
    steps
}

/// A cable: `from` is plugged into input `input` of `to`. HDMI Connections come from the
/// physical addresses; the user draws the others (optical, analog), naming Devices by key or,
/// for a Device nothing controls (an amplifier), by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub from: String,
    pub to: String,
    pub input: u8,
    /// "hdmi", "optical", "coaxial" or "analog".
    #[serde(default = "hdmi")]
    pub cable: String,
    /// Drawn by the user, not found.
    #[serde(default)]
    pub drawn: bool,
}

fn hdmi() -> String {
    "hdmi".into()
}

pub const CABLES: [&str; 4] = ["hdmi", "optical", "coaxial", "analog"];

/// The Connections the HDMI physical addresses show. A Device at 1.2.0.0 is on input 2 of the
/// Device at 1.0.0.0, which is on input 1 of the TV at 0.0.0.0. Devices on different HDMI
/// ports are on different buses: only Devices of the same port connect.
pub fn connections(devices: &[Device]) -> Vec<Connection> {
    let mut list = Vec::new();
    for d in devices {
        let Some((parent, input)) = d.address.and_then(upstream) else { continue };
        let to = devices.iter().find(|p| p.port == d.port && p.address == Some(parent) && p.key() != d.key());
        if let Some(to) = to {
            list.push(Connection { from: d.key(), to: to.key(), input, cable: hdmi(), drawn: false });
        }
    }
    list
}

/// The address of the Device this one is plugged into, and its input number.
fn upstream(address: u16) -> Option<(u16, u8)> {
    (0..4).map(|i| i * 4).find_map(|shift| {
        let nibble = ((address >> shift) & 0xf) as u8;
        (nibble != 0).then(|| (address & !(0xf << shift), nibble))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, kind: DeviceKind, address: u16) -> Device {
        Device {
            port: "hdmi0".into(),
            id: id.into(),
            name: id.into(),
            kind,
            power: Some(true),
            state: StateSource::Reported,
            address: Some(address),
        }
    }

    fn fields(a: &Activity) -> Vec<(&str, Field, &str)> {
        a.settings.iter().map(|s| (s.device.as_str(), s.field, s.value.as_str())).collect()
    }

    #[test]
    fn music_uses_the_receiver_without_waking_the_tv() {
        let devices = [device("tv", DeviceKind::Tv, 0), device("audio", DeviceKind::AudioSystem, 0x1000)];
        let all = builtin(&devices);
        assert_eq!(fields(&all[0]), [("audio", Field::SystemAudio, "on")]);
        assert_eq!(fields(&all[1]), [("tv", Field::Power, "standby"), ("audio", Field::Power, "standby")]);
        assert!(all[0].restore_on_end && !all[1].restore_on_end);
    }

    #[test]
    fn music_without_a_receiver_shows_the_board_on_the_tv() {
        let all = builtin(&[device("tv", DeviceKind::Tv, 0)]);
        assert_eq!(fields(&all[0]), [("tv", Field::Power, "on"), ("bus", Field::Source, "board")]);
    }

    #[test]
    fn no_devices_no_activities() {
        assert!(builtin(&[]).is_empty());
    }

    #[test]
    fn switching_starts_the_new_activity_before_ending_the_old_one() {
        let all = builtin(&[device("tv", DeviceKind::Tv, 0)]);
        let (music, off) = (&all[0], &all[1]);
        assert_eq!(
            switch(std::slice::from_ref(music), off),
            [Step::Start(off.clone()), Step::End { activity: MUSIC.into(), restore: true }]
        );
        assert_eq!(
            switch(std::slice::from_ref(off), music),
            [Step::Start(music.clone()), Step::End { activity: ALL_OFF.into(), restore: false }]
        );
        assert_eq!(
            switch(std::slice::from_ref(music), music),
            [Step::Start(music.clone())],
            "starting it again keeps it"
        );
    }

    #[test]
    fn sessions_name_their_activity() {
        assert_eq!(activity_of(&session_name(MUSIC)), Some(MUSIC));
        assert_eq!(activity_of("movie_night"), None);
    }

    #[test]
    fn hdmi_addresses_show_the_cabling() {
        let devices = [
            device("tv", DeviceKind::Tv, 0x0000),
            device("audio", DeviceKind::AudioSystem, 0x1000),
            device("board", DeviceKind::Board, 0x1100),
            device("box", DeviceKind::Source, 0x1200),
            device("console", DeviceKind::Source, 0x3000),
            device("lost", DeviceKind::Source, 0x2100),
        ];
        let found: Vec<_> = connections(&devices).into_iter().map(|c| (c.from, c.to, c.input)).collect();
        let c = |from: &str, to: &str, input| (format!("hdmi0/{from}"), format!("hdmi0/{to}"), input);
        assert_eq!(
            found,
            [c("audio", "tv", 1), c("board", "audio", 1), c("box", "audio", 2), c("console", "tv", 3)],
            "a Device whose upstream Device is unknown has no Connection"
        );
    }

    #[test]
    fn own_activities_that_cannot_run_are_dropped() {
        let setting =
            |field, value: &str| Setting { port: "p".into(), device: "tv".into(), field, value: value.into() };
        let activity = |id: &str, name: &str, settings| Activity {
            id: id.into(),
            name: name.into(),
            settings,
            restore_on_end: true,
        };
        let mut list = vec![
            activity("movie", " Movie night ", vec![setting(Field::Power, "on"), setting(Field::Power, "blink")]),
            activity("movie", "Twice", vec![setting(Field::Power, "on")]),
            activity(MUSIC, "Built-in id", vec![setting(Field::Power, "on")]),
            activity("Bad Id", "Bad", vec![setting(Field::Power, "on")]),
            activity("empty", "Nothing to set", vec![setting(Field::SystemAudio, "loud")]),
        ];
        assert_eq!(sanitize_own(&mut list), 4);
        assert_eq!((list[0].name.as_str(), list[0].settings.len()), ("Movie night", 1));
    }

    #[test]
    fn own_activities_need_names_home_assistant_can_tell_apart() {
        let on = || vec![Setting { port: "p".into(), device: "tv".into(), field: Field::Power, value: "on".into() }];
        let activity = |id: &str, name: &str, settings| Activity {
            id: id.into(),
            name: name.into(),
            settings,
            restore_on_end: true,
        };
        let mut list = vec![
            activity("broken", "Film", vec![]),
            activity("broken", "Film", on()),
            activity("film2", "film", on()),
            activity("none", "None", on()),
            activity("music2", "Music", on()),
        ];
        assert_eq!(sanitize_own(&mut list), 4);
        assert_eq!(list[0].id, "broken", "a dropped Activity does not take the id from a later one");
    }

    #[test]
    fn drawn_connections_need_two_ends_and_a_known_cable() {
        let c = |from: &str, to: &str, cable: &str| Connection {
            from: from.into(),
            to: to.into(),
            input: 1,
            cable: cable.into(),
            drawn: false,
        };
        let mut list = vec![c("hdmi0/board", "Amplifier", "optical"), c("a", "a", "optical"), c("a", "b", "usb")];
        assert_eq!(sanitize_drawn(&mut list), 2);
        assert!(list[0].drawn);
    }

    #[test]
    fn devices_on_different_ports_never_connect() {
        let tv = device("tv", DeviceKind::Tv, 0);
        let other = Device { port: "hdmi1".into(), ..device("box", DeviceKind::Source, 0x1000) };
        assert!(connections(&[tv, other]).is_empty());
    }
}
