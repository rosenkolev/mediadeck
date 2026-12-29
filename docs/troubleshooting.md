# Troubleshooting

MediaDeck checks its setup at start and every minute. When something is wrong, **System**
on the web page shows the cause and the command that fixes it, Home points there, the log
has the same line, and Home Assistant (MQTT) has a **Setup problem** sensor. Each problem
links to its section here. After a fix, press **Check again**. MediaDeck never changes the
host by itself.

The log: `docker logs mediadeck` (Home Assistant app: the **Log** tab). Set `RUST_LOG=debug`
for more; it logs every HDMI-CEC frame.

## Runs as root

MediaDeck starts as root only to give the data folder and the devices to user 1000, then
runs as that user. Through the host's D-Bus, root could control the whole host; a normal
user can use Bluetooth and nothing else. When that switch is not possible, MediaDeck stays
root (everything still works) and says why:

- **Missing capabilities**: add `CHOWN`, `SETUID` and `SETGID` to `cap_add` (see
  [compose.yaml](../deploy/compose.yaml)).
- **BlueZ allows only root**: some distributions limit BlueZ to root and the `bluetooth`
  group. Allow user 1000, then restart MediaDeck:

  ```sh
  echo '<busconfig><policy user="1000"><allow send_destination="org.bluez"/></policy></busconfig>' \
    | sudo tee /etc/dbus-1/system.d/mediadeck.conf
  sudo systemctl reload dbus
  ```

- Another user: set `PUID`. To stay root on purpose: `RUN_AS_ROOT=1`.

## The phone does not see the board

The board is hidden on purpose. Press **Pair new phone** on the web page (or the Home
Assistant Pairing switch); it is visible for 2 minutes.

## The phone sees the board but cannot connect or pair

- **The phone forgot the board, the board did not forget the phone.** The phone then
  connects and drops at once. Press **Pair new phone** and try again from the phone: after
  two such drops in the pairing window, MediaDeck removes its old pairing and the phone
  pairs fresh.
- **The Bluetooth controller stopped taking connections.** Some controllers (Realtek, for
  example on the Radxa ROCK 5B) do this after a while; the kernel log shows
  `hci0: command 0x2042 tx timeout`. Turn on **Restart the adapter before pairing** in
  Settings > Bluetooth: **Pair new phone** then switches the adapter off and on first (only
  when no phone is connected). It is off by default, because other programs on the same
  adapter lose their connections too.
- **Home Assistant's Bluetooth integration uses the same adapter.** Its constant scanning
  is what usually stalls such controllers. Give Home Assistant its own adapter (an ESPHome
  Bluetooth proxy or a USB dongle) and disable the shared one in **Settings > Devices &
  services > Bluetooth**.
- **Another program pairs devices on the same adapter** (a desktop's Bluetooth settings,
  `bluetoothctl`). The pairing agent's **auto** setting borrows the default agent only while
  the pairing window is open, and gives it back afterwards. Set it to **passive** to never
  take it.

## Another program takes the phone's audio

Only one program can be the Bluetooth speaker. MediaDeck finds bluez-alsa as a service, and
PipeWire or PulseAudio when a phone's sound goes to them instead. Look for them:

```sh
ps -e | grep -Ei 'pipewire|pulse|wireplumber|bluealsa'
```

- **bluez-alsa**: `sudo systemctl disable --now bluealsa bluealsa-aplay`
- **PipeWire** (desktops): keep Bluetooth headsets working, and stop PipeWire from being a
  speaker:

  ```sh
  mkdir -p ~/.config/wireplumber/wireplumber.conf.d
  echo 'monitor.bluez.properties = { bluez5.roles = [ a2dp_source hfp_ag hsp_ag bap_source ] }' \
    > ~/.config/wireplumber/wireplumber.conf.d/90-no-speaker.conf
  systemctl --user restart wireplumber
  ```

- **PulseAudio**: unload its Bluetooth module (`pactl unload-module module-bluetooth-discover`),
  or give MediaDeck a second adapter with `BT_ADAPTER`.

## "BlueZ not reachable" or "No adapter"

- `/run/dbus` must be mounted into the container, and `bluetoothd` must run on the host
  (`systemctl status bluetooth`). Not installed: `sudo apt install bluez` (Debian, Ubuntu,
  Raspberry Pi OS), `sudo dnf install bluez` (Fedora), then
  `sudo systemctl enable --now bluetooth`.
