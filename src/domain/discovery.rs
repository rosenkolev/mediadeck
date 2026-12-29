//! Hardware that comes and goes: what the kernel reports when a device node is added or
//! removed, read from its uevent message.

/// A device was found or lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Found,
    Lost,
}

/// A device node that came or went: `subsystem` "input", "sound" or "cec", and `node` its name
/// under /dev, such as "input/event3", "snd/controlC1" or "cec0".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEvent {
    pub change: Change,
    pub subsystem: String,
    pub node: String,
}

/// The device event in one kernel uevent message: "add@/devices/...\0ACTION=add\0SUBSYSTEM=input\0
/// DEVNAME=input/event3\0...". Only additions and removals of device nodes count: a change to a
/// device, or a device without a node, is not hardware coming or going.
pub fn parse_uevent(message: &[u8]) -> Option<DeviceEvent> {
    let mut fields = message.split(|&b| b == 0).filter_map(|f| std::str::from_utf8(f).ok());
    // The header ("add@/devices/..."); udev's own messages start with "libudev" and are skipped.
    let header = fields.next()?;
    if !header.contains('@') {
        return None;
    }
    let (mut action, mut subsystem, mut node) = (None, None, None);
    for field in fields {
        match field.split_once('=') {
            Some(("ACTION", v)) => action = Some(v),
            Some(("SUBSYSTEM", v)) => subsystem = Some(v),
            Some(("DEVNAME", v)) => node = Some(v),
            _ => {}
        }
    }
    let change = match action? {
        "add" => Change::Found,
        "remove" => Change::Lost,
        _ => return None,
    };
    Some(DeviceEvent { change, subsystem: subsystem?.into(), node: node?.trim_start_matches("/dev/").into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(fields: &[&str]) -> Vec<u8> {
        fields.join("\0").into_bytes()
    }

    #[test]
    fn a_new_input_device_is_found() {
        let m = message(&[
            "add@/devices/virtual/misc/uhid/0005:004C:0267.0001/input/input7/event3",
            "ACTION=add",
            "DEVPATH=/devices/virtual/misc/uhid/0005:004C:0267.0001/input/input7/event3",
            "SUBSYSTEM=input",
            "MAJOR=13",
            "MINOR=67",
            "DEVNAME=input/event3",
            "SEQNUM=4210",
        ]);
        let event = parse_uevent(&m).unwrap();
        assert_eq!(
            event,
            DeviceEvent { change: Change::Found, subsystem: "input".into(), node: "input/event3".into() }
        );
    }

    #[test]
    fn a_removed_card_is_lost() {
        let m = message(&[
            "remove@/devices/x/sound/card1/controlC1",
            "ACTION=remove",
            "SUBSYSTEM=sound",
            "DEVNAME=snd/controlC1",
        ]);
        assert_eq!(parse_uevent(&m).map(|e| (e.change, e.node)), Some((Change::Lost, "snd/controlC1".into())));
    }

    #[test]
    fn changes_devices_without_nodes_and_udev_messages_are_not_events() {
        assert_eq!(
            parse_uevent(&message(&["change@/devices/x/cec0", "ACTION=change", "SUBSYSTEM=cec", "DEVNAME=cec0"])),
            None
        );
        assert_eq!(parse_uevent(&message(&["add@/devices/x/input/input7", "ACTION=add", "SUBSYSTEM=input"])), None);
        assert_eq!(parse_uevent(b"libudev\0\xfe\xed\xca\xfe"), None);
        assert_eq!(parse_uevent(b""), None);
    }
}
