// Settings: the Modules, names, audio, Bluetooth, DLNA and HDMI-CEC. A Module's card shows only
// while the Module is on (its page parts, from the board).
import { css, html } from "./lit.js";
import { Live, define } from "./base.js";
import { LIMITS, store } from "./store.js";
import { ask } from "./dialogs.js";
import "./activities.js";

const QUALITIES = [[35, "Wi-Fi friendly (bitpool 35)"], [45, "Balanced (45)"], [53, "Max quality (53)"]];
const AGENTS = [
  ["auto", "Only while pairing (recommended)"],
  ["default", "Always"],
  ["passive", "Never: another program pairs phones"],
];
const DEVICE_TYPES = [["playback", "Player"], ["recorder", "Recorder"], ["tuner", "Tuner"]];

/** What a Module's switch says besides its hint: why it does not run. */
function moduleHint(m) {
  const why = m.state === "not_found" ? `Not found: ${m.detail}` : m.state === "failed" ? `Stopped after errors: ${m.detail}. Turn it off and on to try again.` : "";
  const locked = m.locked ? "Set when MediaDeck was installed (MQTT_ENABLED or MQTT_HOST)." : "";
  return [m.hint, why, locked].filter(Boolean).join(" ");
}

define("settings-page", class extends Live {
  static css = css`
    .toggles { margin-top: 14px; padding-top: 6px; border-top: 1px solid var(--line); }
  `;

  render() {
    const tv = !!store.saved("b");
    return html`
      <page-head key="settings"></page-head>
      <page-card heading="Modules">
        ${(store.sound.modules || []).map((m) => html`
          <form-switch f=${"m|" + m.id} label=${m.title} hint=${moduleHint(m)} ?disabled=${m.locked}></form-switch>
        `)}
      </page-card>
      <activities-card></activities-card>
      <page-card heading="Names">
        <form-field
          ?hidden=${!tv}
          f="b|name"
          label="Name on the TV"
          hint=${`In the TV's input list (first 14 characters), Home Assistant and other apps. With several HDMI ports, Home Assistant adds "HDMI N".`}
        ></form-field>
        <info-row label="Bluetooth name" hint="The adapter's name: phones see it.">
          <div class="row">
            <b>${store.sound.name}</b>
            <button @click=${this.renameBluetooth}>Change</button>
          </div>
        </info-row>
      </page-card>
      <page-card heading="Audio">
        <form-field f="a|latency_ms" type="number" min="40" max="1000" step="10" label="Buffer (ms)" hint="Higher: fewer dropouts, more delay."></form-field>
        <form-field f="a|max_volume" type="number" min="1" max=${LIMITS.volume} label="Max volume" hint="For everything that plays, on every output."></form-field>
      </page-card>
      <page-card heading="Bluetooth" ?hidden=${!store.shows("settings", "bluetooth")}>
        <form-field f="a|max_bitpool" type="select" number .options=${QUALITIES} label="Quality"></form-field>
        <form-field f="a|pairing_window_secs" type="number" min="10" max="600" label="Pairing window (s)"></form-field>
        <form-field f="a|agent" type="select" .options=${AGENTS} label="Answer pairing requests" hint="Only one program on the board can. Only while pairing: another program, such as a desktop or Home Assistant, keeps the role the rest of the time."></form-field>
        <div class="toggles">
          <form-switch f="a|restart_adapter" label="Restart the adapter before pairing" hint="Helps some Realtek adapters that stop taking new phones. Bluetooth stops for 2 s for every program on the board."></form-switch>
          <form-switch f="a|multipoint" label="Two phones connected at once" hint="The one that plays last wins. Off: a newly connected phone replaces the old one."></form-switch>
          <form-switch f="a|reconnect_on_start" label="Reconnect last phone at start"></form-switch>
        </div>
      </page-card>
      <page-card heading="DLNA" ?hidden=${!store.shows("settings", "dlna")}>
        <form-switch f="a|resume_bluetooth" label="Resume phone after DLNA playback" hint="The phone's music pauses while DLNA plays, then goes on."></form-switch>
      </page-card>
      <page-card heading="HDMI-CEC" ?hidden=${!tv || !store.shows("settings", "hdmi_cec")}>
        <form-field f="b|cec.device_type" type="select" .options=${DEVICE_TYPES} label="Shows up on the TV as" hint="Change only if the TV hides the board or its menu."></form-field>
      </page-card>
      <save-row></save-row>
    `;
  }

  renameBluetooth() {
    ask({ heading: "Bluetooth name", value: store.sound.name, ok: "Change", max: LIMITS.bluetoothName, work: store.renameBluetooth });
  }
});
