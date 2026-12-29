# Modules and Plugins: one interface, Plugins as child processes

Every part of MediaDeck that can be turned on and off is a **Module** behind one interface: it
starts, stops, takes its settings and registers its **Contributions** (Sources, Outputs, Device
controls, Triggers, Integrations, Effects, Converters, settings and page parts). Built-in Modules
run as tasks in the MediaDeck process. A **Plugin** is a Module that is installed separately: a
static musl executable in `/data/plugins/` that MediaDeck starts as a child process. It talks to
MediaDeck in JSON-RPC 2.0 over stdin/stdout, as LSP and MCP do: an `initialize` call agrees on the
protocol version and on what each side supports, logs go to stderr, and a ping every 30 s finds a
hung Plugin. A stream that a Plugin converts (a Converter) has its own pipe, with its formats named
in the call that opens it. Effects on live sound are built in, never Plugins. A plugin author
implements the same `Module` trait as a built-in Module and calls the SDK's `run`, so the calls and
the process boundary stay out of sight.

**Plugin loading is designed, not built.** Built-in Modules already talk to the core in the
messages a Plugin will use: plain data types sent over in-process channels, with no closures or
references across the boundary. Starting Plugin processes, the JSON-RPC transport, the folder scan
and installing are built only when a real need can't be met by a built-in Module, such as
something users must add privately (a cloud service with their own keys) or several outside
authors asking. Small-team systems keep their modules built in (Music Assistant, moOde, Snapcast,
LibreELEC). Plugin systems pay off with many outside authors (Homebridge, Terraform). Plugins
loaded into the process break on major versions (Jellyfin 10.9, Volumio 3, Home Assistant custom
components), and a public API is a promise for every later release.

We chose this because a Plugin can then fail, hang or be badly written without stopping the music:
MediaDeck restarts it up to 3 times, then marks it failed. Installing one means copying an archive
into a folder. No compiler version is tied to MediaDeck's, and the image grows by nothing.

## Considered options

- **WASM components (wasmtime and a WIT interface).** One file for every CPU, sandboxed, any
  language. Dropped because the engine adds 10–20 MB to the binary and memory to the board, and
  a live stream cannot pass through it cheaply.
- **A `.so` with a small C ABI, loaded by a second MediaDeck process.** This is the closest thing
  to loading a DLL, with the same isolation as an executable. Dropped because it adds `unsafe`
  loading code and a second way to start the binary, and gives nothing an executable doesn't.
- **A `.so` loaded into the MediaDeck process.** Rust has no stable ABI, so a Plugin would need
  the same compiler and MediaDeck version, and a bug in it would stop everything.
- **A container per Plugin.** This was the earlier plan. MediaDeck runs in Docker and could only
  install containers through the Docker socket, which is root on the host.
- **Effects as Plugins, through pipes.** Every audio system runs effects in its own process
  through a C ABI (PipeWire's filter-chain, LADSPA, LV2, GStreamer). A pipe to a child process adds
  delay and two context switches per buffer, so Effects are built in.
- **Our own JSON-lines format with a version number.** JSON-RPC 2.0 brings request ids, errors and
  capability negotiation that others already know, at the same cost.
- **GStreamer elements for stream Plugins.** They are good for video, but they would be a second
  kind of Plugin and do not cover the Bluetooth sound path.
- **Build the Plugin loader now.** It adds an SDK, a protocol and docs to keep stable, and
  outside code with no sandbox to support, before anyone needs them. Messages inside the process
  keep the door open at almost no cost.
- **Direct method calls between built-in Modules and the core.** Simpler today, but a Plugin
  would then need a second interface, and the "one interface" promise would only be on paper.
- **`panic = "unwind"`, so that a built-in Module can restart after a panic.** It makes the binary
  roughly 10–20% bigger. Plugins already restart as processes. A panic in built-in code is a bug,
  and Docker restarts the whole app in about a second.

## Consequences

- A Plugin is not sandboxed: it runs with MediaDeck's rights inside its container. The page says
  so when a Plugin is turned on.
- A Plugin ships one static musl executable per CPU (`x86_64`, `aarch64`), the same two as the
  image. A glibc build does not start on the Alpine image.
- A Module that is turned off keeps its ids. Its Home Assistant entities show as unavailable,
  not removed, so automations survive.
- A Module that is off costs no task and no memory. Each running Plugin costs its own process,
  about 1–3 MB when it is small.
- Raw video frames do not go through pipes. Sharing them needs a later protocol version (shared
  memory or dmabuf).
- The precedents are Homebridge child bridges (a plugin in a forked process that restarts without
  stopping the main one), HashiCorp go-plugin (a child process and a versioned handshake) and Roon
  extensions (any language, out of process).
- A built-in Module restarts by itself after an error, such as a lost device. After a panic, the
  whole app restarts.
