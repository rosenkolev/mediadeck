# Contributing

Issues and pull requests are welcome. For bigger changes, open an issue first to agree on the
approach. The design is in [the plan](docs/plan.md), the words in the
[glossary](GLOSSARY.md) and the decisions in [docs/adr](docs/adr).

## Setup

You need Rust (stable) and, on Debian or Ubuntu, the ALSA and SBC headers:

```sh
sudo apt-get install libasound2-dev libsbc-dev
cargo test
```

MediaDeck only runs on Linux. On Windows, use WSL for building and the sandbox for testing.
Files keep LF line endings: the architecture test reads them.

## Tests

- **Unit tests** sit next to the code. Rules in `src/domain` are tested without I/O.
- **Whole-app tests** (`tests/app.rs`) run MediaDeck in the test process with fake hardware
  (BlueZ, sound cards, a fake TV and receiver, input devices) and use it through the web API
  and MQTT.
- **The architecture test** (`tests/architecture.rs`) checks that inner layers never name
  outer ones ([ADR 0001](docs/adr/0001-layers-and-module-handles.md)).
- **Player tests** (`tests/player.rs`) run the real video player with GStreamer's fake sinks:
  `cargo test --features video --test player`. They need the GStreamer headers and the base and
  good plugins.
- **The docs test** (`tests/docs.rs`) checks that every setup problem's help link has a
  section in [troubleshooting](docs/troubleshooting.md).

To try the page with a fake TV, receiver and a playing phone, run the demo and open
`http://localhost:8790`:

```sh
cargo test --test app demo -- --ignored --nocapture
```

## Before a pull request

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

CI also checks licenses (`cargo deny check`), the Dockerfile, shell scripts, spelling and
Markdown.

## Testing on real hardware

`scripts/sandbox.sh` runs MediaDeck with Home Assistant and Mosquitto on a Linux board over
SSH, isolated in Docker-in-Docker. `scripts/sandbox.sh others on` adds other programs on
the same hardware, to check that MediaDeck gives way.

## Pull requests

- One topic per pull request, with a short description of what changes for users.
- A release is a `v1.2.3` tag: it publishes the image.
