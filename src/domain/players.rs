//! Players: an audio group, or an output that is in no group. Each player plays its own thing.
//!
//! - An output is in one group at most. Putting it in another group moves it there.
//! - A group has two or more outputs. A group left with fewer is removed.
//! - A group has its own volume, and a level per output: the output's own volume. An output
//!   in no group has just its own volume.
//! - Phones play on one player. When that player goes away, they play on the player that now
//!   has the output they played on.
//! - An HDMI port with TV control belongs to the player with an output on that port. A port
//!   that no output is known to play on belongs to the player phones play on.

use crate::domain::settings::Audio;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// The group made when an older version upgrades: it keeps the ids Home Assistant knows.
pub const MAIN_GROUP: &str = "main";
const MIN_GROUP_OUTPUTS: usize = 2;
const MAX_GROUP_NAME_CHARS: usize = 40;
const NEW_GROUP_PREFIX: &str = "g";
const DEFAULT_GROUP_VOLUME: u8 = 50;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub id: String,
    pub name: String,
    /// 0..100, on top of each output's level.
    pub volume: u8,
    pub default_volume: u8,
    /// Output devices, in the order the user picked them.
    pub outputs: Vec<String>,
}

impl Default for Group {
    fn default() -> Self {
        Group {
            id: String::new(),
            name: String::new(),
            volume: DEFAULT_GROUP_VOLUME,
            default_volume: DEFAULT_GROUP_VOLUME,
            outputs: Vec::new(),
        }
    }
}

/// What plays one thing: a group with its outputs that are on, or one output.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Player {
    pub id: String,
    pub name: String,
    pub outputs: Vec<String>,
    pub group: bool,
}

#[derive(Debug, PartialEq)]
pub enum GroupError {
    NoName,
    TooFewOutputs,
    UnknownOutput(String),
    UnknownGroup(String),
}

