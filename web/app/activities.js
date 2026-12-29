// Activities of the user's own, the Rules that start and end them, and the cables the user drew.
// Built-in Activities (Music, All off) come from the board and are not edited here.
import { css, html } from "./lit.js";
import { Live, define } from "./base.js";
import { api } from "./api.js";
import { store } from "./store.js";
import { Dialog, openDialog } from "./dialogs.js";

const FIELDS = [["power", "Power"], ["source", "TV shows"], ["system_audio", "Receiver plays the board"]];
const VALUES = { power: [["on", "On"], ["standby", "Standby"]], system_audio: [["on", "On"], ["off", "Off"]] };
const EVENTS = [["playing", "Playback starts"], ["stopped", "Playback stops"], ["phone_connected", "A phone connects"], ["phone_disconnected", "A phone disconnects"], ["remote_key", "A TV remote key"]];
const SOURCES = [["", "Any source"], ["bluetooth", "Phones"], ["network", "DLNA"], ["video", "Video"]];
const CABLES = [["optical", "Optical"], ["coaxial", "Coaxial"], ["analog", "Analog"], ["hdmi", "HDMI"]];
const MAX_OWN = 20;

const theater = () => store.sound.activities || { list: [], devices: [], connections: [] };
const devices = () => theater().devices.filter((d) => d.kind !== "board");
/** A Device's name; "port/bus" is the TV's input on that HDMI port. */
const deviceName = (key) => key.endsWith("/bus") ? "TV" : theater().devices.find((d) => `${d.port}/${d.id}` === key)?.name || key;
const activityName = (id) => theater().list.find((a) => a.id === id)?.name || id;
const label = (options, value) => options.find(([v]) => v === value)?.[1] ?? value;

/** Saves a list (own Activities, Rules or drawn Connections) and reloads the page's state. */
async function saveList(what, list) {
  await api.send(`api/activities/${what}`, list, "PUT");
  await store.refresh();
}

const select = (options, value, change, aria) => html`
  <select aria-label=${aria} .value=${value} @change=${(e) => change(e.target.value)}>
    ${options.map(([v, t]) => html`<option value=${v} ?selected=${v === value}>${t}</option>`)}
  </select>
`;

/** Settings: the user's own Activities and the Rules. */
define("activities-card", class extends Live {
  static properties = { own: { state: true }, rules: { state: true } };

  static css = css`
    h3 { margin: 16px 0 4px; }
  `;

  constructor() {
    super();
    Object.assign(this, { own: [], rules: [] });
  }

  connectedCallback() {
    super.connectedCallback();
    this.load();
  }

  async load() {
    [this.own, this.rules] = await Promise.all([api.call("api/activities/own"), api.call("api/activities/rules")]);
  }

  render() {
    if (!devices().length) {
      return html`<page-card heading="Activities"><p class="muted">Activities need a TV or receiver found through HDMI-CEC.</p></page-card>`;
    }
    return html`
      <page-card heading="Activities">
        <p class="muted">An Activity sets your TV and receiver as you want them, and puts back what it changed when it ends. Music and All off are built in.</p>
        ${this.own.map((a, i) => html`
          <list-item heading=${a.name} detail=${a.settings.map(describe).join(", ")}>
            <button @click=${() => this.edit(a, i)}>Edit</button>
            <button @click=${() => this.change(this.own.filter((_, j) => j !== i))}>Remove</button>
          </list-item>
        `)}
        <div class="row"><button ?disabled=${this.own.length >= MAX_OWN} @click=${() => this.edit(null, this.own.length)}>New activity</button></div>
        <h3>Rules</h3>
        <p class="muted">Start or end an Activity when something happens.</p>
        ${this.rules.map((r, i) => html`
          <list-item heading=${ruleText(r)}>
            <button @click=${() => this.changeRules(this.rules.filter((_, j) => j !== i))}>Remove</button>
          </list-item>
        `)}
        <div class="row"><button @click=${this.addRule}>New rule</button></div>
      </page-card>
    `;
  }

  async edit(activity, index) {
    const saved = await openDialog("activity-dialog", { activity, taken: this.own.filter((_, j) => j !== index).map((a) => a.id) });
    if (!saved) return;
    const list = [...this.own];
    list[index] = saved;
    await this.change(list);
  }

  async change(list) {
    await store.run(saveList("own", list));
    await this.load();
  }

  async changeRules(list) {
    await store.run(saveList("rules", list));
    await this.load();
  }

  async addRule() {
    const rule = await openDialog("rule-dialog", {});
    if (rule) await this.changeRules([...this.rules, rule]);
  }
});

