# MediaDeck

[![CI](https://github.com/rosenkolev/mediadeck/actions/workflows/ci.yml/badge.svg)](https://github.com/rosenkolev/mediadeck/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

Turn a Linux board with Bluetooth and HDMI (a Raspberry Pi, a Radxa ROCK, a NAS) into the media
hub of the living room, for Home Assistant. Phones play to it over Bluetooth, Home Assistant
and Music Assistant over DLNA. It shows photos and videos on the TV, and turns the TV and the
receiver on and off over HDMI-CEC. Everything runs in one container, with one web page.

MediaDeck replaces [bluetooth-to-speaker](https://github.com/rosenkolev/bluetooth-to-speaker)
and [bluetooth-to-hdmi-cec](https://github.com/rosenkolev/bluetooth-to-hdmi-cec). It is a work in
progress: there is no release yet. [The plan](docs/plan.md) says what comes next.

## Features

- **Bluetooth speaker.** Phones stream over Bluetooth (A2DP, SBC). The board stays hidden until
  you press **Pair new phone**; then it is visible for 2 minutes. Paired phones reconnect at any
  time.
- **Several outputs.** Jack, HDMI and USB sound cards, alone or in groups that play in sync. Each
  output has its own volume, default volume and delay.
- **DLNA.** A media player for Home Assistant (text to speech, the media browser) and Music
  Assistant. A phone that was playing pauses, and plays again afterwards.
- **Photos and video on the TV.** From Home Assistant ("Play on TV" over MQTT) or from a DLNA
  app. A video with sound pauses the music and gives it back at the end. The TV turns on and
  switches to the board, and goes back to how it was after.
- **TV and receiver (HDMI-CEC).** Every TV, receiver and player on each HDMI port becomes a Home
  Assistant device: power, input, volume, remote buttons, and remote keys as triggers.
- **Activities.** "Music" turns the receiver on when a phone plays; "All off" turns everything
  off. Add your own, and rules that start them.
- **Phone keys.** A paired phone with a "Bluetooth keyboard" app works the TV.
- **Home Assistant over MQTT.** Found by itself, with controls for pairing, outputs, volumes, the
  screen and Activities. Without a broker everything else still works.
- **Modules.** Bluetooth, Sound cards, DLNA, HDMI-CEC, Display and MQTT each turn on and off on
  their own, at once and without a restart.
- **Leaves other programs alone.** A sound card or HDMI port another program uses is left to it,
  and the page says so. MediaDeck doesn't switch the Bluetooth adapter on or off unless you turn
  that option on ([ADR 0005](docs/adr/0005-good-neighbour.md)).
- **Web page** on port 8780 for everything, with a System page that says what is missing on the
  host and how to fix it.

## Security

- **No privileged mode.** It uses the host's BlueZ over D-Bus, and opens only sound cards, HDMI-CEC
  adapters, the display and input devices.
- **Runs as a normal user.** It starts as root only to give its data folder and devices to user
  1000, then drops every capability but real-time audio priority. The file system is read-only.
- **The web API serves its own page only.** Every call needs the `X-Web-UI` header and must come
  from the same origin, so another web page can neither read nor change anything. Unknown host
  names are refused (DNS rebinding). Home Assistant and other programs use MQTT.
- **Optional password** for the page: `WEB_PASSWORD`. Through Home Assistant ingress, its login
  is enough.

Details and how to report a problem: [SECURITY.md](SECURITY.md).

## Before you start

- A Linux board, `arm64` or `amd64`, with Docker.
- **BlueZ** on the host (`bluetoothd`); almost every Linux has it.
- **No other Bluetooth audio receiver** on the host: PipeWire or PulseAudio with Bluetooth, or
  bluez-alsa, compete for the phone. See [troubleshooting](docs/troubleshooting.md#another-program-takes-the-phones-audio).
- For TV control, a kernel with an HDMI-CEC driver (`ls /dev/cec*`). Boards and outputs that
  work: [hardware](docs/hardware.md).

## Install

Until the first release, build the image on the board:

```sh
git clone https://github.com/rosenkolev/mediadeck.git && cd mediadeck
docker build -t ghcr.io/rosenkolev/mediadeck:latest .
mkdir -p ~/mediadeck && cp deploy/compose.yaml ~/mediadeck/ && cd ~/mediadeck
docker compose up -d
```

Then open `http://<board>:8780` and press **Pair new phone**. For Home Assistant, set `MQTT_HOST`
(and the login) in the compose file; set `WEB_PASSWORD` to protect the page. Every setting is in
[configuration](docs/configuration.md). With a host firewall, open TCP 8780 and UDP 1900: see
[troubleshooting](docs/troubleshooting.md#the-web-ui-does-not-open-from-other-devices).

## Moving from the old apps

1. Stop bluetooth-to-speaker and bluetooth-to-hdmi-cec, and keep their data folders.
2. To keep the Home Assistant entities, copy their ids into MediaDeck's data folder before its
   first start: the speaker's `uid` to `audio/uid`, and each port's `uid` and `devices.json`
   (bluetooth-to-hdmi-cec's folder per port, such as `fde80000.hdmi/`) to `cec/<port>/`.
3. Start MediaDeck, and set the outputs and the HDMI ports on the page again: the old settings
   files are not read.

Phones stay paired: pairings live in the host's BlueZ.

## Documentation

- [Configuration](docs/configuration.md): settings, Modules, Activities and rules, environment
- [Home Assistant](docs/home-assistant.md): DLNA players, MQTT entities, automations
- [Hardware](docs/hardware.md): boards, outputs, HDMI-CEC, Wi-Fi and Bluetooth on one chip
- [Troubleshooting](docs/troubleshooting.md)
- [Glossary](GLOSSARY.md) and [design decisions](docs/adr/)

## Development

MediaDeck is one Rust crate in layers ([ADR 0001](docs/adr/0001-layers-and-module-handles.md)):
inner layers never name outer ones, and `tests/architecture.rs` checks that.

| Folder | Content |
| --- | --- |
| `src/domain` | Rules and plain types: settings, phones and pairing, who has the sound, problems, Activities |
| `src/application` | Workflows and their ports: the settings service, the `Bluetooth` handle, Modules, the screen |
| `src/infrastructure` | I/O: files, the environment, the BlueZ session, the Supervisor, the clock |
| `src/web`, `src/mqtt`, `src/dlna` | Adapters: the web page and its API, Home Assistant over MQTT, the DLNA player |
| `src/audio`, `src/cec`, `src/bluetooth`, `src/display` | Sound cards and streams, HDMI-CEC per HDMI port, SBC and phone keys, the screen and its player: not split into the layers yet |
| `src/bin/mediadeck-player.rs` | The video player, on GStreamer (cargo feature `video`) |

`tests/app.rs` runs the whole program in the test process, without hardware, and uses it through
the web API and MQTT.

```sh
sudo apt-get install libasound2-dev libsbc-dev   # Debian, Ubuntu
cargo test
```

Photos and video need GStreamer (`libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev`) and
`--features video`, which builds the player, `mediadeck-player`. More in
[CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE). The image includes libsbc, alsa-lib and GStreamer (LGPL-2.1, linked
dynamically); Rust dependencies are under MIT, Apache-2.0, MPL-2.0 and similar licenses.
