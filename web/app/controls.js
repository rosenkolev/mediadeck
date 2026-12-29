// The page's building blocks: the section header, cards, fold-out panels, list items, labeled rows,
// selects, form fields kept until Save, volume sliders and the Save row.
import { css, html, nothing } from "./lit.js";
import { Base, ICON, Live, actButton, define, iconButton } from "./base.js";
import { LIMITS, store } from "./store.js";

/** The sections of the page, in the order of the menu. */
export const SECTIONS = {
  home: { title: "Home", icon: ICON.home, about: "What plays now, its volume, and the TV and receiver." },
  phones: { title: "Phones", icon: ICON.phone, about: "Phones that play here and work as a TV remote." },
  outputs: { title: "Outputs", icon: ICON.speaker, about: "Each sound output of the board. To play the same on several, create a group." },
  groups: { title: "Groups", icon: ICON.groups, about: "Outputs in a group play the same sound, in sync." },
  settings: { title: "Settings", icon: ICON.settings, about: "Modules, Activities, names, audio, Bluetooth, DLNA and HDMI-CEC." },
  system: { title: "System", icon: ICON.system, about: "How the board and its connections are doing." },
};
// Sections with a Save row of their own.
const FORMS = ["outputs", "settings"];

const box = css`
  :host { background: var(--card); border: 1px solid var(--line); border-radius: 12px; margin: 0 0 10px; box-shadow: var(--shadow); }
`;

/** The top of a section: its title and the actions in the slot, then an error and unsaved changes. */
define("page-head", class extends Live {
  static properties = { key: {} };

  static css = css`
    header { display: flex; align-items: flex-end; justify-content: space-between; gap: 12px; flex-wrap: wrap; margin-bottom: 14px; }
    header p { margin: 4px 0 0; }
  `;

  render() {
    const section = SECTIONS[this.key], msg = store.ui.msg;
    return html`
      <header>
        <div>
          <h1>${section.title}</h1>
          <p class="muted">${section.about}</p>
        </div>
        <div class="row"><slot></slot></div>
      </header>
      <page-card warn role="alert" ?hidden=${!msg}>
        <div class="row">
          <span class="grow">${msg}</span>
          ${iconButton(ICON.x, "Close", store.dismiss)}
        </div>
      </page-card>
      <save-row notice ?hidden=${FORMS.includes(this.key)}></save-row>
    `;
  }
});

/** A card, with a heading and actions (slot "actions") when it has a heading. */
define("page-card", class extends Base {
  static properties = { heading: {}, warn: { type: Boolean, reflect: true } };

  static css = [box, css`
    :host { padding: 16px; }
    :host([warn]) { border-color: color-mix(in srgb, var(--warn) 45%, var(--line)); background: var(--warn-soft); --muted: var(--text); }
    .head { display: flex; justify-content: space-between; align-items: center; gap: 10px; margin-bottom: 14px; }
    @media (max-width: 520px) { :host { padding: 14px; } }
  `];

  render() {
    return html`
      <div class="head" ?hidden=${!this.heading}>
        <h2>${this.heading}</h2>
        <slot name="actions"></slot>
      </div>
      <slot></slot>
    `;
  }
});

/** A card that folds out. The page remembers it open by its key. Slot "right": next to the title. */
define("fold-panel", class extends Base {
  static properties = { key: {}, open: { type: Boolean }, heading: {}, about: {}, icon: { attribute: false } };

  static css = [box, css`
    summary { display: flex; align-items: center; gap: 10px; padding: 10px 14px; cursor: pointer; list-style: none; border-radius: 12px; }
    summary::-webkit-details-marker { display: none; }
    .chevron { color: var(--muted); transition: transform .15s; display: inline-flex; }
    summary:hover .chevron { color: var(--text); }
    details[open] .chevron { transform: rotate(90deg); }
    .body { padding: 0 14px 12px; }
    .body::before { content: ""; display: block; border-top: 1px solid var(--line); padding-top: 10px; }
  `];

  render() {
    return html`
      <details ?open=${this.open} @toggle=${(e) => store.setOpen(this.key, e.target.open)}>
        <summary>
          <span class="chevron">${ICON.chevron}</span>
          <div class="av" ?hidden=${!this.icon}>${this.icon}</div>
          <div class="grow">
            <b>${this.heading}</b>
            <small ?hidden=${!this.about}>${this.about}</small>
          </div>
          <slot name="right"></slot>
        </summary>
        <div class="body"><slot></slot></div>
      </details>
    `;
  }
});