/** One setting in words: "Receiver power on", "TV shows this board". */
function describe(s) {
  if (s.field === "source") return `TV shows ${s.value === "board" ? "this board" : deviceName(`${s.port}/${s.value}`)}`;
  return `${deviceName(`${s.port}/${s.device}`)} ${label(FIELDS, s.field).toLowerCase()} ${s.value}`;
}

function ruleText(r) {
  const what = [label(EVENTS, r.when), r.key ? `"${r.key}"` : "", r.source ? `from ${label(SOURCES, r.source).toLowerCase()}` : "", r.player ? `on ${r.player}` : ""].filter(Boolean).join(" ");
  const wait = r.after_secs ? ` for ${r.after_secs} s` : "";
  return `${what}${wait} → ${r.then === "end" ? "end" : "start"} ${activityName(r.activity)}`;
}

/** Make or change an Activity: a name, and what it sets on each Device. */
define("activity-dialog", class extends Dialog {
  static properties = { activity: { attribute: false }, taken: { attribute: false }, name: { state: true }, settings: { state: true }, restore: { state: true } };

  static css = css`
    input[type=text] { width: 100%; }
    .field { margin: 0 0 12px; }
    .line { display: grid; grid-template-columns: 1fr 1fr 1fr auto; gap: 6px; margin: 0 0 6px; }
    select { width: 100%; }
  `;

  connectedCallback() {
    super.connectedCallback();
    const a = this.activity;
    Object.assign(this, { name: a?.name || "", settings: (a?.settings || []).map((s) => ({ ...s })), restore: a?.restore_on_end ?? true });
    if (!this.settings.length) this.addLine();
  }

  frame() {
    return { heading: this.activity ? "Edit activity" : "New activity", ok: "Save", ready: this.name.trim() && this.settings.length };
  }

  body() {
    const ports = [...new Set(devices().map((d) => d.port))];
    const options = [...devices().map((d) => [`${d.port}/${d.id}`, d.name]), ...ports.map((p, i) => [`${p}/bus`, ports.length > 1 ? `TV input (HDMI ${i + 1})` : "TV input"])];
    return html`
      <div class="field">
        <label for="name">Name</label>
        <input type="text" id="name" maxlength="40" .value=${this.name} placeholder="For example: Watch Android box" autocomplete="off" @input=${(e) => (this.name = e.target.value)}>
      </div>
      ${this.settings.map((s, i) => html`
        <div class="line">
          ${select(options, `${s.port}/${s.device}`, (v) => this.set(i, { port: v.split("/")[0], device: v.split("/").slice(1).join("/") }), "Device")}
          ${select(FIELDS, s.field, (v) => this.set(i, { field: v, value: this.values(v, s.port)[0]?.[0] || "" }), "What")}
          ${select(this.values(s.field, s.port), s.value, (v) => this.set(i, { value: v }), "Value")}
          <button aria-label="Remove" @click=${() => (this.settings = this.settings.filter((_, j) => j !== i))}>×</button>
        </div>
      `)}
      <div class="row"><button @click=${this.addLine}>Add a setting</button></div>
      <label class="row"><input type="checkbox" .checked=${this.restore} @change=${(e) => (this.restore = e.target.checked)}> Put back what it changed when it ends</label>
    `;
  }

  /** The values a field takes; "TV shows" lists this board and the Devices on the same port. */
  values(field, port) {
    if (field !== "source") return VALUES[field];
    return [["board", "This board"], ...devices().filter((d) => d.port === port && d.kind === "source").map((d) => [d.id, d.name])];
  }

  addLine() {
    const d = devices()[0];
    if (!d) return;
    this.settings = [...this.settings, { port: d.port, device: d.id, field: "power", value: "on" }];
  }

  set(i, change) {
    this.settings = this.settings.map((s, j) => {
      if (j !== i) return s;
      const next = { ...s, ...change };
      // the TV's source is set on the whole HDMI bus
      return { ...next, device: next.field === "source" ? "bus" : next.device === "bus" ? (devices().find((d) => d.port === next.port)?.id || "tv") : next.device };
    });
  }

  confirm() {
    const name = this.name.trim();
    const base = name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "").slice(0, 28) || "activity";
    let id = this.activity?.id || base;
    for (let n = 2; !this.activity && (this.taken.includes(id) || ["music", "all_off"].includes(id)); n++) id = `${base}_${n}`;
    this.close({ id, name, settings: this.settings, restore_on_end: this.restore });
  }
});

