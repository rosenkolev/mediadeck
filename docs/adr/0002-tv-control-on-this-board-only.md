# TV control on this board only

MediaDeck controls only the TVs on its own HDMI ports. The sound and the TV keys reach each other
by direct calls inside one program, through `TvPorts`, and the Rules start Activities on the
ports directly. There is no discovery of other hosts, no timeouts and no broker outages between
the parts, and it works without an MQTT broker.

## Considered options

- **Control a TV on another host over MQTT.** A speaker in one room could turn on the TV of
  another board. It needs discovery, timeouts and a broker, for a setup few homes have.

## Consequences

- Each HDMI port offers its own MQTT `cmd` topic, so Home Assistant and scripts can control it.
  Its messages are in `cec/messages.rs`, its topics in `mqtt/commands.rs`.
- A MediaDeck cannot control the TV of another MediaDeck. Adding that means a new transport
  behind `TvPorts`, not a change to the Rules.
