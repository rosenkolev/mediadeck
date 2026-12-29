# Configuration

Change settings on the web page (`http://<host>:8780`). They are saved in
`/data/settings.json`. Environment variables override some of them at start and are never
written to the file. A few rare settings (quirks, key maps, timing) are in the file only:
edit it, then restart MediaDeck.

The web page's JSON API serves the web page only. Home Assistant and scripts use MQTT (see
[Home Assistant](home-assistant.md)).

## Modules

Each part of MediaDeck is a Module with a switch in **Settings > Modules**. A Module that is
off opens no device and its parts of the page are hidden.

| Key | Default | Module |
| --- | --- | --- |
| `bluetooth.enabled` | `true` | Phones play here and pair |
| `audio.enabled` | `true` | Sound cards: the outputs play |
| `dlna.enabled` | `true` | A DLNA player per player, for Home Assistant and Music Assistant |
| `cec.enabled` | `true` | TV and receiver control over HDMI-CEC, on every HDMI port |
| `display.enabled` | `true` | Photos and video on the output set to "Video & Audio" |
| `mqtt.enabled` | `true` | Home Assistant entities over MQTT |

## Settings

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | the board model | Name on phones, in Home Assistant and (first 14 characters) in the TV's input list |
| `web.port` | `8780` | Port of the web page, the API and the DLNA players |
| `web.allowed_hosts` | `[]` | Host names the web page may be opened with, besides IP addresses, `localhost` and `*.local` |
| `bluetooth.adapter` | `hci0` | Bluetooth adapter. Use `hci1` for a USB dongle next to a built-in adapter |
| `bluetooth.agent` | `auto` | Pairing agent. `auto`: the default agent only while the pairing window is open, or when no other program has one. `default`: always. `passive`: never; another program on this host pairs devices |
| `bluetooth.restart_adapter` | `false` | Switch the adapter off and on before pairing. Helps some Realtek adapters that stop taking connections, but cuts Bluetooth for every program on the host for 2 s |
| `bluetooth.pairing_window_secs` | `120` | How long MediaDeck stays visible after **Pair new phone** |
| `bluetooth.max_bitpool` | `35` | Highest SBC quality offered to phones: 35 = Wi-Fi friendly, 53 = best quality |
| `bluetooth.multipoint` | `true` | Two phones connected at once; the one that plays last wins |
| `bluetooth.reconnect_on_start` | `true` | Reconnect the last phone after a restart |
| `keys.enabled` | `true` | Phone keys: Bluetooth keyboards and remotes control the TV |
| `keys.target` | `tv` | Device that gets the keys: a device id, or `source` for the current source |
| `keys.devices` | `[]` | More input devices by Bluetooth address |
| `keys.keymap` | `{}` | evdev key name to CEC key name, for example `{"KEY_F1": "red"}` |
| `audio.outputs` | the `default` device | Sound outputs, see below |
| `audio.groups` | `[]` | Audio groups: outputs that play the same sound in sync |
| `audio.phones_play_on` | the first player | The player phones play on |
| `audio.latency_ms` | `200` | Buffer in milliseconds, 40–1000. Larger survives Wi-Fi and radio gaps better |
| `audio.max_volume` | `100` | Highest volume any source can set |
| `audio.resume_bluetooth` | `true` | Resume the phone after Home Assistant or DLNA playback ends |
| `audio.restore_default_volumes` | `true` | Reset volumes to their defaults when playback starts after 5 minutes of silence |
| `audio.keep_hdmi_on` | `false` | Keep enabled HDMI outputs on when the receiver or TV drops the connection; see [Keep HDMI on](troubleshooting.md#keep-hdmi-on) |
| `mqtt.host`, `mqtt.port` | `localhost`, `1883` | MQTT broker |
| `mqtt.username`, `mqtt.password` | empty | Broker login |
| `mqtt.discovery_prefix` | `homeassistant` | Home Assistant discovery prefix |

### Outputs

| Field | Meaning |
| --- | --- |
| `device` | ALSA device, for example `plughw:CARD=rockchipes8316,DEV=0`. The page lists the devices it finds |
| `name` | Name on the page and in Home Assistant |
| `enabled` | Play on this output |
| `volume` | Its volume when it plays alone, its level when it is in a group |
| `default_volume` | Volume at start, and after a long pause (see `restore_default_volumes`) |
| `delay_ms` | Extra delay, to line up with a slower output such as a TV |
| `mixer` | Empty: software volume. `auto` or a control name (such as `DAC`): the card's hardware mixer |
| `use_for` | `audio`: sound only. `video`: photos and video show on its screen and its sound plays here (one output at most). `control`: plays nothing, only its TV or receiver is controlled |
| `lip_sync_ms` | The output set to `video`: its videos' sound plays this much later than the picture, -1000 to 1000 (negative: earlier). From the next video |
| `share` | Share the card with other programs through ALSA dmix, instead of holding it while it plays and for 10 s after. Only for a card's device (`hw:` or `plughw:`) |

A video's sound plays on every output of the player that the `video` output is in: the output
alone, or its whole group, with that player's volume. The picture waits for the sound by
`latency_ms` and the output's `delay_ms`, so `lip_sync_ms` only has to make up for the TV.

A shared card mixes with programs on the host and in other containers when they use ALSA dmix
too, and MediaDeck has the host's shared memory (`ipc: host`, as in
[compose.yaml](../deploy/compose.yaml)). The host's programs must let others join: put
`defaults.pcm.ipc_perm 0666` in the host's `/etc/asound.conf`, as the image does.

