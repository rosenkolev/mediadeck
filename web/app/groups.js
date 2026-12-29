// Groups: outputs that play the same sound, in sync, and the dialog to create or edit one.
import { css, html } from "./lit.js";
import { ICON, Live, actButton, define } from "./base.js";
import { LIMITS, store } from "./store.js";
import { Dialog, openDialog } from "./dialogs.js";

const edit = (group) => openDialog("group-dialog", { group });

define("groups-page", class extends Live {
  render() {
    const groups = store.sound.groups;
    return html`
      <page-head key="groups">
        <button class="primary" @click=${() => edit()}>Create group</button>
      </page-head>
      ${groups.map((g) => html`<group-panel .group=${g}></group-panel>`)}
      <page-card ?hidden=${groups.length}>
        <div class="note">No groups yet. A group plays the same sound on two or more outputs.</div>
      </page-card>
    `;
  }
});

/** A group: the level of each of its outputs, and Edit and Remove. */
define("group-panel", class extends Live {
  static properties = { group: { attribute: false } };

  static css = css`
    .actions { margin-top: 16px; }
    volume-slider { padding-top: 5px; }
  `;

  render() {
    const g = this.group, player = store.sound.players.find((x) => x.id === g.id);
    return html`
      <fold-panel key=${g.id} ?open=${store.ui.open[g.id]} .icon=${ICON.groups} heading=${g.name} about=${g.outputs.map(store.outputName).join(" + ")}>
        <span slot="right" class="badge ok" ?hidden=${!player || !store.playing(player)}>playing</span>
        <h3>Level of each output</h3>
        ${g.outputs.map((d) => this.level(d))}
        <div class="row actions">
          <button @click=${() => edit(g)}>Edit</button>
          ${actButton("group:" + g.id, "Remove", () => store.removeGroup(g.id))}
        </div>
      </fold-panel>
    `;
  }

  level(device) {
    const o = store.sound.outputs.find((x) => x.device === device);
    return html`
      <info-row label=${store.outputName(device)}>
        ${o?.enabled
          ? html`<volume-slider .value=${o.volume} label=${"Level of " + o.name} .set=${(v) => store.outputVolume(device, v)}></volume-slider>`
          : html`<small>Off</small>`}
      </info-row>
    `;
  }
});

/** Creates or edits a group (none: a new one): a title, a default volume and the outputs. */
define("group-dialog", class extends Dialog {
  static properties = { group: { attribute: false }, name: { state: true }, volume: { state: true }, picked: { state: true } };

  static css = css`
    label { display: block; margin-bottom: 4px; }
    input[type=text] { width: 100%; }
    .field { margin: 0 0 14px; }
    fieldset { border: 1px solid var(--line); border-radius: 10px; padding: 0; margin: 4px 0 0; }
    .choice { display: flex; gap: 10px; align-items: center; padding: 9px 12px; margin: 0; cursor: pointer; }
    .choice + .choice { border-top: 1px solid var(--line); }
    .choice input { width: 16px; height: 16px; accent-color: var(--accent); }
    small { margin-top: 6px; }
    .warn { color: var(--warn); }
  `;

  connectedCallback() {
    super.connectedCallback();
    const g = this.group;
    Object.assign(this, { name: g?.name || "", volume: g?.default_volume ?? store.sound.volume, picked: [...(g?.outputs || [])] });
  }

  frame() {
    const g = this.group;
    return { heading: g ? "Edit group" : "Create group", ok: g ? "Save" : "Create", ready: this.name.trim() && this.picked.length >= LIMITS.groupOutputs };
  }

  body() {
    return html`
      <div class="field">
        <label for="title">Title</label>
        <input type="text" id="title" maxlength=${LIMITS.name} .value=${this.name} placeholder="For example: Speakers" autocomplete="off" @input=${(e) => (this.name = e.target.value)}>
      </div>
      <div class="field">
        <label for="volume">Default volume</label>
        <input type="number" id="volume" min="0" max=${LIMITS.volume} .value=${String(this.volume ?? "")} @input=${(e) => (this.volume = e.target.value)}>
      </div>
      <div id="outputs">Outputs</div>
      <fieldset aria-labelledby="outputs">
        ${store.sound.outputs.map((o) => this.choice(o))}
      </fieldset>
      <small>Pick two or more.</small>
      <small class="warn" role="status">${this.warning()}</small>
    `;
  }

  opened() {
    this.renderRoot.querySelector("#title").focus();
  }

  choice(o) {
    const g = this.group, mine = g?.outputs.includes(o.device), off = !o.enabled && !mine;
    const other = store.sound.groups.find((x) => x.id !== g?.id && x.outputs.includes(o.device));
    return html`
      <label class="choice">
        <input type="checkbox" .checked=${this.picked.includes(o.device)} ?disabled=${off} @change=${(e) => this.pick(o.device, e.target.checked)}>
        <span class="grow">${o.name}</span>
        <small ?hidden=${!off && !other}>${off ? "off" : `moves from ${other?.name}`}</small>
      </label>
    `;
  }

  pick(device, on) {
    this.picked = on ? [...this.picked, device] : this.picked.filter((d) => d !== device);
  }

  // An output is in one group at most; a group left with fewer than two is removed.
  warning() {
    const gone = store.sound.groups.filter((x) => x.id !== this.group?.id && x.outputs.filter((d) => !this.picked.includes(d)).length < LIMITS.groupOutputs);
    return gone.map((x) => `The group "${x.name}" will be removed: it would have fewer than two outputs.`).join(" ");
  }

  confirm() {
    const volume = Math.min(LIMITS.volume, Math.max(0, +this.volume || 0));
    this.submit(() => store.saveGroup({ id: this.group?.id || "", name: this.name.trim(), default_volume: volume, outputs: this.picked }));
  }
});
