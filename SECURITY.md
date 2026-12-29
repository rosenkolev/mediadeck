# Security

## Reporting a vulnerability

Please report security problems privately through
[GitHub security advisories](https://github.com/rosenkolev/mediadeck/security/advisories/new),
not in a public issue. You get an answer within a week.

## How MediaDeck limits risk

- **Pairing:** the board is hidden and refuses pairing, except for a short window after
  someone presses **Pair new phone**. That window accepts one new device.
- **Container rights:** no privileged mode. The compose file drops every Linux capability
  except those needed to hand the data folder and devices to user 1000 at start (`CHOWN`,
  `SETUID`, `SETGID`) and `SYS_NICE` (audio thread priority), sets `no-new-privileges` and
  uses a read-only file system; only `/data` is writable, plus `/sys` and `/lib/firmware/edid`
  for **Keep HDMI on** (see below). After start MediaDeck runs as a normal user.
- **Host access:** the host's D-Bus socket (to talk to BlueZ), the sound devices, the HDMI-CEC
  adapters, the input devices (phone keys) and the display (`/dev/dri`, for photos and video). Access to the system D-Bus is powerful: run
  only images you trust, from `ghcr.io/rosenkolev/mediadeck`.
- **Keep HDMI on:** writes to the host's HDMI port settings go through a small helper that
  stays root without capabilities, accepts only two requests, and checks the port name and
  the EDID first. Remove the `/sys` and `/lib/firmware/edid` mounts to opt out.
- **Network:** the web page and the DLNA players are meant for your home network; do not
  expose port 8780 to the internet. Set `WEB_PASSWORD` to ask for a password. DLNA has no
  password, as the standard has none: any device on your network can play music, a photo or a
  video on the board, from an `http` or `https` address.
- **Other web sites:** the API serves the web page only. Every call, reads too, must come
  from MediaDeck's own page (same origin) and carry a header that a browser sends to another
  site only after a check MediaDeck never approves. So a page you visit cannot read
  MediaDeck, open pairing, turn your TV on or remove phones (cross-site request forgery).
  Home Assistant and scripts use MQTT.
- **Settings:** sound output names are restricted to plain ALSA device and mixer names;
  ALSA configuration strings, which could run programs, are refused. Activities, Rules and
  drawn Connections are checked and capped in number. The settings file, which holds the
  MQTT password, is readable only by its owner. Raw HDMI-CEC frames over HTTP are off unless
  `allow_raw` is set.
- **Discovery:** SSDP answers only senders on the local network.
- **Other programs:** MediaDeck gives way to other programs on the same hardware: it takes
  the default Bluetooth pairing agent only while pairing, and leaves an HDMI-CEC adapter that
  another program uses alone ([ADR 0005](docs/adr/0005-good-neighbour.md)).
