// Phones: pairing, the paired phones, where their music plays and what their keys control.
import { html, nothing } from "./lit.js";
import { ICON, Live, actButton, define, iconButton } from "./base.js";
import { store } from "./store.js";
import { ask } from "./dialogs.js";

// What the phone keys can control: the TV, the input it shows, or nothing.
function keyOptions() {
  const tv = store.tv, n = tv.keys_port, p = tv.ports.find((x) => x.hdmi === n);
  return [["tv", `${p?.tv || "TV"} (HDMI ${n})`], ["source", `Current input on HDMI ${n}`], ["off", "Nothing"]];
}

define("phones-page", class extends Live {
  render() {
    const sound = store.sound, open = sound.pairing_secs_left > 0, devices = sound.status.devices;
    const many = sound.players.length > 1, b = store.tv && store.saved("b");
    // The Home Assistant app gets no input devices: phone keys can't work there.
    const keys = b && !store.problems().some((p) => p.id === "home_assistant_app");
    return html`
      <page-head key="phones">
        ${actButton("pair", open ? "Stop pairing" : "Pair new phone", store.pair, open ? "" : "primary")}
      </page-head>
      <page-card>
        <div class="note ${open ? "live" : ""}">
          ${open ? html`Visible as <b>${sound.name}</b> for ${sound.pairing_secs_left} s. Pick it in the phone's Bluetooth settings.` : "Hidden. Paired phones can still connect."}
        </div>
        ${devices.map((d) => html`<phone-item .device=${d}></phone-item>`)}
        <p class="muted" ?hidden=${devices.length}>No paired phones yet.</p>
      </page-card>
      <page-card heading="Playback and remote" ?hidden=${!many && !keys}>
        <info-row label="Phones play on" hint="Music from a phone that plays now moves there." ?hidden=${!many}>
          <option-select
            label="Phones play on"
            .options=${sound.players.map((p) => [p.id, p.name])}
            .value=${sound.phones_play_on}
            @pick=${(e) => store.run(store.phonesPlayOn(e.detail))}
          ></option-select>
        </info-row>
        <info-row label="Phone keys control" hint="With a Bluetooth keyboard app on the phone, its arrow, OK and volume keys work as a TV remote. Volume keys go to the receiver, or to the TV without one." ?hidden=${!keys}>
          <option-select
            label="Phone keys control"
            .options=${b ? keyOptions() : []}
            .value=${b?.hid.enabled ? b.hid.target : "off"}
            @pick=${(e) => store.run(store.saveKeys(e.detail))}
          ></option-select>
        </info-row>
      </page-card>
    `;
  }
});

/** A paired phone: connected or not, playing or not, and what can be done with it. */
define("phone-item", class extends Live {
  static properties = { device: { attribute: false } };

  render() {
    const d = this.device, name = d.name || d.address, key = "phone:" + d.address;
    const active = d.connected && store.sound.source === "bluetooth" && store.sound.status.active_device === d.address;
    return html`
      <list-item .icon=${ICON.phone} heading=${name} detail=${d.address + this.keyboard()}>
        <span class="badge ok" ?hidden=${!d.connected}>${active ? "playing" : "connected"}</span>
        ${d.connected && !active ? actButton(key, "Play from here", () => store.phone(d.address, "play")) : nothing}
        ${actButton(key, d.connected ? "Disconnect" : "Connect", () => store.phone(d.address, d.connected ? "disconnect" : "connect"))}
        ${iconButton(ICON.x, "Remove " + name, () => this.remove(name), { disabled: store.busy(key) })}
      </list-item>
    `;
  }

  // Whether it pairs as a keyboard, so its keys work as a TV remote.
  keyboard() {
    const kb = store.phones.find((p) => p.address === this.device.address.toLowerCase());
    return !kb ? "" : kb.keyboard ? " · keyboard" : " · no keyboard: forget it on the phone and pair again from the keyboard app";
  }

  remove(name) {
    ask({ heading: `Remove ${name}?`, text: "It must pair again to play music or work as a remote.", ok: "Remove", work: () => store.phone(this.device.address, "remove") });
  }
});
