//! CEC opcodes, operands, physical addresses and remote key names.

pub const FEATURE_ABORT: u8 = 0x00;
pub const IMAGE_VIEW_ON: u8 = 0x04;
pub const TEXT_VIEW_ON: u8 = 0x0d;
pub const DECK_STATUS: u8 = 0x1b;
pub const GIVE_DECK_STATUS: u8 = 0x1a;
pub const STANDBY: u8 = 0x36;
pub const PLAY: u8 = 0x41;
pub const DECK_CONTROL: u8 = 0x42;
pub const USER_CONTROL_PRESSED: u8 = 0x44;
pub const USER_CONTROL_RELEASED: u8 = 0x45;
pub const GIVE_OSD_NAME: u8 = 0x46;
pub const SET_OSD_NAME: u8 = 0x47;
pub const SYSTEM_AUDIO_MODE_REQUEST: u8 = 0x70;
pub const GIVE_AUDIO_STATUS: u8 = 0x71;
pub const SET_SYSTEM_AUDIO_MODE: u8 = 0x72;
pub const SET_AUDIO_VOLUME_LEVEL: u8 = 0x73;
pub const REPORT_AUDIO_STATUS: u8 = 0x7a;
pub const GIVE_SYSTEM_AUDIO_MODE_STATUS: u8 = 0x7d;
pub const SYSTEM_AUDIO_MODE_STATUS: u8 = 0x7e;
pub const ROUTING_CHANGE: u8 = 0x80;
pub const ROUTING_INFORMATION: u8 = 0x81;
pub const ACTIVE_SOURCE: u8 = 0x82;
pub const GIVE_PHYSICAL_ADDR: u8 = 0x83;
pub const REPORT_PHYSICAL_ADDR: u8 = 0x84;
pub const REQUEST_ACTIVE_SOURCE: u8 = 0x85;
pub const SET_STREAM_PATH: u8 = 0x86;
pub const DEVICE_VENDOR_ID: u8 = 0x87;
pub const GIVE_DEVICE_VENDOR_ID: u8 = 0x8c;
pub const MENU_REQUEST: u8 = 0x8d;
pub const MENU_STATUS: u8 = 0x8e;
pub const GIVE_DEVICE_POWER_STATUS: u8 = 0x8f;
pub const REPORT_POWER_STATUS: u8 = 0x90;
pub const GIVE_FEATURES: u8 = 0xa5;
pub const REPORT_FEATURES: u8 = 0xa6;
pub const REPORT_ARC_INITIATED: u8 = 0xc1;
pub const REPORT_ARC_TERMINATED: u8 = 0xc2;
/// TV to audio system: "start (stop) sending me ARC". The board has no ARC input.
pub const REQUEST_ARC_INITIATION: u8 = 0xc3;
pub const REQUEST_ARC_TERMINATION: u8 = 0xc4;

/// Feature Abort reason "unrecognized opcode": the only reason that removes a capability.
pub const ABORT_UNRECOGNIZED: u8 = 0;
pub const ABORT_REFUSED: u8 = 4;

// User Control codes with operands or special use.
pub const UC_POWER_OFF_FUNCTION: u8 = 0x6c;
pub const UC_POWER_ON_FUNCTION: u8 = 0x6d;
pub const UC_SELECT_AUDIO_INPUT_FUNCTION: u8 = 0x6a;

pub const LA_TV: u8 = 0;
pub const LA_AUDIO_SYSTEM: u8 = 5;
pub const LA_BROADCAST: u8 = 15;

pub const POWER_ON: u8 = 0;
pub const POWER_STANDBY: u8 = 1;

/// Device kind from a logical address.
pub fn kind_of(la: u8) -> &'static str {
    match la {
        0 => "tv",
        1 | 2 | 9 => "recorder",
        3 | 6 | 7 | 10 => "tuner",
        // 12 and 13 are the CEC 2.0 backup addresses, in practice used by a fourth and
        // fifth playback device (streaming sticks, consoles).
        4 | 8 | 11 | 12 | 13 => "playback",
        5 => "audio_system",
        _ => "other",
    }
}

/// A kind for people, as the web UI and Home Assistant show it.
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "tv" => "TV",
        "recorder" => "Recorder",
        "tuner" => "Tuner",
        "playback" => "Player",
        "audio_system" => "Receiver",
        _ => "Device",
    }
}

pub fn power_name(status: u8) -> &'static str {
    match status {
        POWER_ON => "on",
        POWER_STANDBY => "standby",
        _ => "transition",
    }
}

/// `2.0.0.0` style text for a physical address.
pub fn phys_to_string(p: u16) -> String {
    format!("{}.{}.{}.{}", p >> 12, (p >> 8) & 0xf, (p >> 4) & 0xf, p & 0xf)
}