/// The id of an output as a player, in URLs, MQTT topics and Home Assistant.
pub fn output_id(device: &str) -> String {
    device.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

/// All players: outputs that are on and in no group, then groups with an output that is on.
pub fn players(audio: &Audio) -> Vec<Player> {
    let grouped: HashSet<&str> = audio.groups.iter().flat_map(|g| g.outputs.iter().map(String::as_str)).collect();
    let on = |device: &str| audio.output(device).is_some_and(|o| o.enabled);
    let singles = audio.outputs.iter().filter(|o| o.enabled && !grouped.contains(o.device.as_str())).map(|o| Player {
        id: output_id(&o.device),
        name: o.name.clone(),
        outputs: vec![o.device.clone()],
        group: false,
    });
    let groups = audio.groups.iter().map(|g| Player {
        id: g.id.clone(),
        name: g.name.clone(),
        outputs: g.outputs.iter().filter(|d| on(d)).cloned().collect(),
        group: true,
    });
    singles.chain(groups.filter(|p| !p.outputs.is_empty())).collect()
}

/// The player phones play on.
pub fn phones_player(audio: &Audio) -> Option<Player> {
    let all = players(audio);
    let chosen = all.iter().position(|p| p.id == audio.phones_play_on).unwrap_or(0);
    all.into_iter().nth(chosen)
}

/// The player an HDMI port belongs to. `addresses`: the HDMI address each output learned from
/// the receiver or TV it played to, by device; `port`: the port's own address, if known.
pub fn port_player(audio: &Audio, addresses: &HashMap<String, String>, port: Option<&str>) -> Option<Player> {
    let on_port = |p: &Player| p.outputs.iter().any(|d| port.is_some() && addresses.get(d).map(String::as_str) == port);
    players(audio).into_iter().find(on_port).or_else(|| phones_player(audio))
}

/// The volume of one player: its group's, or its output's.
pub fn volume(audio: &Audio, player: &str) -> Option<u8> {
    if let Some(g) = audio.groups.iter().find(|g| g.id == player) {
        return Some(g.volume);
    }
    audio.outputs.iter().find(|o| output_id(&o.device) == player).map(|o| o.volume)
}

/// Set one player's volume, within the highest volume allowed. False: no such player.
pub fn set_volume(audio: &mut Audio, player: &str, asked: u8) -> bool {
    let v = asked.min(audio.max_volume).min(100);
    if let Some(g) = audio.groups.iter_mut().find(|g| g.id == player) {
        g.volume = v;
        return true;
    }
    match audio.outputs.iter_mut().find(|o| output_id(&o.device) == player) {
        Some(o) => {
            o.volume = v;
            true
        }
        None => false,
    }
}

/// The two volumes an output plays at: its player's, and its own level in the group.
pub fn gain(audio: &Audio, device: &str) -> (u8, u8) {
    let level = audio.output(device).map_or(100, |o| o.volume);
    match audio.groups.iter().find(|g| g.outputs.iter().any(|d| d == device)) {
        Some(g) => (g.volume, level),
        None => (level, 100),
    }
}

/// Every output and group back to its default volume.
pub fn restore_default_volumes(audio: &mut Audio) {
    audio.outputs.iter_mut().for_each(|o| o.volume = o.default_volume);
    audio.groups.iter_mut().for_each(|g| g.volume = g.default_volume);
}

/// Create a group (empty id) or change one. Its outputs leave other groups. Returns the names
/// of the groups removed because they were left with fewer than two outputs.
pub fn save_group(audio: &mut Audio, mut group: Group) -> Result<(String, Vec<String>), GroupError> {
    group.name = group.name.trim().chars().take(MAX_GROUP_NAME_CHARS).collect();
    group.outputs.dedup();
    check_group(audio, &group)?;
    group.volume = group.volume.min(audio.max_volume);
    group.default_volume = group.default_volume.min(100);
    let before = players(audio);
    if group.id.is_empty() {
        group.id = new_group_id(audio);
    }
    let id = group.id.clone();
    for other in audio.groups.iter_mut().filter(|g| g.id != id) {
        other.outputs.retain(|d| !group.outputs.contains(d));
    }
    match audio.groups.iter_mut().find(|g| g.id == id) {
        Some(g) => *g = group,
        None => audio.groups.push(group),
    }
    let removed = drop_small_groups(audio);
    follow_phones(audio, &before);
    Ok((id, removed))
}

/// Remove a group: its outputs play on their own again.
pub fn remove_group(audio: &mut Audio, id: &str) -> Result<(), GroupError> {
    if !audio.groups.iter().any(|g| g.id == id) {
        return Err(GroupError::UnknownGroup(id.into()));
    }
    let before = players(audio);
    audio.groups.retain(|g| g.id != id);
    follow_phones(audio, &before);
    Ok(())
}

/// Phones keep playing on the output they played on when their player went away.
pub fn follow_phones(audio: &mut Audio, before: &[Player]) {
    let now = players(audio);
    if now.iter().any(|p| p.id == audio.phones_play_on) {
        return;
    }
    let was = before.iter().find(|p| p.id == audio.phones_play_on).and_then(|p| p.outputs.first());
    let next = was.and_then(|d| now.iter().find(|p| p.outputs.contains(d))).or(now.first());
    audio.phones_play_on = next.map(|p| p.id.clone()).unwrap_or_default();
}

/// Keep the groups valid after the outputs changed or a file was edited by hand.
pub fn sanitize_groups(audio: &mut Audio) {
    let mut taken = HashSet::new();
    let known: HashSet<String> = audio.outputs.iter().map(|o| o.device.clone()).collect();
    let mut ids = HashSet::new();
    for g in &mut audio.groups {
        g.outputs.retain(|d| known.contains(d) && taken.insert(d.clone()));
        g.name = g.name.trim().chars().take(MAX_GROUP_NAME_CHARS).collect();
        g.volume = g.volume.min(100);
        g.default_volume = g.default_volume.min(100);
    }
    audio.groups.retain(|g| plain_id(&g.id) && !g.name.is_empty() && ids.insert(g.id.clone()));
    drop_small_groups(audio);
    if !players(audio).iter().any(|p| p.id == audio.phones_play_on) {
        audio.phones_play_on = phones_player(audio).map(|p| p.id).unwrap_or_default();
    }
}

/// From a version without groups: one main volume over all outputs. With two or more outputs
/// on, they become one group with that volume, as they played before.
pub fn upgrade(audio: &mut Audio, main_volume: u8, name: &str) {
    if !audio.groups.is_empty() {
        return;
    }
    let on: Vec<String> = audio.outputs.iter().filter(|o| o.enabled).map(|o| o.device.clone()).collect();
    if on.len() >= MIN_GROUP_OUTPUTS {
        let group = Group {
            id: MAIN_GROUP.into(),
            name: name.into(),
            volume: main_volume,
            default_volume: main_volume,
            outputs: on,
        };
        audio.groups.push(group);
        audio.phones_play_on = MAIN_GROUP.into();
        return;
    }
    for o in audio.outputs.iter_mut().filter(|o| o.enabled) {
        o.volume = scaled(o.volume, main_volume);
    }
}

/// Group ids go into URLs and MQTT topics.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn scaled(volume: u8, main: u8) -> u8 {
    (u16::from(volume) * u16::from(main) / 100) as u8
}

