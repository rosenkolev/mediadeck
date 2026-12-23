# MediaDeck: plan

Status: draft. The mockup was approved on 2026-12-21; the rest is not decided. Mockup:
[MediaDeck mockup](https://claude.ai/artifact/JsPmexvd91KVhMUnXXgvqq) (private). It is the current one;
[mockup.html](mockup.html) here is an older copy.

The repository started on 2026-12-22 from bluetooth-to-speaker 1.3.3 and bluetooth-to-hdmi-cec 0.4.5,
without their history; that stays in their repositories.

One app replaces bluetooth-to-speaker and bluetooth-to-hdmi-cec, and adds a picture on HDMI:
photos and video. It runs on any Linux board or PC; the first test board is a Radxa ROCK 5B+ (RK3588).

## Goals

- Show photos and video from Home Assistant, and DLNA phone apps.
- Play the same sound on several devices (audio groups), or different things on each.
- Music and photos run together on the same HDMI port. Two sources never fight for sound.
- The TV turns on when something plays, and goes back to how it was afterwards.
- The speaker and TV control work as they do today, also on boards without a screen.

**Not in version 1:** Immich (see [Plugins](#plugins)), Chromecast, AirPlay, FCast, Miracast, web pages on the TV (ImmichFrame, Home
Assistant dashboards), video sound on the jack, and more than one screen.

## Design

One Rust process, with a GStreamer player as a child process.

```text
inputs                     core                        outputs
Bluetooth, DLNA,     ->    who has the sound?     ->   sound cards (ALSA)
web, MQTT                  who has the picture?   ->   player -> HDMI
                                                  ->   HDMI-CEC
```

- **An input** offers a stream: sound, picture or both. It does not know the other inputs.
- **The core** owns the rules below. It is one state machine, tested without hardware.
- **The video player is separate** because it decodes files from the network with large C libraries.
  It can crash or hang; the core restarts it and the music goes on.
- **GStreamer, not mpv:** it picks the best decoder the kernel offers by itself (V4L2 stateless and
  stateful decoders on Rockchip, Allwinner, MediaTek, Raspberry Pi and Amlogic; VA-API on Intel and
  AMD), and falls back to software. Upstream FFmpeg has no V4L2 stateless decoders yet. It ships in
  the one image: nothing to install on the host, about 100 MB more.
- **Modules** run as tasks. The release build changes from `panic = "abort"` to `unwind`, so a
  failed module can be restarted alone.
- **TV control is for this board's HDMI ports only** ([ADR 0002](adr/0002-tv-control-on-this-board-only.md)).
  Each port keeps its MQTT command topic for Home Assistant and scripts.

### Audio groups

An audio group has a title, a default volume and two or more devices, set in one dialog. A **player** is
a group, or a device that is in no group. Each player plays its own thing, so a video on the TV and
music on the speakers run at the same time.

- Other software works the same way: permanent groups in
  [Music Assistant](https://music-assistant.io/faq/groups/?h=sync), and streams, groups and clients
  in [Snapcast](https://sources.debian.org/src/snapcast/0.34.0-1/doc/json_rpc_api/control.md).
- A device is in one group at most. Picking it for another group moves it. This way two groups never
  want the same device. A group left with fewer than two devices is removed; the dialog warns first.
- **Volume:** one per player, on Home. A group also has a level per device. A single device has no
  second volume.
- **Default volume:** of an output, its volume when alone and its level in a group; a group has its
  own. "Default volumes", and playback after 5 minutes of silence, reset all of them.
- **Phones** see one Bluetooth device, so "Phones play on" picks the player.
- **Home Assistant:** one DLNA player per player, with its name.
- **Upgrade:** all outputs that are on go into one group. That is what the speaker does today, and
  its Home Assistant player stays the same.
- **Video** is not grouped: the picture shows on the one output set to Video & Audio.

Words for these are in the [glossary](../GLOSSARY.md).

### Rules

These hold on one player. Players do not affect each other.

| Now | New | Result |
| --- | --- | --- |
| Music | Photo, or video without sound | Both run |
| Music | Video with sound | Music pauses, and resumes after the video |
| Video with sound | Phone presses play | Video pauses, phone gets the sound |
| Anything | Announcement | Other sound waits, then resumes; the picture stays |
| Anything | Paused by the user | Nothing resumes by itself |

The latest user action gets the sound. Photos never ask for it. In version 1 video sound plays only
on the TV: other outputs in its group are silent during a video.

### Sharing one HDMI port

- **Sound (version 1):** the core closes the HDMI sound device, then the player opens it. It knows the
  delay of the device it plays on, so picture and sound stay in sync. The speaker now keeps a
  device open for 10 s of silence (`LINGER` in its `group.rs`); this handover needs an immediate
  close.
- **Picture:** the player holds the display all the time. HDMI sound travels inside the video signal, so
  while music plays there the resolution must not change and the signal must not stop. "Screen
  off" means a black picture.
- **TV power:** every use is an HDMI-CEC session, so the TV goes back only when the last use ends.

### Web page

Six sections: a menu at the side, or at the bottom on a phone. All settings of both current pages stay,
except "Receiver input" (the receiver input for a jack or optical cable).

| Section | Content |
| --- | --- |
| Home | A line that points to System when there is a setup problem, then a tab per player: what plays, volume, and the TV and receiver of its HDMI output |
| Phones | Pairing, phones, "Phones play on", "Phone keys control" |
| Outputs | Each output: on or off, what it is used for, and its Audio, Video and HDMI-CEC settings |
| Groups | Create, edit and remove groups, level per device |
| Settings | Names, Audio, Bluetooth, DLNA, Video, HDMI-CEC |
| System | Setup check, status, diagnostics |

- **Use for** on an HDMI output: Audio, Video & Audio, or Control only. One output at a time shows
  video; choosing another changes only that one. "Control only" has no sound or picture, HDMI-CEC is
  always on, and there is no switch for it.
- **Setup problems** keep their fix commands, Copy and "Check again". They are in System;
  Home only names the problem and links there.
- **Disable a TV or receiver:** it leaves Home and its Home Assistant entities are removed. This
  replaces "Remove": a connected device would be found again anyway. The state must be saved, so it
  stays disabled after a restart.
- **Delay and Lip sync are separate.** Delay lines outputs of a group up; Lip sync is for video only.
- **"System default"** can be the same card as another output. The page warns about it.
- Output and board settings need Save. Other sections show when changes are not saved yet. Volumes,
  groups and the TV controls work at once.
- With nothing to show, the screen is black.

### Plugins

Not in version 1. Immich is the first candidate: photos when nothing else is on screen.

- **A plugin is its own container,** not code loaded into the app. The gateway's
  [design](https://github.com/rosenkolev/bluetooth-to-hdmi-cec/blob/main/docs/design.md) already rejected loading plugins at run time. A plugin cannot crash the app,
  and needs no access to the hardware.
- **It is one more input.** It announces itself, over `peerlink` or a small local API, and offers
  pictures with the lowest priority: anything else replaces them.
- **Its settings stay with it,** such as the Immich address, API key and album. Our page shows only
  that it is connected, and a switch.
- The core needs just one thing for this now: an input priority. The interface is designed together
  with the first plugin, not before.

## Video on different boards

What a board can play depends on its kernel's video drivers. GStreamer uses them as they are.

| Board | Hardware decoding through |
| --- | --- |
| Rockchip, Allwinner, MediaTek, Raspberry Pi 5 | V4L2 stateless decoders; RK3588 H.264 and H.265 since Linux 7.0 and [GStreamer 1.28](https://www.cnx-software.com/2026/02/27/rockchip-rk3588-rk3576-h-264-and-h-265-video-decoders-mainline-linux/) |
| Raspberry Pi 4, Amlogic | V4L2 stateful decoders |
| Intel, AMD PCs | VA-API |
| Anything else, or an old kernel | Software: 1080p on most boards, 4K only on fast ones |

On the ROCK 5B+, display, HDMI sound and the jack are reported working with a recent kernel
([7.2-rc tree](https://github.com/dongioia/rock5bplus-rkvdec2)). Vendor kernels (6.1) use another
decoder interface (MPP), which upstream GStreamer does not use: video is then software-decoded.

## Code

One crate in layers (`domain`, `application`, `infrastructure`, adapters); `src/audio`, `cec` and
`bluetooth` are not split yet. Done so far:

- One settings file, `/data/settings.json`. Values from the environment win and are never saved.
- One BlueZ session, in `infrastructure`, behind the `Bluetooth` handle. It reaches the sound only
  through the `PhoneAudio` port.
- One web server and one access check. The sound API is under `/api`, the TV API under `/tv/api`.
- One problem list type, one clock, and one way to find the MQTT broker.
- The sound handover rules (`domain/playback.rs`) as plain code with tests.
- The link between the sound and the TV is direct calls through `TvPorts`, not MQTT
  ([ADR 0002](adr/0002-tv-control-on-this-board-only.md)).
- `tests/app.rs` runs the whole program in the test process, without hardware, and uses it through
  the web API. `lib.rs` builds the parts and connects them; `main.rs` only reads the board
  (`board`) and waits for the stop signal.
- **Fake BlueZ** (`bluetooth/fake_bluez.rs`): phones that pair in the pairing window, connect,
  play and pause. It takes the real session's commands, fills the same `Bluetooth` handle and
  plays through the same `PhoneAudio` port; a playing phone sends a real SBC tone over RTP. The
  whole-app tests use it: pairing, a phone that plays, the phone that plays last wins, and the
  page's pause.
- **Sound cards behind one seam** (`audio/cards.rs`, `SoundCards`): ALSA on the board, and
  `FakeCards` in tests (`audio/fake_cards.rs`). A fake card plays in real time and keeps how
  loud the last 100 ms were, so the tests hear the phone, the volume and a group on two cards. A
  fake card can be held by "another program" to test the busy-card check.
- **HDMI-CEC adapters behind one seam** (`cec/device.rs`, `CecDevice`): the kernel's `/dev/cecN`
  on the board, and `FakeTv` in tests (`cec/fake_tv.rs`): a bus with a TV and, if asked, a
  receiver. Frames are acknowledged or not as on a real bus, and the devices answer and act on
  power, input, volume and system audio. The whole-app tests turn the TV off and the receiver up
  from the page, turn the receiver on when a phone connects, and pause the phone with the TV
  remote.
- **Input devices behind one seam** (`bluetooth/input.rs`, `InputDevices`): evdev on the board,
  `FakeKeyboards` in tests. A paired phone's keyboard works the TV and the receiver; a keyboard of
  a phone that is not paired is left alone.
- **The sound behind its handle.** The fields of the sound's `App` are private to `audio`; the
  web, MQTT, DLNA, checks and start-up code use its methods (`watch`, `request_checks`,
  `player`, `stop_all`, `preempt_phone`, ...). They get the `Bluetooth` handle themselves instead
  of through the sound.
- **The HDMI ports behind their handle.** The fields of the gateway's `App` are private to `cec`.
  The web, MQTT, phone keys and start-up code use its methods (`state`, `catalog`,
  `rename_device`, `forget_device`, `key_targets`, `peers`, ...). What only the MQTT side
  needs (the port's link, the broker, what was published) is `mqtt::cec::PortMqtt`, private to
  `mqtt`.
- **State with the part that uses it.** `Players` keeps what all players share: when outputs
  moved, since when nothing plays, and the stream counters. `tv_link::TvLink` keeps the HDMI
  ports, their links and what the link remembers. The sound's `App` holds one field for each.
  The CEC device model (`catalog::Model`) stays as it is: it is already a module with its own
  methods and tests behind one lock, and a wrapper would only pass calls through.
- **A test MQTT broker** (`tests/support/broker.rs`): MQTT 3.1.1 over TCP, with last wills and
  retained messages, so the real MQTT code runs in the tests unchanged. The tests check one
  connection for the board, that TV entities go offline with the board's last will, and a volume
  set by Home Assistant. Every piece of hardware now has a fake except GStreamer, which comes
  with video.
- **Audio groups, without the page yet.** The rules are in `domain/players.rs`. Each player has its own
  sound owner, status and open outputs (`audio/players.rs`), and its own DLNA renderer. The main volume
  of older settings files becomes a group of the outputs that were on. Phones, the TV link and the old
  page's volume use the player that phones play on. MQTT has a volume per group. The web API has
  `/api/groups`, `/api/players/{id}/volume` and `/api/phones/player`.
- **The new page** (`web/index.html`) from the mockup replaces both old pages; `/tv` leads to it. Not
  in it yet: the screen parts (Use for, Video, photos), "Disable" for a TV or receiver (it has Remove,
  as before) and Stop. Home shows the TV and receiver of a player's HDMI port once an output has
  played there: the port is matched by the HDMI address the output learned from the receiver or TV.
  An HDMI port that no output is matched to has a panel of its own in Outputs.
- **The TV and receiver of each player.** An HDMI port belongs to the player with an output on it,
  else to the player that phones play on (see the [glossary](../GLOSSARY.md)). The port's TV volume
  keys and the volume the TV shows are that player's, and its rules ("turn the receiver on when
  playback starts") follow that player's playback. TV remote keys still reach only a phone.
- **SSDP goodbye.** A renderer whose player is removed, or whose id changes, sends `ssdp:byebye`
  at once, and a new one `ssdp:alive`. All renderers say goodbye when MediaDeck stops.
- **One MQTT connection** (`mqtt/hub.rs`). The sound and each HDMI port are parts of it and get the
  messages of their own subscriptions. Its last will marks the board offline. Every Home Assistant
  entity of a port lists that topic first, then the port's own availability, which the port sets
  offline when it stops; peers still read the port's topic. If MediaDeck crashes, a port's own
  topic stays "online", but its entities still go unavailable through the board's topic.

Still open:

- **Disable a TV or receiver** (saved, so it stays disabled after a restart), in place of Remove.

Target shape ([ADR 0001](adr/0001-layers-and-module-handles.md)): micro-modules, each with
one handle and black-box tests, and hardware behind real and fake adapters.

| Micro-module | Does | Adapter |
| --- | --- | --- |
| `settings` | Loads, checks and saves all settings; reads the environment once | Files |
| `core` | Decides who plays what on which player | None (pure) |
| `bluetooth` | Pairing window, phone list, Bluetooth name | BlueZ D-Bus |
| `a2dp` | Phone audio in, decoded to PCM (SBC) | BlueZ transport |
| `outputs` | Plays PCM on one device: volume, delay, keep HDMI on | ALSA |
| `groups` | Plays one stream on several outputs in sync | `outputs` |
| `dlna` | Media renderer and discovery | UDP, HTTP |
| `cec` | TV and receiver control: bus, device list, commands | `/dev/cec*` |
| `keys` | Phone remote keys | evdev |
| `video` | Shows photos and plays video | GStreamer |
| `checks` | Finds setup problems | D-Bus, `/proc`, `/sys` |
| `mqtt` | Home Assistant entities and commands, built on `core` | Broker |
| `web` | The web page and its API, built on `core` | HTTP |

Integration tests run the whole app and use it through `web` and `mqtt`; with fake adapters, they
can also play a phone and switch a TV.

## Phases

Each phase ends in something that works. Stop after phase 0 if its gate fails.

### 0. Test the board (no product code)

Stop any desktop first. Put `photo.jpg`, `1080p-h264.mp4` and `2160p-hevc.mp4` in `~/hdmi-test`.

```sh
uname -r; ls -l /dev/dri /dev/media* /dev/video* /dev/cec*; cat /proc/asound/cards
for c in /sys/class/drm/card*-HDMI*; do echo "$c $(cat "$c/status")"; done
cat /etc/os-release

docker run --rm -it --name hdmi-test --device-cgroup-rule='c *:* rmw' -v /dev:/dev \
  -v ~/hdmi-test:/test:ro debian:trixie-slim bash
# in the container
apt-get update && apt-get install -y --no-install-recommends gstreamer1.0-tools \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav \
  gstreamer1.0-alsa
gst-inspect-1.0 | grep -iE 'v4l2|va|kms'       # hardware decoders the kernel offers
gst-launch-1.0 filesrc location=/test/photo.jpg ! jpegdec ! imagefreeze ! videoconvert ! kmssink
gst-launch-1.0 -v playbin3 uri=file:///test/1080p-h264.mp4 video-sink=kmssink \
  audio-sink="alsasink device=<HDMI device>"
```

| # | Test | Pass |
| --- | --- | --- |
| 1 | Photo from the container | Visible on the TV, no desktop, no `--privileged` |
| 2 | Photo stays while MediaDeck plays music on the same HDMI port | 30 minutes without a dropout |
| 3 | Start and stop the player while music plays | Note whether the sound drops |
| 4 | 1080p video with sound | No visible stutter, lips in sync; note the decoder `-v` shows |
| 5 | 4K H.265 video | Note the decoder, CPU use and dropped frames; may fail |
| 6 | TV off and on again during the photo | Picture returns, or note what is needed |

**Gate:** 1, 2 and 4 pass. If 2 fails, music and photos cannot share the port, and this plan
changes.

### 1. One app, with audio groups

- New `mediadeck` repository: one Cargo workspace with both apps and their git history.
- Merge the duplicates: `config`, `mqtt`, `bluez`, `web`, `privilege`, `net`. One pairing agent.
- Replace the speaker's `Source` with the core state machine. Write its rule tests first.
- Groups: several `OutputGroup`s at once, the group dialog and levels, "Phones play on".
- Read both old config files at first start. Keep the Home Assistant entity ids.
- One web page, from the approved mockup, with the screen parts hidden.

**Done when:** a host with both old apps moves to the new one, and its phones, settings and
automations still work. All existing tests pass.

### 2. Photos and video

- Player child process on GStreamer: start, control, restart after a crash or a hang.
- DLNA: the player with the screen accepts photos and video as well as music.
- "Play on TV" over MQTT. HDMI-CEC sessions for the TV.
- GStreamer in the one image. Measure its size.

**Done when:** a photo and a 1080p video play from Home Assistant and from a phone app, every
row of the rules table works on the board, and killing the player does not stop the music.

### 3. Hardware decoding on more boards

- Test on the ROCK 5B+, a Raspberry Pi and an Intel PC. Pass the video devices in the compose file
  and the Home Assistant app.
- The System page shows the decoder in use, and why video is software-decoded when it is.

**Done when:** a 4K H.265 video plays without visible stutter wherever the kernel has a decoder for it.

### 4. Release and move users

- App store entry and Home Assistant app. The old apps get a "moved to" note and security fixes
  only, then are retired.

### Later

Plugins, with Immich first; FCast; AirPlay through UxPlay; a web page mode in its own container (Chromium in Cage); video
sound on every output, by giving the player a PulseAudio socket into the mixer; Bluetooth delay
reporting, so a video playing on the phone matches the speaker.

## Risks

| Risk | Answer |
| --- | --- |
| Photo and music disturb each other on HDMI | Tested first, in phase 0 |
| A board's kernel has no video decoder driver | Software decoding; the System page says so |
| GStreamer makes the image about 100 MB bigger | One image for everyone; nothing to choose or install |
| A desktop already uses the display | Detect it, explain it on the web page, leave the screen part off |
| The merge breaks existing installs | Groups are the only new feature of phase 1, and one group is the default; the old apps stay installable |
| The container has more rights than each old app | Drop root at start; parts that are off open no devices |

## Open questions

1. Which OS and kernel does the ROCK 5B+ run? It decides whether its video is hardware-decoded.
2. Do the old apps have other users? If not, phase 1 can skip the config import.