/** A titled part of a card, under a line. */
define("card-section", class extends Base {
  static properties = { heading: {} };

  static css = css`
    :host { border-top: 1px solid var(--line); margin-top: 10px; padding-top: 10px; }
  `;

  render() {
    return html`
      <h3>${this.heading}</h3>
      <slot></slot>
    `;
  }
});

/**
 * A line of a list: an icon, a heading and a detail, and what is in the slot on its right. Slot
 * "more": below the heading. inline: the detail on the heading's line. plain: no line above.
 * boxed: a box of its own.
 */
define("list-item", class extends Base {
  static properties = {
    icon: { attribute: false },
    heading: {},
    detail: {},
    inline: { type: Boolean, reflect: true },
    plain: { type: Boolean, reflect: true },
    boxed: { type: Boolean, reflect: true },
  };

  static css = css`
    :host { display: flex; align-items: center; flex-wrap: wrap; gap: 12px; padding: 8px 0; border-top: 1px solid var(--line); }
    :host([plain]) { gap: 10px; padding: 4px 0; border: 0; }
    :host([boxed]) { align-items: flex-start; gap: 8px; padding: 10px 12px; border: 1px solid var(--line); border-radius: 10px; background: var(--bg); }
    .text { flex: 1 1 180px; min-width: 0; }
    :host([inline]) .text > small { display: inline; }
    :host([inline]) .text > small::before { content: "· "; }
    :host([plain]) b { font-weight: 400; }
  `;

  render() {
    return html`
      <div class="av" ?hidden=${!this.icon}>${this.icon}</div>
      <div class="text">
        <b>${this.heading}</b>
        <small ?hidden=${!this.detail}>${this.detail}</small>
        <slot name="more"></slot>
      </div>
      <div class="row"><slot></slot></div>
    `;
  }
});

/** A line with a label on the left, what is in the slot on the right, and a hint under it. quiet: a muted label. */
define("info-row", class extends Base {
  static properties = { label: {}, hint: {}, quiet: { type: Boolean, reflect: true } };

  static css = css`
    :host { display: grid; grid-template-columns: minmax(140px, 170px) minmax(0, 1fr); gap: 0 14px; align-items: start; padding: 3px 0; }
    .label { padding-top: 5px; font-weight: 500; }
    :host([quiet]) .label { padding-top: 0; font-weight: 400; color: var(--muted); }
    :host([quiet]) .value { overflow-wrap: anywhere; }
    small { margin-top: 2px; }
    @media (max-width: 520px) {
      :host { grid-template-columns: 1fr; }
      .label { padding-top: 5px; }
    }
  `;

  render() {
    return html`
      <span class="label">${this.label}</span>
      <div class="value">
        <slot></slot>
        <small ?hidden=${!this.hint}>${this.hint}</small>
      </div>
    `;
  }
});

/**
 * A select of [value, text] options; a value not in the list is added. After each update it shows
 * value, also when the user picked another one that did not take. placeholder: shown while value is
 * empty. Sends "pick" with the picked value. Its select is part "select", for styles.
 */
define("option-select", class extends Live {
  static properties = { value: {}, options: { attribute: false }, label: {}, placeholder: {}, disabled: { type: Boolean } };

  static css = css`
    :host { display: inline-block; }
    select { width: 100%; }
  `;

  render() {
    const v = this.value, list = this.options || [], empty = v == null || v === "";
    const all = empty || list.some(([x]) => String(x) === String(v)) ? list : [...list, [v, v]];
    return html`
      <select part="select" aria-label=${this.label ?? nothing} ?disabled=${this.disabled} @change=${this.pick}>
        ${empty && this.placeholder ? html`<option value="" disabled>${this.placeholder}</option>` : nothing}
        ${all.map(([x, text]) => html`<option value=${x}>${text}</option>`)}
      </select>
    `;
  }

  updated() {
    this.renderRoot.querySelector("select").value = String(this.value ?? "");
  }

  pick(e) {
    this.dispatchEvent(new CustomEvent("pick", { detail: e.target.value }));
  }
});

/**
 * A labeled setting kept until Save. f names the part and the path in it: "a|outputs.0.name".
 * type: text, number or select (with options, [value, text] each; number: its values are numbers).
 */
