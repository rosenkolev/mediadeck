# Layers and module handles

MediaDeck started as two apps copied into one process. Each kept a large shared `App`
struct with public fields, and nearly every module read and changed those fields
directly, so a change in one place could break another. We decided on these rules:

- **Layers, with the Dependency Rule.** Code sits in four layers, and each one names only
  the layers inside it:
  - `domain`: the rules and plain types, such as players, groups, "the latest action
    gets the sound", "photos never ask for sound", the settings and their limits. No I/O,
    no async code, no logging, no data formats (serde derives are allowed, a JSON crate is
    not). The sound rules are `handle(state, event) -> Vec<Effect>`.
  - `application`: workflows such as the settings service. They reach the outside only
    through ports (traits) they define. Async code is allowed; devices and formats are not.
  - `infrastructure`: I/O that implements the ports: files, the environment, BlueZ, ALSA,
    `/dev/cec`, evdev, GStreamer.
  - Adapters, `web` and `mqtt`: they translate between the outside formats and the
    application. Each page or protocol has its own types, so a domain change does not
    change what the web page receives.

  `main.rs` builds the parts and connects them. `tests/architecture.rs` fails the build
  when an inner layer names an outer one or an I/O crate.
- **Module handles.** Each module (Bluetooth, audio, video, CEC, settings) owns its
  state and offers a small handle with a few methods and an event stream. `main.rs`
  connects the handles. No module reads another module's fields.

MQTT and the web page sit on top of the application. Both build their output from one
state snapshot and send user actions back through `core`, so a new feature such as
video doesn't need its own MQTT and web code.

## Testing

- **Each functionality is a micro-module, tested as a black box.** Tests use only its
  handle: they send inputs and check outputs and events. No test reads private state,
  so the inside can change without changing the tests.
- **Hardware sits behind adapters.** BlueZ, ALSA, `/dev/cec`, evdev, GStreamer and the
  MQTT broker each have a real adapter and a fake one for tests.
- **All together.** Integration tests start the whole app in one process with the fake
  adapters and use it like a user would: web requests, MQTT messages, a phone that
  connects, a TV that turns off. They check what the user would see and hear.
- **On the board.** A short manual test list covers what fakes can't: real sound,
  picture, Bluetooth and CEC.

## Considered options

- **Keep the shared `App` structs and only merge the duplicated code.** Smaller change,
  but the coupling stays, and video and plugins would add more fields to it.
- **Keep the two parts talking over MQTT (the old peer link).** That was needed between
  two processes. Inside one process it is an extra layer to keep in sync. Whether
  MediaDeck still controls a TV on another host is a separate decision.

## Consequences

- The sound handover can be tested without a board, phone or TV.
- Hardware code gets thinner: it reports events and carries out effects, and it doesn't
  decide anything.
