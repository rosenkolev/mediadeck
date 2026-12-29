//! Vendor quirks (design section 10). Vendor ids are from Give Device Vendor ID.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Quirk {
    /// Minimum time between two frames to the same device.
    pub min_gap_ms: u64,
    /// Wait after "power on" before other commands, unless the device reports on sooner.
    pub power_settle_ms: u64,
    /// Matching power reports needed before a power change counts.
    pub power_debounce: u8,
    /// Standby also sends the "Power Off Function" key.
    pub standby_extra_key: bool,
    /// After a standby the gateway sent, send it once more if the device wakes within this time.
    pub rewake_guard_secs: u64,
    /// After the TV turns on, ask the audio system for system audio again.
    pub resend_system_audio_after_tv_on: bool,
}

/// Any field left out keeps the built-in value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QuirkOverride {
    pub min_gap_ms: Option<u64>,
    pub power_settle_ms: Option<u64>,
    pub power_debounce: Option<u8>,
    pub standby_extra_key: Option<bool>,
    pub rewake_guard_secs: Option<u64>,
    pub resend_system_audio_after_tv_on: Option<bool>,
}

pub const SAMSUNG: u32 = 0x0000f0;
pub const LG: u32 = 0x00e091;

const DEFAULT: Quirk = Quirk {
    min_gap_ms: 150,
    power_settle_ms: 4000,
    power_debounce: 1,
    standby_extra_key: false,
    rewake_guard_secs: 0,
    resend_system_audio_after_tv_on: false,
};

/// Vendor names for the catalog.
pub fn vendor_name(id: u32) -> Option<&'static str> {
    Some(match id {
        SAMSUNG => "Samsung",
        LG => "LG",
        0x080046 => "Sony",
        0x00903e => "Philips",
        0x008045 => "Panasonic",
        0x000039 => "Toshiba",
        0x08001f => "Sharp",
        0x6b746d => "Vizio",
        0x0005cd => "Denon",
        0x00a0de => "Yamaha",
        0x0009b0 => "Onkyo",
        0x00e036 => "Pioneer",
        _ => return None,
    })
}

pub fn for_vendor(vendor: Option<u32>, overrides: &BTreeMap<String, QuirkOverride>) -> Quirk {
    let mut q = match vendor {
        Some(SAMSUNG) => Quirk { min_gap_ms: 300, power_debounce: 2, resend_system_audio_after_tv_on: true, ..DEFAULT },
        Some(LG) => Quirk { standby_extra_key: true, rewake_guard_secs: 10, ..DEFAULT },
        _ => DEFAULT,
    };
    let Some(o) = vendor.and_then(|v| overrides.get(&format!("{v:06X}"))) else { return q };
    // Overrides come from the settings file and the page: keep them to sensible waits.
    q.min_gap_ms = o.min_gap_ms.unwrap_or(q.min_gap_ms).min(5_000);
    q.power_settle_ms = o.power_settle_ms.unwrap_or(q.power_settle_ms).min(30_000);
    q.power_debounce = o.power_debounce.unwrap_or(q.power_debounce).clamp(1, 10);
    q.standby_extra_key = o.standby_extra_key.unwrap_or(q.standby_extra_key);
    q.rewake_guard_secs = o.rewake_guard_secs.unwrap_or(q.rewake_guard_secs).min(600);
    q.resend_system_audio_after_tv_on = o.resend_system_audio_after_tv_on.unwrap_or(q.resend_system_audio_after_tv_on);
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_quirks_and_overrides() {
        let none = BTreeMap::new();
        assert_eq!(for_vendor(None, &none), DEFAULT);
        assert!(for_vendor(Some(LG), &none).standby_extra_key);
        let overrides =
            BTreeMap::from([("0000F0".to_string(), QuirkOverride { min_gap_ms: Some(500), ..Default::default() })]);
        let q = for_vendor(Some(SAMSUNG), &overrides);
        assert_eq!((q.min_gap_ms, q.power_debounce), (500, 2));
    }
}