/** A new Rule: when, then, which Activity. */
define("rule-dialog", class extends Dialog {
  static properties = { rule: { state: true } };

  static css = css`
    .field { margin: 0 0 12px; }
    select, input { width: 100%; }
  `;

  connectedCallback() {
    super.connectedCallback();
    this.rule = { when: "playing", player: "", source: "", key: "", then: "start", activity: theater().list[0]?.id || "", after_secs: 0 };
  }

  frame() {
    const r = this.rule;
    return { heading: "New rule", ok: "Add", ready: r.activity && (r.when !== "remote_key" || r.key.trim()) };
  }

  body() {
    const r = this.rule, players = [["", "Any player"], ...store.sound.players.map((p) => [p.id, p.name])];
    const set = (change) => (this.rule = { ...this.rule, ...change });
    return html`
      <div class="field"><label>When</label>${select(EVENTS, r.when, (v) => set({ when: v, key: "" }), "When")}</div>
      <div class="field" ?hidden=${r.when !== "remote_key"}>
        <label for="key">Key</label>
        <input id="key" type="text" maxlength="32" placeholder="For example: red" .value=${r.key} @input=${(e) => set({ key: e.target.value.trim() })}>
      </div>
      <div class="field" ?hidden=${!["playing", "stopped"].includes(r.when)}>${select(SOURCES, r.source, (v) => set({ source: v }), "Source")}</div>
      <div class="field">${select(players, r.player, (v) => set({ player: v }), "Player")}</div>
      <div class="field"><label>Then</label>${select([["start", "Start"], ["end", "End"]], r.then, (v) => set({ then: v }), "Then")}</div>
      <div class="field">${select(theater().list.map((a) => [a.id, a.name]), r.activity, (v) => set({ activity: v }), "Activity")}</div>
      <div class="field">
        <label for="wait">After (seconds)</label>
        <input id="wait" type="number" min="0" max="86400" .value=${String(r.after_secs)} @input=${(e) => set({ after_secs: Math.max(0, +e.target.value || 0) })}>
        <small>The opposite event cancels a rule that still waits: playback starting again keeps the Activity.</small>
      </div>
    `;
  }

  confirm() {
    this.close(this.rule);
  }
});

/** System: cables the user drew, next to the HDMI ones the board found. */
define("drawn-connections", class extends Live {
  static properties = { drawn: { state: true } };

  constructor() {
    super();
    this.drawn = [];
  }

  connectedCallback() {
    super.connectedCallback();
    api.call("api/activities/connections").then((list) => (this.drawn = list)).catch(() => {});
  }

  render() {
    return html`
      ${this.drawn.map((c, i) => html`
        <list-item heading=${`${deviceName(c.from)} → ${label(CABLES, c.cable)} ${c.input} of ${deviceName(c.to)}`}>
          <button @click=${() => this.change(this.drawn.filter((_, j) => j !== i))}>Remove</button>
        </list-item>
      `)}
      <div class="row"><button @click=${this.add}>Add a cable</button></div>
    `;
  }

  async add() {
    const c = await openDialog("connection-dialog", {});
    if (c) await this.change([...this.drawn, c]);
  }

  async change(list) {
    await store.run(saveList("connections", list));
    this.drawn = await api.call("api/activities/connections");
  }
});

/** A cable the board can't see: from a Device to an input of another, named if nothing controls it. */
define("connection-dialog", class extends Dialog {
  static properties = { c: { state: true } };

  static css = css`
    .field { margin: 0 0 12px; }
    select, input { width: 100%; }
  `;

  connectedCallback() {
    super.connectedCallback();
    const first = theater().devices[0];
    this.c = { from: first ? `${first.port}/${first.id}` : "", to: "", input: 1, cable: "optical" };
  }

  frame() {
    return { heading: "Add a cable", ok: "Add", ready: this.c.from.trim() && this.c.to.trim() && this.c.from !== this.c.to };
  }

  body() {
    const c = this.c, set = (change) => (this.c = { ...this.c, ...change });
    return html`
      <datalist id="devices">${theater().devices.map((d) => html`<option value=${`${d.port}/${d.id}`}>${d.name}</option>`)}</datalist>
      <div class="field"><label for="from">From</label><input id="from" list="devices" maxlength="64" .value=${c.from} @input=${(e) => set({ from: e.target.value.trim() })}></div>
      <div class="field"><label>Cable</label>${select(CABLES, c.cable, (v) => set({ cable: v }), "Cable")}</div>
      <div class="field"><label for="to">To</label><input id="to" list="devices" maxlength="64" placeholder="A Device, or a name such as Amplifier" .value=${c.to} @input=${(e) => set({ to: e.target.value.trim() })}></div>
      <div class="field"><label for="input">Input number</label><input id="input" type="number" min="1" max="15" .value=${String(c.input)} @input=${(e) => set({ input: Math.min(15, Math.max(1, +e.target.value || 1)) })}></div>
    `;
  }

  confirm() {
    this.close(this.c);
  }
});

