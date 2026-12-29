// The TV and receiver on an HDMI port: their controls, and the port's HDMI-CEC settings.
import { css, html, nothing } from "./lit.js";
import { ICON, Live, actButton, define, iconButton } from "./base.js";
import { KINDS, store } from "./store.js";
import { ask } from "./dialogs.js";

const VOLUME_KEYS = [["down", "−", "Volume down"], ["up", "+", "Volume up"]];

// The device that holds the port's input: the TV, or the receiver without one.
const inputHolder = (list) => list.find((d) => d.kind === "tv") || list.find((d) => d.kind === "audio_system") || list[0];

/** The devices on a port (pid: cecN), each with its controls. */
define("hdmi-controls", class extends Live {
  static properties = { pid: {} };

  static css = css`
    .devices { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 8px; margin-top: 12px; }
    small { margin-top: 8px; }
  `;

  render() {
    const list = store.portDevices(this.pid), holder = inputHolder(list);
    return html`
      <small ?hidden=${list.length}>No TV or receiver found on HDMI ${store.portInfo(this.pid)?.hdmi}. They show up when the TV is connected and on.</small>
      <div class="devices" ?hidden=${!list.length}>
        ${list.map((d) => html`<hdmi-device pid=${this.pid} .device=${d} ?input=${d === holder}></hdmi-device>`)}
      </div>
    `;
  }
});

/** A TV or receiver: power, volume and mute, where it plays from, and the port's input when it holds it. */
define("hdmi-device", class extends Live {
  static properties = { pid: {}, device: { attribute: false }, input: { type: Boolean } };

  static css = css`
    .controls { margin-top: 8px; gap: 6px; }
    .controls button, .controls option-select::part(select) { padding: 3px 9px; min-height: 30px; font-size: var(--fs-m); }
    .controls span { font-size: var(--fs-m); }
    button.pw { flex: none; width: 32px; height: 32px; border-radius: 50%; color: var(--muted); }
    button.pw.on { color: var(--ok); border-color: var(--ok); background: var(--ok-soft); }
  `;

  render() {
    // the port can stop before its list draws again
    const snap = store.port(this.pid)?.snap;
    if (!snap) return nothing;
    const id = this.pid, d = this.device, c = d.capabilities || {}, s = this.state, on = s.power === "on", off = !!s.power && !on;
    const sources = this.input ? snap.devices.find((x) => x.id === "bus")?.capabilities?.source?.options || [] : [];
    const keys = c.volume ? [...VOLUME_KEYS, s.muted ? ["unmute", "Unmute", "Unmute"] : ["mute", "Mute", "Mute"]] : [];
    const power = `power:${id}:${d.id}`;
    return html`
      <list-item boxed inline heading=${d.name} detail=${this.status()}>
        ${c.power ? iconButton(ICON.power, `Turn ${d.name} ${on ? "off" : "on"}`, () => store.act(power, () => store.power(id, d.id)), { cls: on ? "pw on" : "pw", disabled: store.busy(power) }) : nothing}
        <div slot="more" class="row controls" ?hidden=${!sources.length && !c.volume && !c.audio_input}>
          <span class="muted" ?hidden=${!sources.length}>Input</span>
          <option-select
            ?hidden=${!sources.length}
            label="Input"
            placeholder="Unknown"
            .options=${sources.map((o) => [o.id, o.name])}
            .value=${snap.state.bus.source}
            @pick=${(e) => this.apply({ device: "bus", source: e.detail })}
          ></option-select>
          ${keys.map(([step, text, label]) => html`
            <button ?disabled=${off} aria-label=${label} title=${label} @click=${() => this.apply({ device: d.id, volume: step })}>${text}</button>
          `)}
          <span class="muted" ?hidden=${!c.audio_input}>from</span>
          <option-select
            ?hidden=${!c.audio_input}
            ?disabled=${off}
            label=${d.name + " plays from"}
            placeholder="Choose"
            .options=${(c.audio_input?.options || []).map((o) => [o.id, o.name])}
            .value=${s.audio_input}
            @pick=${(e) => this.apply({ device: d.id, audio_input: e.detail })}
          ></option-select>
        </div>
      </list-item>
    `;
  }

  get state() {
    return store.port(this.pid).snap.state.devices[this.device.id] || {};
  }

  status() {
    const s = this.state;
    if (s.online === false) return "Offline";
    const power = s.power ? (s.power === "on" ? "On" : "Standby") : "";
    const volume = s.volume != null ? `Volume ${s.volume}${s.muted ? ", muted" : ""}` : "";
    return [power, volume].filter(Boolean).join(", ") || KINDS[this.device.kind] || "Device";
  }

  apply(target) {
    store.run(store.apply(this.pid, target));
  }
});

