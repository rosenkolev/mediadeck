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

**Not in version 1:** Immich (see [Modules and Plugins](#modules-and-plugins)), Chromecast, AirPlay, FCast, Miracast, web pages on the TV (ImmichFrame, Home
Assistant dashboards), video sound on the jack, and more than one screen.

## Design

One Rust process, with a GStreamer player as a child process.

```text
Sources                    core                        Outputs
Bluetooth, DLNA,     ->    who has the sound?     ->   sound cards (ALSA)
(HDMI in, Plugins)         who has the picture?   ->   player -> HDMI
                           Rules                  ->   Device controls: HDMI-CEC
Integrations: MQTT   <->   state and actions      <->  web page
```

- **Everything around the core is a Module** that can be turned on and off (see
  [Modules and Plugins](#modules-and-plugins)).
- **A Source** offers a stream: sound, picture or both. It does not know the other Sources.
- **The core** owns the rules below. It is one state machine, tested without hardware.
- **The video player is separate** because it decodes files from the network with large C libraries.
  It can crash or hang; the core restarts it and the music goes on.
- **GStreamer, not mpv:** it picks the best decoder the kernel offers by itself (V4L2 stateless and
  stateful decoders on Rockchip, Allwinner, MediaTek, Raspberry Pi and Amlogic; VA-API on Intel and
  AMD), and falls back to software. Upstream FFmpeg has no V4L2 stateless decoders yet. It ships in
  the one image: nothing to install on the host, about 100 MB more.
- **Built-in Modules** run as tasks on the one control thread. A Module restarts after an error;
  a panic stays `abort` and Docker restarts the app ([ADR 0003](adr/0003-modules-and-plugins.md)).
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

### Modules and Plugins

Decided on 2026-12-29 ([ADR 0003](adr/0003-modules-and-plugins.md)); words in the
[glossary](../GLOSSARY.md). The design leaves room for HDMI in, DisplayPort, an equalizer,
transcoding, an HTTP API and photo Plugins such as Immich or Google Photos. None of them is built
until it is needed.

- **A Module** is one part that is turned on and off on its own, at once and without a restart. A
  Module that is off has no task and no memory, and its Home Assistant entities show as
  unavailable. They are not removed, so automations keep working when it comes back.
- **Modules talk to the core in messages.** A Module's calls, Contributions, state and events are
  plain data types (serde), sent over in-process channels, with no closures or references across
  the boundary. They are the same messages a Plugin will send over its pipe, so loading Plugins
  later only adds a transport (see [Plugins](#plugins)).
- **Ids never change by themselves.** Every Device and Contribution keeps a stable id, as the
  HDMI-CEC gateway already does for devices: a fingerprint saved the first time it is seen, never
  removed by itself, and gone only through "Forget".
- **A Module registers Contributions** when it starts: Sources, Outputs, Device controls,
  Triggers, Integrations, Effects, Converters, its settings and its page parts. One Module can
  register several. Bluetooth, for example, gives a Source, a Trigger (phone keys) and later an
  Output (a Bluetooth speaker).
- **A Module is a backend, not a connector.** "Sound cards" (ALSA) is one Module; the jack, optical,
  a USB card and HDMI sound are its Outputs, each turned on and off as today. A board with other
  connectors needs no new code. One HDMI connector shows up in three Modules: Sound cards (sound),
  Display (picture, later) and HDMI-CEC (control). The page shows them together.
- **No Module requires another.** A Module uses what the others contribute, through the core, when
  they are there. A feature that needs a Module that is off disappears, with "needs HDMI-CEC" next to
  its setting. One exception: a Source that is on while no Output is on is a setup problem in System.
- **Rules live in the core, as data.** "TV volume keys change the Port's player" and "phone keys
  go to the TV" are core Rules over Triggers and Device controls, not code inside the audio part.
  The user's own Rules are edited in Settings > Activities.
- **Discovery is shared.** The core runs one watcher per kind: kernel device events (a netlink
  socket, no libudev), D-Bus (BlueZ) and the network (mDNS and SSDP, started only when a Module asks).
  A Module states what it looks for and gets *found* and *lost* events. `/dev/cec1` becomes an HDMI
  port, and a USB card plugged in later becomes an Output without a restart. This replaces the
  start-time scans and the 3 s input-device check.
- **On by default:** hardware Modules when their hardware is found ("not found" in System
  otherwise), DLNA and MQTT (it connects once a broker is set). A Plugin is off until the user turns it on. On
  upgrade, `dlna.enabled` and `mqtt.enabled` carry over.
- **Settings:** each Module's settings sit under its own key in the one settings file, Plugins'
  too, so a backup holds everything.
- **Web page:** the sections stay organized by task. A Module adds parts to set places: a card in
  Settings, rows in Outputs, controls on Home, checks in System. It gets a section of its own only
  when it is big, such as a photo library. Built-in Modules ship their own Lit parts. A Plugin
  describes its settings and controls as data, and the page draws them with the shared controls, so
  it needs no web code. The page loads a Module's parts only while the Module is on.

### Activities, Devices and Connections

Decided on 2026-12-29 ([ADR 0004](adr/0004-activities-and-scope.md)). This is what makes MediaDeck
a home-theater controller and not only a media endpoint. Built after the current Module work.

- **An Activity** is a named target state: "Music", "Watch Android box", "Photo frame". It says
  which Devices are on and on which input, which Source plays on which Player, and who gets the
  volume keys. Switching changes only what differs, so nothing goes off and on again. Rules start
  Activities ("a phone starts playing → Music"). "Turn the receiver on when music plays" becomes
  the built-in Music Activity.
- **An Activity is a Session underneath.** It uses the HDMI-CEC gateway's rules for "change, then
  restore" (its design, section 3.7, now in `cec/session.rs`). It saves only what it touches and
  allows a settle window. A field someone else changes is taken over and not restored. Values are
  read again before restoring, restored in reverse order, and the TV is never woken while
  restoring. Two Sessions can share a field, and Sessions survive a restart. Ending an Activity
  puts back what it changed. "All off" is a built-in Activity of its own.
- **Devices** take one set of commands: power, input, volume, mute, transport and navigation keys.
  Each Device control says which commands it serves, and whether the Device's state is **reported**
  (CEC, IP, ADB) or **assumed** (IR, RF: MediaDeck remembers what it last sent). A Device has warm-up
  delays, and the page offers "fix state" when an assumed state is wrong. Linking two Modules' views
  of the same Device ("same as…") comes with the second Module that controls Devices.
- **One command interface for every Device control,** taken from the gateway's command envelope
  (section 3.6). Targets run in order, and fields inside a target in a fixed order (power, source,
  input, volume, keys). Each field gets its own result: `ok` when the Device took it, `confirmed`
  when the new value was read back (never for IR). Only fields that are safe to repeat are sent
  again, never toggles or keys. Later fields wait for power to settle, each Device has its own
  queue, and the error words are the same everywhere. Capabilities are added as they are seen and
  removed only when the Device says it lacks them.
- **Quirks per Device control Module,** as the gateway's vendor table: overridable in the
  settings, shown on the page, and named in the log when one changes what happens. Warm-up delays
  and the gap between commands come from them.
- **Every state change and Trigger carries its origin** (who did it), so a Session can tell its
  own changes from someone else's.
- **Connections** form a graph of the board's connectors and the Devices' inputs and outputs:
  "Android box HDMI → Receiver HDMI 2 → TV HDMI 1 (ARC)", "board optical → amplifier". Activities
  follow it to pick inputs. For HDMI, CEC physical addresses fill it in by themselves; the rest the
  user draws once on the page.
- **Triggers** are things that happen: a remote key (IR receiver, CEC, Bluetooth keyboard), a
  sensor, a button on the 40-pin header. Rules and Activities react to them.
- **Ways to control a Device:** HDMI-CEC; IR through the kernel (`/dev/lirc*` from the `gpio-ir`
  and `gpio-ir-tx` overlays, or a USB IR dongle), sending and receiving, as a built-in Module; RF at
  433 MHz through an external bridge (ESPHome, RFLink, Broadlink) as a Plugin, because Linux user
  space cannot keep its timing; ADB for Android boxes, IP control for receivers (Denon/Marantz,
  Onkyo, Yamaha), RS-232 and Wake-on-LAN as Plugins; Bluetooth HID out (the board as a keyboard) as
  a later Contribution of the Bluetooth Module.
- **Scope:** MediaDeck owns what needs local hardware (Bluetooth, sound cards, HDMI out and in,
  CEC, IR, USB) and the Activities over it, and shows everything in Home Assistant. It is not a
  general automation hub: IP-controlled Devices come in as Plugins only so they can take part in
  Activities.

### Sharing the board with other programs

Decided on 2026-12-29 ([ADR 0005](adr/0005-good-neighbour.md)). MediaDeck often runs next to Home
Assistant and must never make it or another service fail. It never takes a device or a setting
from another program. It never changes something that affects the whole host unless the user
turned that option on. It holds shared devices only while using them, and leaves them usable after
a stop or a crash.

- **Bluetooth.** "Restart the adapter before pairing (helps some Realtek adapters)" becomes a
  setting, off by default. The pairing agent gets an **auto** value, the default: be the default
  agent only while the pairing window is open, or when no other program has one. BlueZ makes the
  first agent registered the default one, keeps the one that had the role behind the one that
  takes it, and gives it back when that one steps down. The PulseAudio hint offers a second
  adapter for MediaDeck, or turning the module off, instead of "remove the module". When another program scans
  for BLE devices on the same adapter, System hints that sound may stutter and suggests a second
  adapter (a USB dongle) for MediaDeck or for Home Assistant.
- **HDMI-CEC.** When a port's logical addresses are already set by another program (another OSD
  name and type than we saved), or exclusive follower mode answers EBUSY, the port shows "used by
  another program (for example Home Assistant's HDMI-CEC)". It stays off, nothing is cleared, and
  it is checked again every minute. The help text suggests MediaDeck's own HDMI-CEC entities in
  Home Assistant instead of its libcec integration on the same port, since one adapter can't serve
  two followers.
- **Sound cards.** A busy Output is skipped, reported and checked again, and the rest of its Group
  keeps playing; MediaDeck never stops another program's stream. Each Output gets **Share with
  other programs** (ALSA dmix: a little more CPU and delay, a fixed rate), off by default. An
  Output still plays silence for 10 s after its sound stops, against pops and because DLNA stops
  between songs. Another program waits at most that long, and "Share with other programs" is the
  fix when that is too long.
- **Discovery only listens.** The D-Bus watcher never starts a Bluetooth scan: Wi-Fi and Bluetooth
  often share one radio, and Home Assistant may be using it.
- **Plugins** run at `nice 10`, never with real-time priority, with a memory limit (`RLIMIT_AS`,
  256 MB by default, which `plugin.toml` can raise).

### Plugins

**Designed, not built.** Everything up to the loader is ready: the Module messages are the Plugin
protocol's messages, and built-in Modules use them in the process. What is not built yet:
starting Plugin processes, the JSON-RPC transport, the folder scan and installing. It gets built
when a real need can't be met by a built-in Module, such as something users must add privately
(a cloud service with their own keys) or several outside authors asking. Immich is the first
candidate (photos when nothing else is on screen).

Why wait: systems with a small team keep their modules built in (Music Assistant, moOde,
Snapcast, LibreELEC). Plugin systems pay off only with many outside authors (Homebridge,
Terraform). Plugins loaded into the process break on major versions (Jellyfin 10.9, Volumio 3,
Home Assistant custom components). A public API is a promise kept for every release after it.

When built:

- A Plugin is an archive in `/data/plugins/`: `plugin.toml` (id, name, version, protocol version)
  and one static musl executable per CPU (`x86_64`, `aarch64`, the image's two). MediaDeck lists it
  as found and starts the file that matches its own CPU. "No build for this CPU" or an unknown
  protocol version shows in System. Upload and a catalog on the page come later.
- It runs as a child process and talks JSON-RPC 2.0 over stdin/stdout, as LSP and MCP do. An
  `initialize` call agrees on the protocol version and on what each side supports. The Plugin logs
  on stderr, and MediaDeck pings it every 30 s; no answer counts as hung. It gets the same calls as
  a built-in Module: settings, on and off, and the actions from its page parts. It sends back
  Contributions, state and events. Its settings are described with JSON Schema, as in Homebridge's
  `config.schema.json`.
- **Streams never go through the messages.** A picture or a video is a URL or a file. A stream that
  a Plugin changes (a Converter) gets its own pipe, and the call that opens it names the format in
  and out. Raw video frames need a later protocol version. **Effects on live sound are built in**,
  not Plugins: a pipe adds delay and two context switches per buffer. LV2 or LADSPA hosting may
  come later.
- It restarts up to 3 times within a few minutes, then shows as failed in System, with its last log
  lines, until it is turned on again. It is not sandboxed, so the page says to install only Plugins
  you trust.
- The SDK crate gives the same `Module` trait and a `run` function, without tokio, so a small Plugin
  takes about 1 MB on disk and in memory.

### What is built now

Bluetooth, DLNA, Sound cards, HDMI-CEC, Display and MQTT are Modules: each has its switch, its settings
key, its Contributions and its page parts, and the host talks to it in messages (done, see
[Code](#code)). The kernel device watcher is built. Not built yet:

- the Plugin loader
- Effects and Converters
- HDMI in
- the D-Bus and network watchers. BlueZ's own signals and SSDP still serve Bluetooth and DLNA.
- a new HDMI-CEC adapter while MediaDeck runs: it becomes a port after a restart. An adapter
  that was there at start and comes back is opened again at once.

Activities, Rules, Triggers and drawn Connections are built (see [Code](#code)). Each Module has its own
folder and is registered in one place, so a cargo feature could later leave one out. There is one
image, with no features for now.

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
- **The HDMI ports behind their handle.** The fields of `cec::port::HdmiPort` are private to `cec`.
  The web, MQTT, phone keys and start-up code use its methods (`state`, `catalog`,
  `rename_device`, `forget_device`, `key_targets`, ...). What only the MQTT side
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
- **The new page** (`web/index.html`) from the mockup replaces both old pages; `/tv` leads to it.
  Each output has "Use for" (Audio, Video & Audio, Control only). Home shows what the screen shows,
  with Pause, Resume and Stop. A TV or receiver can be disabled: it leaves Home, Activities and Home
  Assistant until it is enabled again, and this is saved. Home shows the TV and receiver of a player's HDMI port once an output has
  played there: the port is matched by the HDMI address the output learned from the receiver or TV.
  An HDMI port that no output is matched to has a panel of its own in Outputs.
- **The TV and receiver of each player.** An HDMI port belongs to the player with an output on it,
  else to the player that phones play on (see the [glossary](../GLOSSARY.md)). The port's TV volume
  keys and the volume the TV shows are that player's, and its rules ("turn the receiver on when
  playback starts") follow that player's playback. TV remote keys still reach only a phone.
- **Photos and video** (`domain/screen.rs`, `application/screen.rs`, `display/`). The screen
  belongs to the output set to "Video & Audio". `mediadeck-player`, a second binary built with the
  cargo feature `video`, runs GStreamer and takes JSON lines on stdin; MediaDeck never links
  GStreamer. A photo never takes the sound. A video with sound takes the sound of its player and
  pauses the phone, which resumes afterwards; a phone that plays takes the sound back and the video
  waits, black, until Resume. The TV is turned on and switched to the board (HDMI-CEC session
  "display/screen") and put back when the screen stops. The player is started again after a crash
  or a hang (no answer to a ping for 45 s), with a growing wait. DLNA renderers whose player has
  the screen take photos and video; Home Assistant sends a URL to `{base}/cmd/screen`. The tests
  use `FakePlayer`; `tests/player.rs` runs the real player with GStreamer's fake sinks. On the
  vendor kernel (6.1) video is software-decoded.
- **SSDP goodbye.** A renderer whose player is removed, or whose id changes, sends `ssdp:byebye`
  at once, and a new one `ssdp:alive`. All renderers say goodbye when MediaDeck stops.
- **One MQTT connection** (`mqtt/hub.rs`). The sound and each HDMI port are parts of it and get the
  messages of their own subscriptions. Its last will marks the board offline. Every Home Assistant
  entity of a port lists that topic first, then the port's own availability, which the port sets
  offline when it stops; other programs still read the port's topic. If MediaDeck crashes, a port's own
  topic stays "online", but its entities still go unavailable through the board's topic.
- **Modules** ([ADR 0003](adr/0003-modules-and-plugins.md)). Bluetooth, Sound cards, DLNA,
  HDMI-CEC, Display and MQTT each have a switch under their own settings key (`bluetooth.enabled`,
  `audio.enabled`, `dlna.enabled`, `cec.enabled`, `display.enabled`, `mqtt.enabled`), and start
  or stop at once.
  The host (`application/modules.rs`) gives each Module a supervisor. It sends `Stop` and
  `Settings` as messages, cuts off a Module that doesn't stop within 3 s, restarts one after an
  error, and marks it failed after 3 errors in 5 minutes until it is turned off and on. It also
  starts a Module again when its connection settings change (Bluetooth adapter, quality or pairing agent, the
  MQTT broker). The page has a Modules card in Settings and Module states in System; the API is
  `GET`/`PUT /api/modules`, with each Module's state in `/api/state`. Turning MQTT off publishes
  "offline", so Home Assistant entities show as unavailable and stay. A Module's own entities list
  its running state (`modules` in the sound's state) as a second availability. DLNA's routes answer 404
  while it is off. Sound cards off closes every card and reports that Sources play on nothing.
- **Contributions and page parts.** A running Module lists what it adds: Bluetooth a Source
  (phones) and a Trigger (phone keys), Sound cards an Output per output that is on, DLNA a Source
  per player, HDMI-CEC a Device control and a Trigger (TV remote) per port, MQTT an Integration.
  Each Module also names its page parts: a section of the menu (Phones for Bluetooth) or a card in
  Settings. `/api/state` lists both with each Module, and the page hides a Module's parts while
  it is off. Its switch's hint comes from the board too.
- **Discovery** (`application/discovery.rs`). One watcher reads the kernel's device events from
  a netlink socket (`infrastructure/uevents.rs`, no libudev). The kernel sends them only to the
  host's network namespace, so they arrive with host networking; without it the parts keep their
  timers. Phone keys open a keyboard when it appears, instead of looking every 3 s. A sound card
  plugged in or out is checked at once. An HDMI-CEC port whose adapter comes back opens it at
  once. `FakeKeyboards` reports its keyboards the same way, so the whole-app tests use events.
- **Activities, first slice** ([ADR 0004](adr/0004-activities-and-scope.md)). The rules are in
  `domain/activities.rs`, the workflow in `application/activities.rs`, behind a `DeviceControls`
  port; the HDMI ports serve it (`cec/activities.rs`). Two built-in Activities over the TVs and
  receivers HDMI-CEC finds: **Music** (on each port, the receiver plays the board without waking
  the TV; with no receiver, the TV turns on and shows the board) and **All off** (every TV and
  receiver to standby). Each runs as an HDMI port Session owned by `activities`, so it saves what it
  changes and survives a restart; which one runs is read back from the Sessions. Switching starts
  the new one first, then ends the old one: what both hold is never put back in between. Ending
  one puts back what it changed; ending All off leaves things off. Devices list their state as
  reported (HDMI-CEC); Connections come from HDMI physical addresses. `/api/state` has
  `activities` (list, Devices, Connections), and `POST /api/activities/{id}/start` or `/end`
  runs them. Home has a row of Activities; System shows the Connections.
- **Activities, the rest.** The user's own Activities (`activities.own`, up to 20): a name and,
  per TV or receiver, its power, the TV's input and the receiver's system audio, edited in
  Settings > Activities. **Rules** (`domain/rules.rs`, `activities.rules`, up to 50) start or
  end an Activity when playback starts or stops, a phone connects or disconnects, or a TV
  remote key is pressed, filtered by player, source or key, after a delay of up to a day. The
  sound and the HDMI ports publish these Triggers to one hub (`application/triggers.rs`), and
  `follow_rules` runs the Rules; the opposite event cancels a Rule that still waits. Removing an
  Activity removes its Rules. Optical, coaxial and analog cables the user draws in System >
  Connections (`activities.connections`, up to 32) show next to the HDMI ones. Home Assistant
  has an **Activity** select (`mqtt/activities.rs`): None and every Activity. The API is
  `GET`/`PUT /api/activities/own`, `/rules` and `/connections`. Designed, not built: Device
  controls over IR, ADB, IP and RF, which need hardware or a second Device control; assumed
  state with "fix state"; "same as…" linking; volume keys that follow the Activity; and
  Activities that follow Connections to pick inputs.
- **Project upkeep.** `SECURITY.md`, `CONTRIBUTING.md`, and user docs: configuration,
  hardware, Home Assistant and troubleshooting. Each setup problem links to its troubleshooting
  section, and `tests/docs.rs` checks that every link has one. `scripts/sandbox.sh` runs
  MediaDeck with Home Assistant and Mosquitto on a board; `sandbox.sh others on` adds Home
  Assistant's Bluetooth integration and a `cec-ctl` user, to check that MediaDeck gives way.
- **Giving way to other programs** ([ADR 0005](adr/0005-good-neighbour.md)). The Bluetooth
  adapter restarts before pairing only when "Restart the adapter before pairing" is on (off by
  default). The pairing agent's **auto** value is the new default. Before claiming a port,
  HDMI-CEC reads its logical addresses: addresses set under another name, or exclusive follower
  mode answering EBUSY, mean another program uses it. The port then shows "used by another
  program", clears nothing, and looks again every minute or when its adapter comes back. The
  `FakeTv` can be held by another program for the tests. The PulseAudio hint suggests unloading
  its module or a second adapter, not removing the package.

Still open:

- **Give way to other programs** ([ADR 0005](adr/0005-good-neighbour.md)): "Share with other
  programs" (dmix) on an Output, and the hint when another program scans for BLE devices on the
  same adapter.
- **Home Assistant app limits:** the Supervisor gives an app no input devices and a fixed device
  list. In the app, phone keys don't work and discovery can't add devices that are plugged in
  later.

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
- The System page shows the decoder in use, and why video is software-decoded when it is (done:
  the player says which decoder GStreamer picked for each video).

**Done when:** a 4K H.265 video plays without visible stutter wherever the kernel has a decoder for it.

### 4. Release and move users

- App store entry and Home Assistant app. The old apps get a "moved to" note and security fixes
  only, then are retired.

### Later

Plugins, with Immich first; a "process" Source that runs a program and reads its sound, as
Snapcast does, for Spotify Connect (librespot) and AirPlay (shairport-sync) without Plugins; FCast; AirPlay through UxPlay; a web page mode in its own container (Chromium in Cage); video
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

1. Which OS and kernel does the ROCK 5B+ run? Answered: Armbian bookworm with the vendor kernel
   6.1, so video is software-decoded until it runs a mainline kernel (7.0 or later).
2. Do the old apps have other users? If not, phase 1 can skip the config import.
