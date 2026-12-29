// Home: what plays now, its volume, and the TV and receiver.
import { css, html, nothing } from "./lit.js";
import { ICON, Live, define, iconButton } from "./base.js";
import { store } from "./store.js";
import "./tv.js";

define("home-page", class extends Live {
  static css = css`
    .tabs { display: inline-flex; flex-wrap: wrap; gap: 2px; padding: 3px; border-radius: 10px; background: var(--soft); margin-bottom: 16px; }
    .tabs button { display: inline-flex; align-items: center; gap: 6px; border: 0; background: none; border-radius: 8px; padding: 5px 12px; color: var(--muted); }
    .tabs button:hover:not(:disabled) { background: none; color: var(--text); }
    .tabs button[aria-selected=true] { background: var(--card); color: var(--text); font-weight: 600; box-shadow: 0 1px 3px rgba(0,0,0,.12); }
  `;

  render() {
    const sound = store.sound, players = sound.players, problem = store.problems()[0];
    const player = players.find((x) => x.id === store.ui.tab) || players.find((x) => x.id === sound.phones_play_on) || players[0];
    // The TV and receiver on the player's HDMI ports, then those on ports no player plays on.
    const used = new Set(players.flatMap((p) => p.outputs.map(store.portOf)));
    const mine = [...new Set((player?.outputs || []).map(store.portOf).filter(Boolean))].filter(store.cecOn);
    const others = store.portIds().filter((id) => store.cecOn(id) && !used.has(id));
    return html`
      <page-head key="home"></page-head>
      <page-card warn ?hidden=${!problem}>
        <div class="row">
          <b class="grow">${problem?.title}</b>
          <button @click=${() => store.nav("system")}>Open System</button>
        </div>
      </page-card>
      <activity-row></activity-row>
      <page-card heading=${player ? nothing : "Now playing"}>
        <div class="tabs" role="tablist" aria-label="Playing on" ?hidden=${players.length < 2}>
          ${players.map((x) => html`
            <button role="tab" aria-selected=${x.id === player.id} @click=${() => store.setTab(x.id)}>
              <span class="dot" aria-label="playing" ?hidden=${!store.playing(x)}></span>
              ${x.name}
            </button>
          `)}
        </div>
        <now-playing .player=${player}></now-playing>
        <screen-row></screen-row>
        ${mine.map((id) => html`<hdmi-controls pid=${id}></hdmi-controls>`)}
        ${others.map((id) => html`
          <card-section heading="HDMI ${store.portInfo(id).hdmi}">
            <hdmi-controls pid=${id}></hdmi-controls>
          </card-section>
        `)}
      </page-card>
    `;
  }
});

/**
 * The Activities: a button each to switch to it, and End for the one that runs. Ending puts back
 * what it changed (All off leaves things off). Hidden while there is none (no TV found).
 */
define("activity-row", class extends Live {
  render() {
    const list = store.sound.activities?.list || [], busy = store.busy("activity");
    if (!list.length) return nothing;
    const on = list.find((a) => a.active);
    return html`
      <page-card heading="Activities">
        <div class="row">
          ${list.map((a) => html`
            <button class=${a.active ? "primary" : ""} aria-pressed=${a.active ? "true" : "false"} ?disabled=${busy} @click=${() => store.activity(a.id, "start")}>${a.name}</button>
          `)}
          <button ?hidden=${!on} ?disabled=${busy} @click=${() => store.activity(on.id, "end")}>End ${on?.name}</button>
        </div>
      </page-card>
    `;
  }
});

