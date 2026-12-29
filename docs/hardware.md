# Hardware

## Tested

| Board | Bluetooth | Outputs | HDMI-CEC | Result |
| --- | --- | --- | --- | --- |
| Radxa ROCK 5B+ | RTL8852BE (USB, `btusb`) | ES8316 jack (hardware volume `DAC`), HDMI 0–2 | to be confirmed | DLNA playback, hardware volume, BlueZ registration. Phone streaming and HDMI-CEC: to be confirmed |

Please add your board in a pull request or an issue.

## Requirements

- Linux on `arm64` or `amd64`, with Docker.
- For phones: BlueZ 5.50 or newer (`bluetoothd`) and an adapter with classic Bluetooth
  (BR/EDR). Bluetooth LE-only adapters do not work.
- For sound: a jack, HDMI, optical output or a USB sound card.
- For TV control: an HDMI port whose kernel driver offers HDMI-CEC (`/dev/cec*`), or a USB
  HDMI-CEC adapter (Pulse-Eight).

Each part is a Module: turn off what the board does not have.

## Outputs

- **Jack (3.5 mm):** usually has a hardware mixer. Choose **Hardware** as the volume control
  for the best quality at low volume.
- **HDMI:** plays only while a TV or receiver is connected and on. No hardware volume; set
  the volume on the TV or receiver, or use software volume. Many TVs add 50–150 ms of delay:
  give the other outputs that delay to stay in sync.
- **Optical (S/PDIF) and USB sound cards:** often have a hardware mixer (`PCM` or `Speaker`).
  An optical or analog cable into a receiver can't be found over HDMI-CEC: draw it in
  **System > Connections**.
- **HDMI ARC is not supported.** ARC carries sound from the TV to a soundbar; board HDMI
  ports cannot receive it.

### Protecting the speakers

Switching a sound card on and off pops on many boards, and a card that runs out of data
clicks. MediaDeck avoids both:

- Between songs, and while paused, outputs stay open playing silence for 10 seconds, so the
  next song starts without a pop. Then they close and the amplifier can power down.
- When the data stops for a moment (Wi-Fi, a phone between songs), the output plays silence
  instead of running dry.
- Sound fades in when it starts, and fades out (30 ms) when another source takes over or
  playback stops.
- **Max volume** caps every source, including phones and Home Assistant.

## HDMI-CEC

- One HDMI port is one bus: MediaDeck sees the TV and the receivers between the board and
  the TV, and every device plugged into them.
- Raspberry Pi: use the KMS driver. Some adapters need the HDMI hot-plug signal; see
  [Nothing connected, or the TV is off](troubleshooting.md#nothing-connected-or-the-tv-is-off).
- One adapter serves one program. When another program (Home Assistant's HDMI-CEC
  integration, `cec-ctl`, Kodi) uses it, MediaDeck gives way; see
  [HDMI is used by another program](troubleshooting.md#hdmi-is-used-by-another-program).

## Wi-Fi and Bluetooth on one chip

Most boards have one combo chip for Wi-Fi and Bluetooth with one antenna. Heavy Bluetooth
use can slow Wi-Fi down, or freeze some chips. MediaDeck keeps radio use low: it never
searches for devices, is visible only while pairing, and offers phones a lower bitrate
(`max_bitpool` 35).

What helps most, in order:

1. **Wired network**, or **Wi-Fi on 5 GHz** (Bluetooth uses only 2.4 GHz).
2. **Wi-Fi power saving off:** `iw dev wlan0 set power_save off`.
3. **Home Assistant's Bluetooth integration on passive scanning**, or on another adapter.
4. **A USB Bluetooth dongle** on a USB 2.0 port, away from USB 3 ports (they leak 2.4 GHz
   noise), and `bluetooth.adapter: hci1`. Separate radios: no conflict at all.
5. **Up-to-date kernel and firmware.** Many coexistence freezes are fixed driver bugs.
