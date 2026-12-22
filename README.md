# MediaDeck

Sound, screen and TV for a Linux board, for Home Assistant: a Bluetooth and DLNA speaker,
photos and video on HDMI, and TV and receiver control over HDMI-CEC.

Work in progress: it replaces [bluetooth-to-speaker](https://github.com/rosenkolev/bluetooth-to-speaker)
and [bluetooth-to-hdmi-cec](https://github.com/rosenkolev/bluetooth-to-hdmi-cec). Today both parts run
in one program, each with its own web page; [the plan](docs/plan.md) says what comes next.

## Run

```sh
mkdir mediadeck && cd mediadeck
curl -fsSLO https://raw.githubusercontent.com/rosenkolev/mediadeck/main/deploy/compose.yaml
docker compose up -d
```

Open `http://<host>:8780`.

## Code

| Folder | Content |
| --- | --- |
| `src/audio` | Sound cards, output groups, volume, "Force keep HDMI ON" |
| `src/bluetooth` | Phone audio, pairing, phones, phone keys |
| `src/dlna` | DLNA player and its discovery |
| `src/cec` | HDMI-CEC: one gateway per HDMI port |
| `src/mqtt` | Home Assistant entities and the peer protocol |
| `src/web` | Web UI and API |
| `src/core`, `src/video` | Coming: players and groups, and video |

```sh
sudo apt-get install libasound2-dev libsbc-dev   # Debian, Ubuntu
cargo test
```

## License

MIT