pub fn parse_phys(s: &str) -> Option<u16> {
    let parts: Vec<u16> = s.split('.').map(|n| n.parse().ok().filter(|&v| v < 16)).collect::<Option<_>>()?;
    match parts[..] {
        [a, b, c, d] => Some((a << 12) | (b << 8) | (c << 4) | d),
        _ => None,
    }
}

pub fn phys_param(params: &[u8]) -> Option<u16> {
    match params {
        [hi, lo, ..] => Some(u16::from_be_bytes([*hi, *lo])),
        _ => None,
    }
}

/// Remote keys by name (User Control codes, HDMI-CEC 1.4 table 30).
pub const KEYS: &[(&str, u8)] = &[
    ("ok", 0x00),
    ("up", 0x01),
    ("down", 0x02),
    ("left", 0x03),
    ("right", 0x04),
    ("home", 0x09),
    ("setup", 0x0a),
    ("contents", 0x0b),
    ("favorites", 0x0c),
    ("back", 0x0d),
    ("top_menu", 0x10),
    ("menu", 0x11),
    ("0", 0x20),
    ("1", 0x21),
    ("2", 0x22),
    ("3", 0x23),
    ("4", 0x24),
    ("5", 0x25),
    ("6", 0x26),
    ("7", 0x27),
    ("8", 0x28),
    ("9", 0x29),
    ("enter", 0x2b),
    ("clear", 0x2c),
    ("channel_up", 0x30),
    ("channel_down", 0x31),
    ("previous_channel", 0x32),
    ("sound_select", 0x33),
    ("input", 0x34),
    ("info", 0x35),
    ("help", 0x36),
    ("page_up", 0x37),
    ("page_down", 0x38),
    ("power", 0x40),
    ("volume_up", 0x41),
    ("volume_down", 0x42),
    ("mute", 0x43),
    ("play", 0x44),
    ("stop", 0x45),
    ("pause", 0x46),
    ("record", 0x47),
    ("rewind", 0x48),
    ("fast_forward", 0x49),
    ("eject", 0x4a),
    ("next", 0x4b),
    ("previous", 0x4c),
    ("guide", 0x53),
    ("power_toggle", 0x6b),
    ("power_off", 0x6c),
    ("power_on", 0x6d),
    ("blue", 0x71),
    ("red", 0x72),
    ("green", 0x73),
    ("yellow", 0x74),
];

pub fn key_code(name: &str) -> Option<u8> {
    KEYS.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

pub fn key_name(code: u8) -> Option<&'static str> {
    KEYS.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

/// Deck Control and Play operands as remote key names.
pub fn deck_key(opcode: u8, operand: u8) -> Option<&'static str> {
    match (opcode, operand) {
        (DECK_CONTROL, 1) => Some("next"),
        (DECK_CONTROL, 2) => Some("previous"), // Skip Reverse
        (DECK_CONTROL, 3) => Some("stop"),
        (DECK_CONTROL, 4) => Some("eject"),
        (PLAY, 0x24) => Some("play"),
        (PLAY, 0x25) => Some("pause"),
        (PLAY, 0x05..=0x07) => Some("fast_forward"),
        (PLAY, 0x09..=0x0b) => Some("rewind"),
        _ => None,
    }
}

/// Keys for each device kind, shown as the `key` capability.
pub fn keys_for(kind: &str) -> Vec<String> {
    let names: &[&str] = match kind {
        "tv" => &[
            "up",
            "down",
            "left",
            "right",
            "ok",
            "back",
            "home",
            "menu",
            "info",
            "input",
            "channel_up",
            "channel_down",
            "0",
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
            "red",
            "green",
            "yellow",
            "blue",
            "play",
            "pause",
            "stop",
            "rewind",
            "fast_forward",
            "guide",
        ],
        "playback" | "recorder" | "tuner" => &[
            "up",
            "down",
            "left",
            "right",
            "ok",
            "back",
            "home",
            "menu",
            "play",
            "pause",
            "stop",
            "next",
            "previous",
            "rewind",
            "fast_forward",
        ],
        _ => &[],
    };
    names.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_addresses() {
        assert_eq!(phys_to_string(0x2100), "2.1.0.0");
        assert_eq!(parse_phys("2.1.0.0"), Some(0x2100));
        assert_eq!(parse_phys("2.1.0"), None);
        assert_eq!(parse_phys("16.0.0.0"), None);
        assert_eq!(phys_param(&[0x10, 0x00, 4]), Some(0x1000));
    }

    #[test]
    fn keys_round_trip() {
        for (name, code) in KEYS {
            assert_eq!(key_code(name), Some(*code));
            assert_eq!(key_name(*code), Some(*name));
        }
        assert!(keys_for("tv").iter().all(|k| key_code(k).is_some()));
    }
}
