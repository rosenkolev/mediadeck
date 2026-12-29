# TV control on this board only

The sound and the TV control used to be two apps that found each other over MQTT, so a speaker
could control a TV on another host. MediaDeck controls only the TVs on its own HDMI ports: the
sound's rules ("when a phone plays, turn the receiver on") and the TV's keys reach each other by
direct calls inside one program, through `TvPorts`. This drops the discovery, the timeouts and the
broker outages between the two parts, and the link works without an MQTT broker.

## Consequences

- Each HDMI port still offers its own MQTT `cmd` topic, so Home Assistant and scripts can control
  it. The peer protocol stays for that topic only: its messages are in `cec/messages.rs`, its
  topics in `mqtt/peerlink.rs`. Ports no longer announce themselves to peers.
- A MediaDeck cannot control the TV of another MediaDeck. Adding that back means a new
  transport behind `TvPorts`, not a change to the rules.
