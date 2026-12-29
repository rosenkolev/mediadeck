# Activities over local hardware; Home Assistant stays the automation hub

MediaDeck controls the home theater through **Activities**: named target states of the whole
setup ("Music", "Watch Android box"), worked out from the **Devices**, their commands and the
**Connections** between them. Switching changes only what differs. Each Activity is a **Session**
underneath, with the HDMI-CEC gateway's "change, then restore" rules: ending it puts back what it
changed, except what someone else has taken over since, and the TV is never woken to restore it.
"All off" is an Activity of its own. Every Device control takes the gateway's command interface:
results per field with `ok` and `confirmed`, repeats only when safe, and power settle. **Rules**
react to **Triggers** and start Activities. They do not replace them.

MediaDeck owns what needs local hardware (Bluetooth, sound cards, HDMI out and in, HDMI-CEC,
infrared, USB) and the Activities over it, and shows all of it in Home Assistant. It is not a
general automation hub. IP-controlled Devices (ADB, receivers over the network) come in as
optional Modules, or as Plugins once Plugins can be loaded, and only so that they can take part in
Activities.

## Considered options

- **Rules only (event → action), as Home Assistant automations work.** Rules can't say "be in
  this state". Switching from "Watch Android box" to "Music" would need a Rule for every pair of
  states. Devices that toggle power by infrared would also go out of step.
- **Every Activity ends with "all off", as Harmony does.** Simpler, but it breaks the goal that
  the TV goes back to how it was. A TV that was on before the music would be switched off.
- **Leave all of it to Home Assistant.** It has no Activities of its own, it can't reach the
  board's HDMI-CEC, infrared or Bluetooth hardware, and the setup must also work without it.
- **A general automation hub with IP integrations built in.** Home Assistant already has hundreds
  of them. Copying them would never end, and it would make MediaDeck bigger for everyone.

## Consequences

- A Device whose state can't be read (infrared, radio) has an **assumed** state, as on Harmony
  remotes, so the page needs a "fix state" action.
- HDMI Connections come from HDMI-CEC physical addresses. All other Connections are drawn by the
  user once.