/** The HDMI-CEC settings of a port, when HDMI-CEC is on for it. */
define("cec-settings", class extends Live {
  static properties = { pid: {} };

  static css = css`
    .found { display: flex; gap: 12px; padding: 5px 0; }
    .gap { flex: none; width: 38px; }
    .nest { margin-top: 6px; border-left: 2px solid var(--line); padding-left: 12px; }
    list-item button { padding: 2px 9px; font-size: var(--fs-m); }
  `;

  render() {
    const pid = this.pid;
    if (!store.draft("p:" + pid)?.cec.enabled) return nothing;
    const n = store.portInfo(pid).hdmi, node = store.port(pid)?.snap?.info?.node, f = (k) => `p:${pid}|cec.${k}`, devices = store.portDevices(pid), disabled = store.disabledDevices(pid).filter((d) => d.id !== "bus");
    return html`
      <card-section heading="HDMI-CEC">
        <form-switch
          ?hidden=${!node || !store.draft("l:" + node)}
          f=${`l:${node}|tv_keys`}
          label="TV keys control the music"
          hint="Play, pause, next and previous on the TV remote work the phone; the TV's volume keys change this board's volume. To turn the TV or receiver on when music plays, add a Rule under Activities."
        ></form-switch>
        <form-switch
          f=${f("report_events")}
          label="Report HDMI-CEC actions over MQTT"
          hint=${`Remote keys, power and input changes seen on HDMI ${n} are published as MQTT events. Other apps and Home Assistant automations can act on them.`}
        ></form-switch>
        <form-switch
          f=${f("mqtt_controls")}
          label="Offer device controls over MQTT"
          hint=${`Home Assistant gets switches and buttons for the devices on HDMI ${n}: power, volume, mute, input and remote keys. Off: it only shows their state.`}
        ></form-switch>
        <form-switch
          f=${f("audio_system")}
          label="Act as the sound system"
          hint=${`The board takes the receiver role on HDMI ${n}. The TV then mutes its own speakers and sends its volume and mute keys here. Only without a receiver.`}
        ></form-switch>
        <div class="found">
          <span class="gap"></span>
          <span class="grow">
            Devices found
            <small>A disabled device leaves Home, Activities and Home Assistant until it is enabled again. Devices without HDMI-CEC show up in the TV's Input list after the TV is switched to them once.</small>
            <div class="nest">
              ${devices.map((d) => html`
                <list-item plain inline heading=${d.name} detail=${KINDS[d.kind] || "Device"}>
                  <button @click=${() => this.rename(d)}>Rename</button>
                  <button @click=${() => this.disable(d)}>Disable</button>
                </list-item>
              `)}
              ${disabled.map((d) => html`
                <list-item plain inline heading=${d.name} detail=${"Disabled · " + (KINDS[d.kind] || "Device")}>
                  ${actButton(`turn:${pid}:${d.id}`, "Enable", () => store.turnDevice(pid, d.id, "enable"))}
                </list-item>
              `)}
              <small ?hidden=${devices.length || disabled.length}>None yet.</small>
            </div>
          </span>
        </div>
      </card-section>
    `;
  }

  rename(d) {
    ask({ heading: "Rename " + d.name, text: "Empty: the name the device gives itself.", value: d.name, ok: "Rename", empty: true, work: (name) => store.renameDevice(this.pid, d.id, name) });
  }

  disable(d) {
    ask({ heading: "Disable " + d.name + "?", text: "It leaves Home and Activities, and its Home Assistant entities are removed. Enable it again here.", ok: "Disable", work: () => store.turnDevice(this.pid, d.id, "disable") });
  }
});
