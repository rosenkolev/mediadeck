# Home Assistant

There are two ways in, and you can use both:

- **DLNA players:** a `media_player` entity per player. Home Assistant and Music Assistant
  play to them.
- **MQTT:** switches, sliders, selects and sensors for the sound, the phones, every TV and
  receiver, and the Activities.

## DLNA players

Home Assistant discovers each player by itself, a few minutes after both are running. Add
them in **Settings > Devices & services > DLNA Digital Media Renderer**. Discovery needs the
host network (`network_mode: host`).

A player is an audio group, or an output that is in no group. Each one has play, pause, stop
and volume. Use them for text to speech (`tts.speak`), the media browser and Music Assistant.
When Home Assistant starts playing, a phone that was playing on that player is paused; after
it stops, the phone resumes (setting `audio.resume_bluetooth`).

## MQTT

MediaDeck creates its entities itself, through MQTT discovery. You need an MQTT broker and the
MQTT integration in Home Assistant; nothing else to configure there.

### 1. MQTT broker

**Home Assistant OS:** install the **Mosquitto broker** app and start it. Create a user for
MediaDeck: **Settings > People > Users > Add user**, for example `mediadeck`, with
**Can only log in from the local network** on. The Mosquitto app accepts Home Assistant users.

**Home Assistant in Docker:** run Mosquitto next to it:

```yaml
services:
  mosquitto:
    image: eclipse-mosquitto:2
    container_name: mosquitto
    restart: unless-stopped
    ports:
      - 1883:1883
    volumes:
      - ./mosquitto/config:/mosquitto/config
      - ./mosquitto/data:/mosquitto/data
```

with `./mosquitto/config/mosquitto.conf`:

```text
listener 1883
allow_anonymous false
password_file /mosquitto/config/passwords
persistence true
persistence_location /mosquitto/data/
```

Create the login with
`docker exec -it mosquitto mosquitto_passwd -c /mosquitto/config/passwords mediadeck`, then
`docker restart mosquitto`.

### 2. MQTT integration

**Settings > Devices & services > Add integration > MQTT.** On Home Assistant OS, the
Mosquitto app is found by itself. Otherwise enter the broker's address, port `1883` and the
login.

### 3. Connect MediaDeck

Set `MQTT_HOST` (the address of the machine running Mosquitto), `MQTT_USERNAME` and
`MQTT_PASSWORD` in the compose file, then restart the container. The log shows
`mqtt connected to …`, and **Settings > Devices & services > MQTT > Devices** lists a device
named after MediaDeck, and one per TV or receiver it finds.

