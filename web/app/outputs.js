// Outputs: each sound output of the board, and the HDMI ports no output is known to play on.
import { css, html, nothing } from "./lit.js";
import { ICON, Live, define } from "./base.js";
import { LIMITS, store } from "./store.js";
import "./tv.js";

// The device rows of both panels.
const deviceCss = css`
  .device { padding-top: 6px; }
`;

define("outputs-page", class extends Live {
  render() {
    return html`
      <page-head key="outputs">
        <button @click=${() => store.run(store.restoreVolumes())}>Default volumes</button>
      </page-head>
      ${store.draft("a").outputs.map((o, i) => html`<output-panel .index=${i}></output-panel>`)}
      ${store.unmatched().map((pid) => html`<port-panel pid=${pid}></port-panel>`)}
      <page-card heading="All outputs">
        <form-switch
          f="a|keep_hdmi_on"
          label="Force keep HDMI ON"
          hint="For receivers that drop HDMI in standby or on input change. Changes the host's HDMI port settings until reboot or turned off; turn off before rewiring."
        ></form-switch>
        <form-switch
          f="a|restore_default_volumes"
          label="Reset volumes to their defaults"
          hint="When playback starts after 5 minutes of silence. Groups too."
        ></form-switch>
      </page-card>
      <save-row></save-row>
    `;
  }
});

/** A sound output (index in the form's outputs): on or off, its name, audio and the HDMI port it plays on. */
define("output-panel", class extends Live {
  static properties = { index: { type: Number } };

  static css = deviceCss;

  render() {
    const o = store.draft("a").outputs[this.index], f = (k) => `a|outputs.${this.index}.${k}`;
    if (!o) return nothing;
    const pid = store.portOf(o.device), port = pid && store.portInfo(pid), card = store.cards.find((x) => x.id === o.device);
    const hdmi = !!port || !!card?.hdmi, [state, kind, title] = this.state(o);
    const about = [o.device, port ? `HDMI ${port.hdmi}` : "", pid && store.draft("p:" + pid)?.cec.enabled ? "HDMI-CEC" : ""].filter(Boolean).join(" · ");
    const mixers = [["", "Software"], ["auto", "Hardware (auto)"], ...(card?.mixers || []).map((m) => [m, "Hardware: " + m])];
    return html`
      <fold-panel
        key=${o.device}
        ?open=${store.ui.open[o.device] || (!!pid && pid === store.ui.wantPort)}
        .icon=${hdmi ? ICON.tv : o.device === "default" ? ICON.plug : ICON.speaker}
        heading=${o.name}
        about=${about}
      >
        <div slot="right" class="row">
          <span class="badge ${kind}" title=${title}>${state}</span>
          <form-switch bare f=${f("enabled")} label=${o.name + " on"}></form-switch>
        </div>
        <form-field f=${f("name")} label="Name"></form-field>
        <form-field
          f=${f("use_for")}
          type="select"
          .options=${[["audio", "Audio"], ...(hdmi || o.use_for === "video" ? [["video", "Video & Audio"]] : []), ["control", "Control only"]]}
          label="Use for"
          hint=${o.use_for === "video" ? "Photos and videos show on this screen, its sound plays here. One output can show them." : o.use_for === "control" ? "Plays nothing: only its TV or receiver is controlled." : nothing}
        ></form-field>
        <info-row label="Device" hint=${o.device === "default" ? "The card the system picks. It can be one of the other outputs: do not turn on both, or the second one is busy." : nothing}>
          <div class="device"><code>${o.device}</code></div>
        </info-row>
        <info-row label="HDMI-CEC" ?hidden=${!pid || !store.draft("p:" + pid)}>
          <form-switch f=${`p:${pid}|cec.enabled`} label="Enable"></form-switch>
          <small>Controls the TV and receiver on HDMI ${port?.hdmi} through <code>${port?.device}</code>. They show up on Home and in Home Assistant.</small>
        </info-row>
        <card-section heading="Audio">
          <form-field
            f=${f("default_volume")}
            type="number"
            min="0"
            max=${LIMITS.volume}
            label="Default volume"
            hint="Its volume when it plays alone, its level when it is in a group."
          ></form-field>
          <form-field
            f=${f("delay_ms")}
            type="number"
            min="0"
            max="2000"
            step="10"
            label="Delay (ms)"
            hint=${hdmi ? "Usually 0. TVs are 50–150 ms late: set that delay on the other outputs of the group." : "Lines this output up with slower ones in its group (TVs are 50–150 ms late)."}
          ></form-field>
          <form-field f=${f("mixer")} type="select" .options=${mixers} label="Volume control"></form-field>
          <form-switch
            f=${f("share")}
            label="Share with other programs"
            hint="Other programs can play on this card at the same time, through ALSA dmix. Off: MediaDeck holds the card while it plays and for 10 s after."
            ?hidden=${!/^(plug)?hw:/.test(o.device)}
          ></form-switch>
        </card-section>
        ${o.use_for === "video" ? html`<card-section heading="Video">
          <form-field
            f=${f("lip_sync_ms")}
            type="number"
            min="-1000"
            max="1000"
            step="10"
            label="Lip sync (ms)"
            hint="Sound ahead of the lips: make it later (positive). Behind: earlier (negative). Applies from the next video."
          ></form-field>
        </card-section>` : nothing}
        ${pid ? html`<cec-settings pid=${pid}></cec-settings>` : nothing}
      </fold-panel>
    `;
  }

  // What it does now, a kind for its color, and the board's own words.
  state(o) {
    if (!store.saved("a").outputs.some((x) => x.device === o.device && x.enabled)) return ["off", "", "off"];
    const st = store.sound.players.flatMap((p) => p.output_states || []).find((x) => x.device === o.device)?.state || "idle";
    const word = st.split(":")[0];
    return [word, word === "playing" ? "ok" : /^(unavailable|error|no signal)/.test(st) ? "warn" : "", st];
  }
});

/** An HDMI port that no output is known to play on: TV control only. */
define("port-panel", class extends Live {
  static properties = { pid: {} };

  static css = deviceCss;

  render() {
    const pid = this.pid, p = store.portInfo(pid), cfg = store.draft("p:" + pid);
    if (!cfg) return nothing;
    return html`
      <fold-panel
        key=${pid}
        ?open=${store.ui.open[pid] || pid === store.ui.wantPort}
        .icon=${ICON.tv}
        heading=${`HDMI ${p.hdmi}`}
        about=${["TV control", cfg.cec.enabled ? "HDMI-CEC" : "off"].join(" · ")}
      >
        <form-switch slot="right" bare f=${`p:${pid}|cec.enabled`} label=${`HDMI ${p.hdmi} HDMI-CEC`}></form-switch>
        <info-row label="Device" hint="No output is known to play on this port yet. MediaDeck learns it the first time an HDMI output plays to the receiver or TV here.">
          <div class="device"><code>${p.device}</code></div>
        </info-row>
        <cec-settings pid=${pid}></cec-settings>
      </fold-panel>
    `;
  }
});
