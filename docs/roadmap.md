# Roadmap

What MediaDeck still needs, and ideas for later. The design behind what is built is in
[plan.md](plan.md) and the [ADRs](adr/).

## Still needed

- **Run the test plan on the board.** [test-plan.md](test-plan.md) has never run end to end.
  Not yet checked on real hardware: a video's sound on every output of a group, lip sync with
  the picture held back, a phone that uses the delay report, a sound card shared with a host
  program, the hint when Home Assistant scans for Bluetooth devices, and the Home Assistant app.
- **Other boards (phase 3, skipped for now).** Only the ROCK 5B+ is tested. A Raspberry Pi and
  an Intel PC need a run of the test plan, and the compose file and the app their video
  devices (`/dev/video*`, `/dev/media*`) for hardware decoding. The System page already says
  which decoder plays each video.
- **Hardware video decoding on the ROCK 5B+.** Its vendor kernel 6.1 has no decoder that
  GStreamer can use, so video is decoded in software (1080p works, 4K does not). A mainline
  kernel (7.0 or later) has the V4L2 stateless decoders.
- **App stores other than Home Assistant.** The Home Assistant app is in this repository.
  Entries for other stores (CasaOS, Umbrel, Unraid templates) are not made.
- **Activities, designed but not built** ([plan](plan.md#activities-devices-and-connections)):
  - Device controls over IR, ADB, IP and RF. They need hardware, or a second kind of control.
  - Assumed state, for devices that can't report it, with a "fix state" action.
  - "Same as…": an Activity that starts from another and changes a little.
  - Volume keys that follow the Activity: the receiver in "Music", the TV in "Watch TV".
  - Activities that follow the Connections drawn in System to pick inputs by themselves.

## Ideas

- **Plugins**, with Immich first: photos from an album on the TV, as a slideshow between uses.
  Later: uploading a Plugin on the page, and a catalog. The protocol is designed in
  [plan.md](plan.md#plugins).
- **Spotify Connect and AirPlay without Plugins:** a "process" Source that runs a program and
  plays its sound, as Snapcast does, for librespot and shairport-sync.
- **Casting video:** FCast, and AirPlay video through UxPlay.
- **Web pages on the TV:** Home Assistant dashboards or ImmichFrame, in a container of their
  own (Chromium in Cage), shown like a photo.
- **More than one screen:** a second HDMI output with its own player.
- **Effects on the sound:** an equalizer per output or group, and loudness at low volume.
- **Transcoding:** convert what the TV can't play, such as H.265 to H.264, before it plays.
- **HDMI input:** the ROCK 5B+ has one; its sound as a Source, its picture on the TV.
- **More codecs for phones:** AAC and LDAC over Bluetooth, besides SBC.
- **Sync across boards:** several MediaDeck boards in rooms that play the same music in sync.