**Unavailable** entities mean MediaDeck is offline for MQTT, or the **MQTT** Module is off:
see [Home Assistant entities are missing](troubleshooting.md#home-assistant-entities-are-missing).
The Bluetooth entities (Pairing, Connected phone, the media buttons, Disconnect phone) are also
unavailable while the **Bluetooth** Module is off, and Screen and Screen off while **Display** is
off. The `modules` field of the state says which Modules run.

## Entities

### Sound and phones

All belong to the device named after MediaDeck.

| Entity | Content |
| --- | --- |
| `switch` Pairing | On: visible to new phones for the pairing window |
| `number` Volume | Volume of the player phones play on |
| `number` Volume *group* | Volume of each audio group |
| `switch` Output *name* | Play on this output, one per output |
| `number` Volume *name* | Volume or level of this output |
| `sensor` Source | `idle`, `bluetooth`, `network` or `video` |
| `sensor` Connected phone | Name of the phone that plays, or `none` |
| `sensor` Now playing | Artist and title |
| `button` Play, Pause, Next track, Previous track | Control the phone |
| `button` Disconnect phone | Disconnects the phone that plays |
| `select` Activity | `None`, Music, All off and your own Activities |
| `sensor` Screen | What the screen does: `off`, `black`, `starting`, `photo`, `playing` or `paused`; the title in its `title` attribute |
| `button` Screen off | Stops the photo or video |
| `binary_sensor` Setup problem | On when the setup needs a fix; the `problems` attribute lists them |

### TVs and receivers

Every TV and receiver HDMI-CEC finds is a device of its own, linked to its HDMI port:

| Capability | Entities |
| --- | --- |
| Power | `switch` |
| Source (on the port) | `select` |
| Audio input (learned, on the receiver) | `select` |
| System audio | `switch` |
| Volume | `number` (receivers that accept a level), buttons volume up, down, mute |
| Remote keys out | buttons for the keys in `key_buttons` |
| Remote keys in | `event` entity Remote key |
| Port | `binary_sensor` Setup problem |

Unique ids never change. A device that is unplugged shows as unavailable and comes back with
the same entities. With **Offer device controls over MQTT** off for a port, its devices only
show their state: power is a `binary_sensor`, the source a `sensor`.

## Automations

Start the evening Activity at sunset:

```yaml
automation:
  - alias: Evening music
    triggers:
      - trigger: sun
        event: sunset
    actions:
      - action: select.select_option
        target:
          entity_id: select.mediadeck_activity
        data:
          option: Music
```

A spare remote key runs a scene:

```yaml
automation:
  - alias: Red key starts the movie scene
    triggers:
      - trigger: state
        entity_id: event.lg_tv_remote_key
    conditions:
      - condition: state
        entity_id: event.lg_tv_remote_key
        attribute: event_type
        state: red
    actions:
      - action: scene.turn_on
        target:
          entity_id: scene.movie
```

The TV sends its remote keys only to the active source. Keys arrive while the board is the
active source, or with `monitor_all` on adapters that support it.

Notify when MediaDeck needs attention:

```yaml
automation:
  - alias: MediaDeck needs setup
    triggers:
      - trigger: state
        entity_id: binary_sensor.mediadeck_setup_problem
        to: "on"
        for: "00:02:00"
    actions:
      - action: persistent_notification.create
        data:
          title: MediaDeck
          message: "{{ state_attr('binary_sensor.mediadeck_setup_problem', 'problems') | join(', ') }}"
```

Entity ids follow the names: check them on the device page.

## A photo on the TV

The TV turns on, switches to the board and shows the photo; Stop puts the TV back:

```yaml
action: mqtt.publish
data:
  topic: mediadeck/mediadeck_<id>/cmd/screen
  payload: '{"uri": "http://192.168.1.10:8123/local/holiday.jpg", "title": "Holiday"}'
```

A video with sound pauses the phone and resumes it afterwards. The URL must be `http` or `https`.
The DLNA player of the output set to "Video & Audio" also takes photos and video.

## "Change, then put back" from a script

Rules for MediaDeck's own events are in **Settings > Activities**. A script can also open a
session on one HDMI port: it changes devices, and ending it puts back only what is still as
the session left it. Publish to `mediadeck/mediadeck_tv_<id>/cmd`:

```yaml
action: mqtt.publish
data:
  topic: mediadeck/mediadeck_tv_ab12cd34/cmd
  payload: >-
    {"id": "{{ now().timestamp() }}", "from": "homeassistant", "action": "session.start",
     "session": "movie", "targets": [{"device": "audio", "power": "on", "system_audio": "on"}]}
```

End it with `"action": "session.end", "session": "movie", "restore": true`.

## Topics

The sound's topics are under `mediadeck/mediadeck_<id>/`, each HDMI port's under `mediadeck/mediadeck_tv_<id>/`:

| Topic | Retained | Content |
| --- | --- | --- |
| `availability` | yes | `online`, last will `offline` |
| `state` | yes | The sound's or the port's state |
| `activity` | yes | The running Activity's name, or `None` (sound only) |
| `activity/set` | no | An Activity's name to start it, `None` to end it (sound only) |
| `cmd/screen` | no | A photo or video URL to show, `{"uri": "…", "kind": "photo", "title": "…"}`, or `stop`, `pause`, `resume` (sound only) |
| `cmd` | no | Port commands (JSON) |
| `devices` | yes | A port's devices and capabilities |
| `problems` | yes | Titles of current setup problems |
| `key/<device>` | no | Remote keys for the event entities |