fn check_group(audio: &Audio, group: &Group) -> Result<(), GroupError> {
    if group.name.is_empty() {
        return Err(GroupError::NoName);
    }
    if group.outputs.len() < MIN_GROUP_OUTPUTS {
        return Err(GroupError::TooFewOutputs);
    }
    if let Some(d) = group.outputs.iter().find(|d| audio.output(d).is_none()) {
        return Err(GroupError::UnknownOutput(d.clone()));
    }
    if !group.id.is_empty() && !audio.groups.iter().any(|g| g.id == group.id) {
        return Err(GroupError::UnknownGroup(group.id.clone()));
    }
    Ok(())
}

fn new_group_id(audio: &Audio) -> String {
    let used = |n: &usize| audio.groups.iter().any(|g| g.id == format!("{NEW_GROUP_PREFIX}{n}"));
    let n = (1..).find(|n| !used(n)).unwrap_or_default();
    format!("{NEW_GROUP_PREFIX}{n}")
}

fn drop_small_groups(audio: &mut Audio) -> Vec<String> {
    let (keep, gone): (Vec<Group>, Vec<Group>) =
        std::mem::take(&mut audio.groups).into_iter().partition(|g| g.outputs.len() >= MIN_GROUP_OUTPUTS);
    audio.groups = keep;
    gone.into_iter().map(|g| g.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::settings::Output;

    fn audio(devices: &[&str]) -> Audio {
        let outputs = devices
            .iter()
            .map(|d| Output { device: d.to_string(), name: d.to_uppercase(), ..Default::default() })
            .collect();
        Audio { outputs, ..Default::default() }
    }

    fn group(id: &str, outputs: &[&str]) -> Group {
        Group {
            id: id.into(),
            name: format!("Group {id}"),
            outputs: outputs.iter().map(|d| d.to_string()).collect(),
            ..Default::default()
        }
    }

    fn ids(audio: &Audio) -> Vec<String> {
        players(audio).into_iter().map(|p| p.id).collect()
    }

    #[test]
    fn outputs_in_no_group_play_alone() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.groups.push(group("g1", &["hw:1", "hw:2"]));
        assert_eq!(ids(&a), ["hw_0", "g1"]);
    }

    #[test]
    fn outputs_that_are_off_play_nowhere() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.groups.push(group("g1", &["hw:1", "hw:2"]));
        a.outputs.iter_mut().for_each(|o| o.enabled = o.device == "hw:0");
        assert_eq!(ids(&a), ["hw_0"]);
    }

    #[test]
    fn a_new_group_takes_its_outputs_from_other_groups() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2", "hw:3"]);
        a.groups = vec![group("g1", &["hw:0", "hw:1", "hw:2"])];
        let (id, removed) = save_group(&mut a, group("", &["hw:2", "hw:3"])).unwrap();
        assert_eq!(id, "g2");
        assert!(removed.is_empty());
        assert_eq!(a.groups[0].outputs, ["hw:0", "hw:1"]);
    }

    #[test]
    fn a_group_left_with_one_output_is_removed() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.groups = vec![group("g1", &["hw:0", "hw:1"])];
        let (_, removed) = save_group(&mut a, group("", &["hw:1", "hw:2"])).unwrap();
        assert_eq!(removed, ["Group g1"]);
        assert_eq!(ids(&a), ["hw_0", "g2"]);
    }

    #[test]
    fn a_group_needs_a_name_and_two_known_outputs() {
        let mut a = audio(&["hw:0", "hw:1"]);
        assert_eq!(save_group(&mut a, group("", &["hw:0"])), Err(GroupError::TooFewOutputs));
        assert_eq!(
            save_group(&mut a, Group { name: " ".into(), ..group("", &["hw:0", "hw:1"]) }),
            Err(GroupError::NoName)
        );
        assert_eq!(save_group(&mut a, group("", &["hw:0", "hw:9"])), Err(GroupError::UnknownOutput("hw:9".into())));
        assert_eq!(save_group(&mut a, group("g7", &["hw:0", "hw:1"])), Err(GroupError::UnknownGroup("g7".into())));
    }

    #[test]
    fn phones_follow_the_output_they_played_on() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.phones_play_on = "hw_1".into();
        save_group(&mut a, group("", &["hw:1", "hw:2"])).unwrap();
        assert_eq!(a.phones_play_on, "g1");
        remove_group(&mut a, "g1").unwrap();
        assert_eq!(a.phones_play_on, "hw_1");
    }

    #[test]
    fn an_hdmi_port_belongs_to_the_player_that_plays_on_it() {
        let mut a = audio(&["hdmi", "jack", "usb"]);
        a.groups = vec![group("g1", &["hdmi", "jack"])];
        a.phones_play_on = "usb".into();
        let addresses = HashMap::from([("hdmi".to_string(), "1.0.0.0".to_string())]);
        let player = |port| port_player(&a, &addresses, port).map(|p| p.id);
        assert_eq!(player(Some("1.0.0.0")), Some("g1".into()));
        assert_eq!(player(Some("2.0.0.0")), Some("usb".into()), "no output there: the phones' player");
        assert_eq!(player(None), Some("usb".into()));
    }

    #[test]
    fn a_group_and_a_single_output_have_their_own_volume() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.groups = vec![Group { volume: 40, ..group("g1", &["hw:1", "hw:2"]) }];
        a.outputs[1].volume = 80;
        a.outputs[0].volume = 30;
        assert_eq!(gain(&a, "hw:1"), (40, 80));
        assert_eq!(gain(&a, "hw:0"), (30, 100));
        assert!(set_volume(&mut a, "hw_0", 60));
        assert_eq!(volume(&a, "hw_0"), Some(60));
        assert!(!set_volume(&mut a, "nothing", 60));
    }

    #[test]
    fn a_volume_stays_under_the_maximum() {
        let mut a = audio(&["hw:0"]);
        a.max_volume = 70;
        set_volume(&mut a, "hw_0", 90);
        assert_eq!(volume(&a, "hw_0"), Some(70));
    }

    #[test]
    fn default_volumes_return_for_groups_and_outputs() {
        let mut a = audio(&["hw:0", "hw:1"]);
        a.groups = vec![Group { volume: 90, default_volume: 40, ..group("g1", &["hw:0", "hw:1"]) }];
        a.outputs[0].volume = 10;
        restore_default_volumes(&mut a);
        assert_eq!((a.groups[0].volume, a.outputs[0].volume), (40, 100));
    }

    #[test]
    fn sanitize_drops_unknown_and_repeated_outputs() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.groups = vec![
            group("g1", &["hw:0", "hw:9", "hw:1"]),
            group("g2", &["hw:1", "hw:2"]),
            group("a/b", &["hw:2", "hw:3"]),
        ];
        a.phones_play_on = "gone".into();
        sanitize_groups(&mut a);
        assert_eq!(a.groups, [group("g1", &["hw:0", "hw:1"])]);
        assert_eq!(a.phones_play_on, "hw_2");
    }

    #[test]
    fn an_upgrade_groups_the_outputs_that_were_on() {
        let mut a = audio(&["hw:0", "hw:1", "hw:2"]);
        a.outputs[2].enabled = false;
        upgrade(&mut a, 35, "Living room");
        assert_eq!(a.groups[0].id, MAIN_GROUP);
        assert_eq!((a.groups[0].volume, a.groups[0].outputs.len()), (35, 2));
        assert_eq!(a.phones_play_on, MAIN_GROUP);
    }

    #[test]
    fn an_upgrade_with_one_output_scales_its_volume() {
        let mut a = audio(&["hw:0"]);
        a.outputs[0].volume = 80;
        upgrade(&mut a, 50, "x");
        assert!(a.groups.is_empty());
        assert_eq!(a.outputs[0].volume, 40);
    }
}
