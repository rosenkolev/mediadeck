// What every component builds on: the shared styles, the component classes, the icons and the
// buttons. The colors and text sizes are custom properties set on the page (index.html).
import { LitElement, css, html, svg } from "./lit.js";
import { store } from "./store.js";

export const shared = css`
  :host { display: block; }
  :host([hidden]), [hidden] { display: none !important; }
  * { box-sizing: border-box; }
  h1 { font-size: var(--fs-3xl); line-height: 1.25; margin: 0; letter-spacing: -.01em; }
  h2 { font-size: var(--fs-xl); margin: 0; }
  h3 { font-size: var(--fs-s); margin: 0 0 8px; text-transform: uppercase; letter-spacing: .06em; color: var(--muted); font-weight: 600; }
  p { margin: 0 0 10px; }
  small { display: block; font-size: var(--fs-m); color: var(--muted); line-height: 1.4; }
  code { font: var(--fs-code) ui-monospace, SFMono-Regular, Menlo, monospace; background: var(--soft); padding: 1px 6px; border-radius: 5px; overflow-wrap: anywhere; }
  a { color: var(--accent); }
  .muted { color: var(--muted); }
  .grow { flex: 1 1 0; min-width: 0; }
  .row { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }

  button, select, input { font: inherit; color: inherit; }
  button { background: var(--card); border: 1px solid var(--line); border-radius: 8px; padding: 6px 12px; cursor: pointer; font-weight: 500; }
  button:hover:not(:disabled) { background: var(--soft); }
  button:disabled { opacity: .4; cursor: default; }
  button.primary { background: var(--accent); border-color: var(--accent); color: var(--on-accent); font-weight: 600; }
  button.primary:hover:not(:disabled) { background: var(--accent); filter: brightness(1.08); }
  button.ghost { background: none; border-color: transparent; }
  button.icon { display: inline-flex; align-items: center; justify-content: center; width: 34px; height: 34px; padding: 0; }
  select, input[type=text], input[type=number], input[type=password] { background: var(--card); border: 1px solid var(--line); border-radius: 8px; padding: 4px 10px; min-height: 32px; }
  select { padding-right: 6px; }
  :is(button, select, input, summary):focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  input[type=range] { accent-color: var(--accent); margin: 0; min-width: 90px; height: 22px; cursor: pointer; }

  .av { flex: none; width: 32px; height: 32px; border-radius: 10px; display: grid; place-items: center; background: var(--soft); color: var(--muted); }
  .badge { display: inline-flex; align-items: center; gap: 5px; font-size: var(--fs-s); font-weight: 500; padding: 1px 9px; border-radius: 99px; background: var(--soft); color: var(--muted); white-space: nowrap; }
  .badge.ok { background: var(--ok-soft); color: var(--ok); }
  .badge.warn { background: color-mix(in srgb, var(--warn) 16%, transparent); color: var(--warn); }
  .dot { display: inline-block; flex: none; width: 8px; height: 8px; border-radius: 50%; background: var(--ok); }
  .dot.bad { background: var(--muted); }
  .dot.warn { background: var(--warn); }
  .note { padding: 10px 12px; border-radius: 10px; background: var(--soft); color: var(--muted); font-size: var(--fs-l); margin-bottom: 8px; }
  .note.live { background: var(--accent-soft); color: var(--text); }
`;

/** Registers a component under its tag and gives it back. */
export function define(tag, component) {
  customElements.define(tag, component);
  return component;
}

/** A component with the shared styles; its own go in static css. */
export class Base extends LitElement {
  static css = css``;

  static get styles() {
    return [shared, this.css];
  }
}

/** A component that draws again whenever the store changes. */
export class Live extends Base {
  connectedCallback() {
    super.connectedCallback();
    this.stop = store.subscribe(() => this.requestUpdate());
  }

  disconnectedCallback() {
    super.disconnectedCallback();
    this.stop();
  }
}

// --- icons
const I = (paths, fill, size = 18) => html`
  <svg width=${size} height=${size} viewBox="0 0 24 24" fill=${fill ? "currentColor" : "none"} stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    ${paths}
  </svg>
`;

export const ICON = {
  home: I(svg`<path d="M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z"/>`),
  phone: I(svg`<rect x="6" y="2" width="12" height="20" rx="2.5"/><path d="M11 18h2"/>`),
  speaker: I(svg`<rect x="5" y="2" width="14" height="20" rx="2.5"/><circle cx="12" cy="14" r="3.5"/><path d="M12 6.5h.01"/>`),
  groups: I(svg`<path d="m12 3 9 4.5-9 4.5-9-4.5z"/><path d="m3 12 9 4.5 9-4.5"/><path d="m3 16.5 9 4.5 9-4.5"/>`),
  settings: I(svg`<path d="M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1"/><circle cx="15" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="18" r="2"/>`),
  system: I(svg`<path d="M3 12h4l3-8 4 16 3-8h4"/>`),
  tv: I(svg`<rect x="2" y="4" width="20" height="13" rx="2"/><path d="M8 21h8M12 17v4"/>`),
  x: I(svg`<path d="M6 6l12 12M18 6 6 18"/>`, false, 16),
  vol: I(svg`<path d="M11 5 6 9H3v6h3l5 4z"/><path d="M15.5 8.5a5 5 0 0 1 0 7"/>`),
  chevron: I(svg`<path d="m9 6 6 6-6 6"/>`),
  plug: I(svg`<path d="M9 2v6M15 2v6M6 8h12v4a6 6 0 0 1-12 0zM12 18v4"/>`),
  power: I(svg`<path d="M12 3v8"/><path d="M6.3 6.3a8 8 0 1 0 11.4 0"/>`, false, 15),
  play: I(svg`<path d="M7 4v16l13-8z"/>`, true),
  pause: I(svg`<path d="M6 4h4v16H6zM14 4h4v16h-4z"/>`, true),
  prev: I(svg`<path d="M5 5v14"/><path d="M19 5 8 12l11 7z"/>`, true),
  next: I(svg`<path d="M19 5v14"/><path d="M5 5l11 7-11 7z"/>`, true),
};

// --- buttons. Plain buttons, so the shared button styles and the page's own apply to them.

/** A button with an icon only: label is its name for screen readers and its tooltip. */
export const iconButton = (icon, label, onClick, { cls = "ghost", disabled = false } = {}) => html`
  <button class="icon ${cls}" aria-label=${label} title=${label} ?disabled=${disabled} @click=${onClick}>
    ${icon}
  </button>
`;

/** A button for an action of the board, off while that action (key) runs; see store.act(). */
export const actButton = (key, text, work, cls = "") => html`
  <button class=${cls} ?disabled=${store.busy(key)} @click=${() => store.act(key, work)}>
    ${text}
  </button>
`;