- The adapter must be on: `bluetoothctl power on`. Blocked: `sudo rfkill unblock bluetooth`.
  Check the name with `bluetoothctl list` and set the adapter (`BT_ADAPTER`) to match.
- Not using Bluetooth at all: turn the **Bluetooth** Module off in Settings > Modules.

## No sound

- Check **Play on** on Home: at least one output must be on, and its state should be
  **playing** while music plays.
- An output shows **unavailable**: the device is missing. For HDMI, the TV or receiver must
  be on.
- **Used by another program**: PulseAudio, PipeWire or another player on the host keeps the
  card open. `sudo fuser -v /dev/snd/*` shows which. When both should play, turn on **Share
  with other programs** on the output; see [Outputs](configuration.md#outputs).
- Jack still silent: some codecs start muted. Run `alsamixer -c <card>` on the host and
  unmute the headphone or line-out switches.
- `/dev/snd` must be passed to the container, and the **Sound cards** Module must be on.

## HDMI no signal

The output shows **no signal** and the page shows "No HDMI signal": audio plays, but
nothing on the HDMI port takes it.

- Turn the receiver or TV off and on again, or switch it to the input the board is connected
  to. The sound starts by itself; there is no need to stop the music.
- Some receivers drop the HDMI connection in standby, when they switch inputs, or when the TV
  after them turns off. The board then stops sending to that port until the receiver connects
  again.
- The message clears when the receiver is back, or when the music stops.
- Look in the receiver's HDMI settings for an option that keeps HDMI working in standby,
  often called "Standby Through", "HDMI Pass Through" or "HDMI Control". Turning it on often
  stops the drops.
- When HDMI-CEC reaches the receiver, the **Music** Activity, or a Rule that starts it when
  playback starts, turns the receiver on.

### Keep HDMI on

When nothing above helps, turn on **Force keep HDMI ON** in **Outputs**. It applies to every enabled HDMI output.

**Why.** An HDMI receiver tells the board "I am here" with a hot-plug signal, and sends its
EDID: the list of video and audio formats it takes. Many receivers drop the hot-plug signal
in standby, when they switch inputs, or when the TV after them turns off, and some drop it
now and then for no reason. The board then turns the port off. When the receiver comes back,
the board does not always read its EDID again; without it the port sends video without
audio. Either way the music goes nowhere until the receiver is turned off and on. This is a
common problem with Raspberry Pi, Rockchip and other Linux boards; media centres such as
LibreELEC fix it by hand with kernel boot options. This setting does the same at run time,
without touching the boot configuration.

**How it works.**

1. While music plays to the receiver, the app finds its HDMI port and saves its EDID in the
   data folder (`hdmi.json`). Play to the receiver once while it is on and on that input,
   so the app can learn it. Until then the web UI shows "waiting for the receiver".
2. With the setting on, the app keeps the port on with that EDID, using standard kernel
   interfaces on the host:
   - the EDID is written to `/lib/firmware/edid/b2s-<port>.bin`;
   - the kernel setting `drm.edid_firmware` names that file for the port (entries for other
     ports stay as they are);
   - the port's status is set to `on`, so a dropped hot-plug signal no longer turns it off.
3. The board keeps sending sound to the port. When the receiver is back on that input, the
   music plays at once.

It keeps the port on only; it does not turn the receiver on. For that, use the **Music** Activity or a Rule
(see [Activities and Rules](configuration.md#activities-and-rules)).

**Risks.**

- It changes the host's HDMI port settings until a reboot or until the setting is turned
  off. Nothing is written to the boot configuration, so a reboot always gives the normal
  behavior back.
- A different TV or screen plugged into such a port gets the learned receiver's formats, and
  the port counts as connected even with nothing plugged in. Turn the setting off before you
  rewire, then turn it on again and play once, so the app learns the new device.
- Writing the port status makes the board set up the port again, which can cause a short
  blink on a screen on that port.

**Turning it off** sets the port back to automatic detection, removes the entry from
`drm.edid_firmware` and deletes the EDID file. Turning an output off in the settings does
the same for its port.

**Security.** The writes need root. A small helper process, started before the app drops
root, does only these writes: it runs as root with no capabilities, accepts only two
requests (keep a port on, set it back), and checks the port name and the EDID (header and
checksums) first. The app itself still runs as a normal user. It needs these mounts, which
are in the default compose files; remove them to opt out completely:

```yaml
    volumes:
      - /sys:/host/sys
      - /lib/firmware/edid:/host/firmware/edid
```

Not available in the Home Assistant app. If the kernel option `drm.edid_firmware` is
already set for all ports (a boot option set by the system owner), the app leaves it alone
and says so.

## No HDMI-CEC adapter found, or a port is missing

- `ls /dev/cec*` on the host. Nothing there: the kernel has no CEC driver for this port.
  Raspberry Pi: use the KMS driver (`dtoverlay=vc4-kms-v3d` in `config.txt`).
- Docker: mount the host's `/dev` read-only at `/host/dev` with
  `device_cgroup_rules: ["c *:* rw"]` (as in [compose.yaml](../deploy/compose.yaml)), or pass
  each adapter (`devices: - /dev/cec0:/dev/cec0`).
- Adapters are found at start: restart MediaDeck after plugging in a new USB adapter. One that
  was there at start and comes back is opened again at once.

## Cannot open the CEC adapter

The adapter was there at start and went away, or its driver failed. `ls -l /dev/cec*` shows
whether it is back; `dmesg | grep -i cec` shows driver errors. A USB adapter is opened again
as soon as it is plugged in.

## HDMI is used by another program

Another program on this board already controls the TV on this port: Home Assistant's HDMI-CEC
integration, `cec-ctl`, `cec-client` (libCEC) or Kodi. One adapter can't serve two programs, so
MediaDeck leaves the port alone, clears nothing, and looks again every minute or when the
adapter comes back.

- To keep the other program: turn the port off in MediaDeck, or turn the **HDMI-CEC** Module
  off.
- To give the port to MediaDeck: stop the other program (in Home Assistant, remove
  `hdmi_cec:` from `configuration.yaml`), then clear the addresses it left:

  ```sh
  cec-ctl -d /dev/cec0 --clear
  ```

  MediaDeck's HDMI-CEC entities in Home Assistant do what the HDMI-CEC integration did.

## Nothing connected, or the TV is off

Some adapters (Raspberry Pi) need the HDMI hot-plug signal, so commands such as "TV on" fail
while the TV is off. Force it:

- Raspberry Pi with KMS: add `video=HDMI-A-1:D` to `/boot/firmware/cmdline.txt`.
- Older firmware: `hdmi_force_hotplug=1` in `config.txt`.

## No TV or receiver appears

- The TV must be connected and CEC enabled in its menu (Anynet+, SimpLink, BRAVIA Sync,
  EasyLink, VIERA Link, CEC).
- The page shows "HDMI address none": the TV is off or the cable is unplugged. Turn it on
  once; MediaDeck remembers the address for later.

## Nothing shows on the screen

- Set one HDMI output's **Use for** to "Video & Audio" in Outputs, and turn on the Display Module
  in Settings > Modules.
- "The video player is not installed": this build has no video. The image has it; a build of
  your own needs `cargo build --release --features video`, and `mediadeck-player` next to
  `mediadeck`.
- "cannot show a black picture": mount `/dev/dri` in the container (`volumes: - /dev/dri:/dev/dri`).
  GStreamer's screen output only takes a card it finds under `/dev/dri`.
- A desktop or another program that uses the screen keeps it: stop it.
- Video plays but stutters: System > Status > Video shows the decoder of the last video and
  whether it is hardware or software. With the vendor kernel (6.1) video is software-decoded;
  1080p works on most boards.

## The TV switches or wakes up by itself

MediaDeck never announces itself as a source on start, and putting things back after an
Activity or a session never wakes the TV or switches its input when it was off. Another device
(a media player, a game console) is usually the cause: turn off its "CEC wake" or "one touch
play" setting. Also check the Rules in Settings > Activities: a Rule may start an Activity
when a phone connects.

## Power state is late or wrong

- Many TVs send nothing when turned off with their remote. MediaDeck asks every
  `tv.<port>.power_poll_secs` (30 s).
- Samsung TVs report power unreliably; MediaDeck waits for two matching reports.

## TV remote keys do not arrive

The TV sends remote keys only to the active source. Make the board the active source, pick
it in the TV's CEC device menu, or turn on `monitor_all` for the port (needs `NET_ADMIN`; not
every driver supports it).

## Phone keys are off

The phone's keys (a phone app that acts as a Bluetooth keyboard or remote) reach MediaDeck
through `/dev/input`.

- Docker: mount `/dev/input` read-only (as in [compose.yaml](../deploy/compose.yaml)).
- The Home Assistant app gets no input devices, so phone keys don't work there.
- Pair from inside that app, not from the phone's Bluetooth settings: only then does the
  phone offer its keyboard. The page shows "no keyboard" next to a phone paired without it;
  forget it on both sides and pair again from the app.
- The host's BlueZ input plugin must be on: `/etc/bluetooth/input.conf`, and for BLE
  keyboards `UserspaceHID=true`.

## The phone's power key turns the board off

MediaDeck takes the phone's keys away from the host, so the power key goes to the TV. While
MediaDeck is stopped, or in the first seconds after the phone connects, the host still sees
the key and shuts down. Tell the host not to use Bluetooth devices as power buttons: create
`/etc/udev/rules.d/71-bluetooth-no-power-switch.rules` (the number must be above 70):

```text
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{id/bustype}=="0005", TAG-="power-switch"
```

Then run `sudo udevadm control --reload` and reconnect the phone.

## An Activity does nothing

- Activities control the TVs and receivers HDMI-CEC finds. With none, the list on Home is
  empty: see [No TV or receiver appears](#no-tv-or-receiver-appears).
- A device that is off in a saved Activity is missing now: edit the Activity in Settings >
  Activities.
- A Rule waits its delay first; the opposite event (playback stops before a "playback starts"
  Rule fires) cancels it.

## Settings are lost after a restart

The data folder is not writable. MediaDeck gives it to its user at start (with the `CHOWN`
capability); without that capability, give it yourself: `sudo chown -R 1000:1000 ./data`.

## The web UI does not open from other devices

It opens on the host itself (`curl http://127.0.0.1:8780`) but not from your PC or phone:
the host's firewall blocks it. MediaDeck uses the host network, so the firewall filters it,
unlike containers with published ports, which Docker opens itself. Open TCP 8780 (web page,
DLNA player) and UDP 1900 (DLNA discovery):

```sh
# firewalld (Fedora, Rocky, Debian with firewalld): zone of your LAN interface
sudo firewall-cmd --permanent --zone=home --add-port=8780/tcp --add-port=1900/udp
sudo firewall-cmd --reload
# ufw (Ubuntu)
sudo ufw allow 8780/tcp && sudo ufw allow 1900/udp
```

MediaDeck reads firewalld's rules and shows the exact command for your zone. It cannot read
ufw's.

## Home Assistant entities are missing

The **MQTT** Module is off, or the broker refuses MediaDeck. Set the broker with `MQTT_HOST`,
`MQTT_USERNAME` and `MQTT_PASSWORD` (the Home Assistant app finds the Mosquitto app by
itself). **Diagnostics** in System shows the connection. See
[Home Assistant](home-assistant.md).

## Home Assistant app

Home Assistant gives an app the devices that are there when it starts, and no input devices.

- A sound card, HDMI-CEC adapter or Bluetooth adapter plugged in later shows after the app
  restarts: **Settings > Apps > MediaDeck > Restart**.
- Phone keys don't work in the app, and the page doesn't offer them.

## Home Assistant does not find the DLNA player

- MediaDeck needs the host network (`network_mode: host`) for SSDP discovery.
- Discovery can take a few minutes after Home Assistant starts.
- Several network interfaces (Docker bridges, VPN): set `ADVERTISE_IP` to the LAN address.
- The **DLNA** Module must be on.

## Another program scans for Bluetooth devices

A program on the host searches for Bluetooth devices with the adapter MediaDeck uses: most
often Home Assistant's Bluetooth integration, for BLE sensors. A scan takes radio time from the
phone's sound, which can stutter while it runs. MediaDeck never scans itself.

- In Home Assistant: **Settings > Devices & services > Bluetooth > Configure**, turn on
  **passive scanning**.
- Or give one of them its own adapter (a USB dongle) and set `BT_ADAPTER` for MediaDeck.

## Wi-Fi drops or the board freezes while streaming

See [Wi-Fi and Bluetooth on one chip](hardware.md#wi-fi-and-bluetooth-on-one-chip).

## Stutter

- Raise `audio.latency_ms` (buffer) to 300–500.
- Lower the quality to **Wi-Fi friendly**.
- Check the **underruns** counter under **Diagnostics** in System.