Only plain ALSA device and mixer names are accepted; ALSA configuration strings, which could
run programs, are refused.

### HDMI ports

`tv` holds the HDMI-CEC settings of each HDMI port, by the port's hardware key (for example
`fde80000.hdmi`), so a port keeps its settings and Home Assistant entities when the kernel
numbers the adapters differently.

| Field | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Use this port. A port that is off is still shown and can be turned on again |
| `device_type` | `playback` | How the board shows up on the bus: `playback`, `recorder` or `tuner` |
| `physical_address` | empty | For adapters that take one from software (no EDID), for example `2.0.0.0` |
| `audio_system` | `false` | Act as the sound system: the TV mutes its speakers and sends its volume keys to MediaDeck. Only without a receiver |
| `report_events` | `true` | Publish keys, power and input changes over MQTT. Off: only the state |
| `mqtt_controls` | `true` | Offer switches, buttons and selects to Home Assistant. Off: read-only entities |
| `monitor_all` | `false` | Also see messages between other devices. Needs `NET_ADMIN` and driver support |
| `allow_raw` | `false` | Allow raw CEC frames over HTTP, for debugging |
| `power_poll_secs` | `30` | How often power, and a receiver's volume, are asked for |
| `power_poll` | `["tv", "audio"]` | Devices whose power is asked for |
| `settle_secs` | `10` | After a session's command, changes on that device count as its side effects |
| `key_buttons` | arrows, OK, back, home | Remote keys offered as Home Assistant buttons |
| `quirks` | `{}` | Overrides per vendor id, for example `{"0000F0": {"min_gap_ms": 400}}` |
| `disabled` | `[]` | Devices turned off with **Disable**, such as `["audio"]`: not on Home, in Activities or in Home Assistant |

## Activities and Rules

An **Activity** is a named state of the TVs and receivers: **Music** (the receiver plays the
board without waking the TV) and **All off** are built in. Start one on Home, from Home
Assistant (the **Activity** select) or with a Rule. Starting another one ends the one before;
ending one puts back what it changed, except **All off**, which leaves things off.

**Settings > Activities** adds your own: a name and, for each TV or receiver, its power, the
input the TV shows, and whether the receiver plays the board's sound. They are saved in
`activities.own`, up to 20.

A **Rule** starts or ends an Activity when something happens, after an optional delay:

| Event | Optional filter |
| --- | --- |
| Playback starts, Playback stops | The player, and the source (Bluetooth, network or video) |
| A phone connects, A phone disconnects | |
| A key on the TV remote | The key |

A Rule that still waits is cancelled by the opposite event: "end Music 10 minutes after
playback stops" does nothing when playback starts again within those 10 minutes. Rules are
saved in `activities.rules`, up to 50. Removing an Activity removes its Rules.

**Connections** show which device is plugged into which. HDMI connections are found from the
HDMI addresses. Optical, coaxial and analog cables can't be found: draw them in **System >
Connections** (`activities.connections`, up to 32).

## Environment variables

`BT_OUTPUT` applies on the first start only, then the page owns the outputs. The others apply
on every start.

| Variable | Meaning |
| --- | --- |
| `BT_OUTPUT` | Outputs, separated by `;` (device names contain commas) (first start) |
| `BT_ADAPTER` | Bluetooth adapter |
| `HTTP_PORT` | Web page port |
| `WEB_PASSWORD` | Password for the web page; empty: none. As a Home Assistant app, the `web_password` option |
| `MQTT_HOST` | MQTT broker; setting it turns MQTT on |
| `MQTT_PORT`, `MQTT_USERNAME`, `MQTT_PASSWORD` | MQTT login |
| `MQTT_ENABLED` | `false` turns MQTT off; the page can't turn it on then |
| `ADVERTISE_IP` | Address announced to DLNA controllers, when the automatic choice is wrong |
| `HDMI_PORT_ID` | Fixed id of the first HDMI port, to keep its Home Assistant entities after a reinstall with an empty data folder |
| `INPUT_GID` | The host's `input` group id, so phone keys work for phones that connect after start |
| `DATA_DIR` | Data folder (default `/data`) |
| `PUID`, `PGID` | User and group MediaDeck runs as (default: the data folder's owner, else 1000) |
| `RUN_AS_ROOT` | `1`: stay root (see [Runs as root](troubleshooting.md#runs-as-root)) |
| `RUST_LOG` | Log level: `error`, `warn`, `info` (default) or `debug` (shows every CEC frame) |

## Data folder

| File | Content |
| --- | --- |
| `settings.json` | All settings, readable only by its owner (it holds the MQTT password) |
| `audio/uid` | The board's id, which the sound's Home Assistant entities and MQTT topics are named by |
| `audio/links.json` | Per HDMI port: whether the TV's remote and volume keys control the music |
| `audio/last_device` | The phone that played last, to connect again at start |
| `audio/hdmi.json` | Learned EDIDs for [Keep HDMI on](troubleshooting.md#keep-hdmi-on) |
| `cec/<port>/uid` | The port's id, which its Home Assistant entities are named by |
| `cec/<port>/devices.json` | TVs and receivers: ids, names, capabilities, learned inputs |
| `cec/<port>/sessions.json` | Running sessions and Activities, and the values they put back |
