# MediaDeck

Sound, screen and TV for a Linux board, for Home Assistant: a Bluetooth and DLNA speaker,
photos and video on HDMI, and TV and receiver control over HDMI-CEC.

Work in progress: it replaces [bluetooth-to-speaker](https://github.com/rosenkolev/bluetooth-to-speaker)
and [bluetooth-to-hdmi-cec](https://github.com/rosenkolev/bluetooth-to-hdmi-cec). Today both parts run
in one program with one settings file; one page at `/` shows the sound and the TV.
[The plan](docs/plan.md) says what comes next.

## Run

```sh
mkdir mediadeck && cd mediadeck
curl -fsSLO https://raw.githubusercontent.com/rosenkolev/mediadeck/main/deploy/compose.yaml
docker compose up -d
```

Open `http://<host>:8780`.

## Code

The code follows [ADR 0001](docs/adr/0001-layers-and-module-handles.md): inner layers never name
outer ones, and `tests/architecture.rs` checks that.

| Folder | Content |
| --- | --- |
| `src/domain` | Rules and plain types: settings, phones and pairing, who has the sound, problems, CEC messages |
| `src/application` | Workflows and their ports: the settings service, the `Bluetooth` handle, problems |
| `src/infrastructure` | I/O: files, the environment, the BlueZ session, the Supervisor, the clock |
| `src/web`, `src/mqtt`, `src/dlna` | Adapters: the web page and its API, Home Assistant over MQTT, the DLNA player |
| `src/audio`, `src/cec`, `src/bluetooth` | Sound cards and streams, HDMI-CEC per HDMI port, SBC and phone keys: not split into the layers yet |

`tests/app.rs` runs the whole program in the test process, without hardware, and uses it through
the web API.

```sh
sudo apt-get install libasound2-dev libsbc-dev   # Debian, Ubuntu
cargo test
```

## License

MIT