/** A player: what it plays, play, pause and skip, and its volume. None: a note that nothing is on. */
define("now-playing", class extends Live {
  static properties = { player: { attribute: false } };

  static css = css`
    .kicker { text-transform: uppercase; letter-spacing: .06em; font-size: var(--fs-xs); font-weight: 600; }
    .track { font-size: var(--fs-2xl); font-weight: 650; line-height: 1.3; overflow-wrap: anywhere; }
    .chips { margin-top: 8px; gap: 6px; }
    .transport { display: flex; align-items: center; gap: 10px; margin-top: 14px; }
    .transport button { width: 42px; height: 42px; border-radius: 50%; }
    .transport button.main { width: 54px; height: 54px; background: var(--accent); border-color: var(--accent); color: var(--on-accent); }
    .transport button.main:hover:not(:disabled) { background: var(--accent); filter: brightness(1.08); }
    .transport + small { margin-top: 8px; }
    .volume { display: flex; align-items: center; gap: 12px; margin-top: 18px; padding-top: 14px; border-top: 1px solid var(--line); color: var(--muted); }
    .volume volume-slider { flex: 1; color: var(--text); }
  `;

  render() {
    const p = this.player;
    if (!p) return html`<div class="note">No output is on. Turn one on in Outputs.</div>`;
    const [title, by, chips] = this.track();
    // Play, pause and skip go to the phone; a DLNA stream is controlled in the app that plays it.
    const phone = p.id === store.sound.phones_play_on && p.source !== "network" && store.sound.status.devices.some((d) => d.connected);
    const keys = [["previous", ICON.prev, "Previous"], store.playing(p) ? ["pause", ICON.pause, "Pause", "main"] : ["play", ICON.play, "Play", "main"], ["next", ICON.next, "Next"]];
    return html`
      <small class="kicker">Now playing on ${p.name}</small>
      <div class="track">${title}</div>
      <div class="muted">${by}</div>
      <div class="row chips" ?hidden=${!chips.length}>
        ${chips.map((c) => html`<span class="badge">${c}</span>`)}
      </div>
      <div class="transport">
        ${keys.map(([action, icon, label, cls = ""]) => iconButton(icon, label, () => store.run(store.media(action)), { cls, disabled: !phone }))}
      </div>
      <small ?hidden=${p.source !== "network"}>Pause and skip it in the app that plays.</small>
      <div class="volume">
        ${ICON.vol}
        <volume-slider .value=${p.volume ?? 0} label=${"Volume of " + p.name} .set=${(v) => store.playerVolume(p.id, v)}></volume-slider>
      </div>
    `;
  }

  /** The title, who by, and chips about the stream. */
  track() {
    const p = this.player, st = store.sound.status, s = p.stream;
    const chips = s ? [s.codec, `${s.sample_rate / 1000} kHz`, `${s.channels} ch`, s.bitpool ? `bitpool ${s.bitpool}` : ""].filter(Boolean) : [];
    if (p.source === "bluetooth") {
      const phone = st.devices.find((d) => d.address === st.active_device)?.name || "Phone", t = st.track || {};
      return [t.title || phone, [t.artist, t.album].filter(Boolean).join(" — "), [phone, ...chips]];
    }
    if (p.source === "network") return [p.network?.title || "DLNA", "Home Assistant or a DLNA app", chips];
    return ["Nothing playing", "Play from a phone, Home Assistant or a DLNA app", []];
  }
});

/** What the screen shows: a photo or a video, Pause or Resume, and Stop. Hidden while it shows nothing. */
define("screen-row", class extends Live {
  static css = css`
    .screen { display: flex; align-items: center; gap: 10px; margin-top: 18px; padding-top: 14px; border-top: 1px solid var(--line); }
    .screen .grow { overflow-wrap: anywhere; }
    .screen small { display: block; }
    .screen small.warn { color: var(--warn); }
  `;

  render() {
    const s = store.sound.screen, busy = store.busy("screen");
    if (!s || (["off", "black"].includes(s.state) && !s.error)) return nothing;
    const what = s.kind === "photo" ? "Photo" : "Video", time = (ms) => new Date(ms).toISOString().slice(ms >= 3600000 ? 11 : 14, 19);
    const at = s.kind === "video" && s.duration_ms ? ` · ${time(s.position_ms)} / ${time(s.duration_ms)}` : "";
    return html`
      <div class="screen">
        ${ICON.tv}
        <div class="grow">
          <div><b>${what}</b> on the screen${s.state === "paused" ? " (paused)" : s.state === "starting" ? " (opening)" : ""}${at}</div>
          <small class="muted">${s.title || s.uri}</small>
          <small class="warn" ?hidden=${!s.error}>${s.error}</small>
        </div>
        <button ?hidden=${s.kind !== "video" || s.state !== "playing"} ?disabled=${busy} @click=${() => store.screen("pause")}>Pause</button>
        <button ?hidden=${s.kind !== "video" || s.state !== "paused"} ?disabled=${busy} @click=${() => store.screen("resume")}>Resume</button>
        <button ?disabled=${busy} @click=${() => store.screen("stop")}>Stop</button>
      </div>
    `;
  }
});
