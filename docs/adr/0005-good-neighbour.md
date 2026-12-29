# MediaDeck gives way to other programs on the board

MediaDeck often shares its board with Home Assistant and other services that use the same
Bluetooth adapter, HDMI-CEC ports and sound cards. It must never make them fail. Every Module and
Plugin follows four rules:

1. **Never take a device or setting from another program.** When something is busy, step back,
   show "used by another program" in System, and check again about once a minute.
2. **Never change something that affects the whole host** (adapter power, the default pairing
   agent, the EDID, other programs' packages) unless the user turned that option on. The option
   says what it affects.
3. **Hold a shared device only while using it.**
4. **Leave devices usable after a stop or a crash:** CEC addresses released, sound cards closed.

This is a deliberate step back from what the two older apps did. They switched the Bluetooth
adapter off and on before pairing, cleared a CEC port's addresses before claiming it, and told the
user to remove PulseAudio's Bluetooth module. Each of these makes something work for MediaDeck
and breaks it for others: Home Assistant's BLE sensors, its HDMI-CEC integration, a desktop's
headphones.

## Considered options

- **Take what MediaDeck needs and warn the user afterwards.** Simpler, and sound starts more often
  on the first try. But the program it breaks is often the user's home automation, and the user
  can't see that MediaDeck caused it.

## Consequences

- MediaDeck sometimes doesn't play where it could have, because a card or port is busy. System
  says why and who to ask.
- A sound card stays open for 10 s of silence after its sound stops, against pops and because
  DLNA stops between songs. Another program waits at most that long. "Share with other programs"
  (ALSA dmix) on an Output is the fix when that is too long.
- Discovery never starts a Bluetooth scan. Wi-Fi and Bluetooth often share one radio, and Home
  Assistant may be scanning on it.
- The Realtek adapter restart before pairing becomes an option, off by default.
- The pairing agent gets an **auto** value, the default: be the default agent only while the
  pairing window is open, or when no other program has one. BlueZ keeps the agent that had the
  role behind the one that takes it, and gives it back when that one steps down.
- A Plugin runs at `nice 10`, never with real-time priority, and with a memory limit, so a leak
  restarts the Plugin before the host's out-of-memory killer picks a victim.