define("form-field", class extends Live {
  static properties = { f: {}, label: {}, hint: {}, type: {}, min: {}, max: {}, step: {}, options: { attribute: false }, number: { type: Boolean } };

  static css = css`
    input, option-select { display: block; width: 100%; max-width: 340px; }
    input[type=number] { max-width: 110px; }
  `;

  constructor() {
    super();
    this.type = "text";
  }

  render() {
    const value = store.val(this.f), text = this.type === "text";
    return html`
      <info-row label=${this.label} hint=${this.hint ?? nothing}>
        ${this.type === "select"
          ? html`<option-select label=${this.label} .options=${this.options} .value=${value} @pick=${(e) => this.set(e.detail)}></option-select>`
          : html`<input type=${this.type} aria-label=${this.label} .value=${String(value ?? "")} min=${this.min ?? nothing} max=${this.max ?? nothing} step=${this.step ?? nothing} maxlength=${text ? LIMITS.name : nothing} autocomplete="off" @input=${text ? (e) => this.set(e.target.value) : nothing} @change=${(e) => this.set(e.target.value)}>`}
      </info-row>
    `;
  }

  set(value) {
    store.edit(this.f, this.type === "number" || this.number ? +value : value);
  }
});

/** An on/off setting, kept until Save; bare: the switch alone; disabled: shown, not changed. */
define("form-switch", class extends Live {
  static properties = { f: {}, label: {}, hint: {}, bare: { type: Boolean, reflect: true }, disabled: { type: Boolean } };

  static css = css`
    :host([bare]) { display: inline-block; }
    label { display: flex; gap: 12px; align-items: flex-start; padding: 5px 0; cursor: pointer; }
    :host([bare]) label { padding: 0; }
    input { appearance: none; flex: none; width: 38px; height: 22px; padding: 0; margin: 1px 0 0; border-radius: 11px; background: var(--line); border: 0; position: relative; cursor: pointer; transition: background .15s; }
    input::after { content: ""; position: absolute; top: 3px; left: 3px; width: 16px; height: 16px; border-radius: 50%; background: #fff; box-shadow: 0 1px 2px rgba(0,0,0,.25); transition: left .15s; }
    input:checked { background: var(--accent); }
    input:checked::after { left: 19px; }
    input:disabled { opacity: .5; cursor: not-allowed; }
  `;

  render() {
    return html`
      <label>
        <input type="checkbox" role="switch" .checked=${!!store.val(this.f)} ?disabled=${this.disabled} aria-label=${this.label} @change=${(e) => store.edit(this.f, e.target.checked)}>
        <span ?hidden=${this.bare}>
          ${this.label}
          <small ?hidden=${!this.hint}>${this.hint}</small>
        </span>
      </label>
    `;
  }
});

/** A volume. set(volume) returns a promise; the slider keeps its place until it is done. */
define("volume-slider", class extends Base {
  static properties = { value: { type: Number }, label: {}, set: { attribute: false }, moving: { state: true } };

  static css = css`
    :host { display: flex; align-items: center; gap: 12px; min-width: 0; }
    input { flex: 1; }
    span { width: 30px; text-align: right; font-variant-numeric: tabular-nums; }
  `;

  render() {
    const v = this.moving ?? this.value ?? 0;
    return html`
      <input type="range" min="0" max=${LIMITS.volume} .value=${String(v)} aria-label=${this.label} @input=${(e) => (this.moving = +e.target.value)} @change=${this.commit}>
      <span>${v}</span>
    `;
  }

  async commit(e) {
    await store.run(this.set(+e.target.value));
    this.moving = undefined;
  }
});

/** Save and Discard for the forms. notice: only when there are changes, as a note. */
define("save-row", class extends Live {
  static properties = { notice: { type: Boolean, reflect: true } };

  static css = css`
    :host(:not([notice])) { margin: 4px 0 14px; }
    .row { gap: 12px; }
    :host([notice]) .save { order: 1; }
  `;

  render() {
    const changes = store.dirty(), notice = this.notice;
    return html`
      <div class="row ${notice ? "note" : ""}" ?hidden=${notice && !changes}>
        <span class="grow" ?hidden=${!notice}>Changes in Outputs or Settings are not saved yet.</span>
        <span class="save">${actButton("save", "Save", store.save, "primary")}</span>
        <button ?hidden=${!changes} @click=${store.discard}>Discard</button>
        <small role="status" ?hidden=${notice}>${store.ui.saved || (changes ? "Not saved yet" : "")}</small>
      </div>
    `;
  }
});
