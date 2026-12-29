// The page: the brand, the sections (a sidebar on wide screens, a tab bar on phones) and the open
// section, or the password form.
import { css, html } from "./lit.js";
import { Base, ICON, Live, define } from "./base.js";
import { api } from "./api.js";
import { store } from "./store.js";
import { SECTIONS } from "./controls.js";
import "./home.js";
import "./phones.js";
import "./outputs.js";
import "./groups.js";
import "./settings.js";
import "./system.js";
import "./activities.js";

const PAGES = {
  home: html`<home-page></home-page>`,
  phones: html`<phones-page></phones-page>`,
  outputs: html`<outputs-page></outputs-page>`,
  groups: html`<groups-page></groups-page>`,
  settings: html`<settings-page></settings-page>`,
  system: html`<system-page></system-page>`,
};

define("media-deck", class extends Live {
  static css = css`
    .shell { display: grid; grid-template-columns: 232px minmax(0, 1fr); max-width: 1080px; margin: 0 auto; min-height: 100vh; }
    .side { position: sticky; top: 0; height: 100vh; padding: 20px 14px; border-right: 1px solid var(--line); display: flex; flex-direction: column; gap: 18px; }
    .brand { display: flex; align-items: center; gap: 10px; padding: 0 4px; }
    .brand .name { display: flex; align-items: baseline; gap: 7px; }
    .brand b { font-size: var(--fs-2xl); line-height: 1.2; font-weight: 750; letter-spacing: -.02em; }
    .brand b span { color: var(--accent); }
    .brand small { font-size: var(--fs-s); line-height: 1.35; }
    .logo { flex: none; display: grid; place-items: center; width: 38px; height: 38px; border-radius: 10px; background: var(--accent); color: var(--on-accent); }
    nav { display: flex; flex-direction: column; gap: 2px; }
    nav button { position: relative; display: flex; align-items: center; gap: 12px; width: 100%; border: 0; background: none; padding: 9px 12px; border-radius: 8px; color: var(--muted); font-weight: 500; text-align: left; }
    nav button:hover:not(:disabled) { background: var(--soft); color: var(--text); }
    nav button[aria-current=page] { background: var(--accent-soft); color: var(--accent); font-weight: 600; }
    nav .dot { margin-left: auto; }
    main { padding: 28px 32px 120px; min-width: 0; }
    .page { max-width: 720px; }
    @media (max-width: 760px) {
      .shell { display: block; }
      .side { position: static; height: auto; border: 0; padding: 14px 16px 0; }
      nav { position: fixed; z-index: 5; left: 0; right: 0; bottom: 0; flex-direction: row; gap: 0; background: var(--card); border-top: 1px solid var(--line); padding: 6px 4px calc(6px + env(safe-area-inset-bottom)); }
      nav button { flex: 1; flex-direction: column; gap: 2px; padding: 5px 2px; font-size: var(--fs-xs); text-align: center; }
      nav button[aria-current=page] { background: none; }
      nav .dot { position: absolute; top: 4px; left: calc(50% + 8px); }
      main { padding: 16px 16px 150px; }
    }
  `;

  render() {
    const { sound, ui } = store, ready = !ui.login && sound && store.saved("a");
    return html`
      <div class="shell">
        <aside class="side">
          <div class="brand">
            <div class="logo">${ICON.speaker}</div>
            <div class="grow">
              <div class="name">
                <b>Media<span>Deck</span></b>
                <small>${sound?.version}</small>
              </div>
              <small>Sound, screen and TV</small>
            </div>
            <span class="badge warn" ?hidden=${!ui.offline}>offline</span>
          </div>
          <nav aria-label="Sections" ?hidden=${!ready}>
            ${Object.entries(SECTIONS).filter(([key]) => store.shows("menu", key)).map(([key, s]) => html`
              <button aria-current=${key === ui.section ? "page" : "false"} @click=${() => store.nav(key)}>
                ${s.icon}
                <span>${s.title}</span>
                ${ready ? this.mark(key) : ""}
              </button>
            `)}
          </nav>
        </aside>
        <main>
          <div class="page">
            ${ui.login ? html`<login-card></login-card>` : ready ? PAGES[store.shows("menu", ui.section) ? ui.section : "home"] : html`<p class="muted">Loading…</p>`}
          </div>
        </main>
      </div>
    `;
  }

  // A dot by a section: Home while something plays, System while the setup has a problem.
  mark(key) {
    if (key === "home" && store.sound.players.some(store.playing)) return html`<span class="dot" aria-label="playing"></span>`;
    if (key === "system" && store.problems().length) return html`<span class="dot warn" aria-label="setup problem"></span>`;
    return "";
  }
});

/** The password form, when the board asks for WEB_PASSWORD. */
define("login-card", class extends Base {
  render() {
    return html`
      <page-card heading="Password">
        <p class="muted">This page needs the password set with WEB_PASSWORD.</p>
        <form class="row" @submit=${this.open}>
          <input type="password" class="grow" autocomplete="current-password" aria-label="Password">
          <button class="primary">Open</button>
        </form>
      </page-card>
    `;
  }

  open(e) {
    e.preventDefault();
    api.saveToken(this.renderRoot.querySelector("input").value.trim());
    location.reload();
  }
});

// #outputs-cec1 opens a section and a panel; the old TV page's #cec1 opens that port's panel.
for (const k of location.hash.slice(1).split("-").filter(Boolean)) {
  if (SECTIONS[k]) store.ui.section = k;
  else if (/^cec\d+$/.test(k)) Object.assign(store.ui, { section: "outputs", wantPort: k });
  else store.ui.open[k] = true;
}
store.start();
