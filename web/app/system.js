// System: the setup check, how the board and its connections are doing, then the details.
import { css, html } from "./lit.js";
import { Live, define } from "./base.js";
import { store } from "./store.js";

// Each Module: [name, how it is doing, ok | warn | bad].
function moduleLines() {
  const said = { on: ["On", "ok"], off: ["Off", "bad"], not_found: ["Not found", "warn"], failed: ["Stopped after errors", "warn"] };
  return (store.sound.modules || []).map((m) => {
    const [text, state] = said[m.state] || [m.state, "warn"];
    // What it adds while it runs: its Sources, Outputs, Device controls and so on.
    const adds = (m.contributions || []).map((c) => c.title).join(", ");
    const detail = m.detail || adds;
    return [m.title, detail ? `${text}: ${detail}` : text, state];
  });
}

// The status lines: [name, what it says, ok | warn | bad].
function statusLines() {
  const { sound: s, tv } = store, st = s.status, m = s.mqtt, n = s.stats;
  const peers = (tv?.peers || []).map((p) => [p.info.name, `${p.info.app} ${p.info.version} · ${p.online ? "online" : "offline"}`, p.online ? "ok" : "bad"]);
  return [
    ["MQTT broker", ...(m.broker ? ["Connected · " + m.broker, "ok"] : m.enabled ? ["Not connected. Set MQTT_HOST, or MQTT_ENABLED=false.", "bad"] : ["Off (MQTT_ENABLED)", "bad"])],
    ["Bluetooth", ...(!st.bluez_ok ? ["BlueZ not reachable", "bad"] : !st.adapter_ok ? ["No Bluetooth adapter", "bad"] : [`${s.pairing_secs_left > 0 ? "Pairing" : "Ready"} · ${st.adapter_address}`, "ok"])],
    ["HDMI-CEC", ...(!tv ? ["No HDMI-CEC adapter (/dev/cecN) was found at start: TV control is off.", "bad"] : [tv.ports.map((p) => `HDMI ${p.hdmi}${p.enabled ? "" : " (off)"}`).join(", "), tv.ports.some((p) => p.enabled) ? "ok" : "bad"])],
    ["Video", ...videoLine()],
    ["Sound", ...(n.decode_errors || n.underruns ? [`${n.decode_errors} decode errors, ${n.underruns} underruns`, "warn"] : ["No errors", "ok"])],
    ...peers,
    ["Page password", ...(s.password ? ["Set (WEB_PASSWORD)", "ok"] : ["Not set: anyone on your network can open this page. Set WEB_PASSWORD when installing.", "warn"])],
  ];
}

// The screen's decoders: the one of the last video, and whether the kernel offers hardware ones.
function videoLine() {
  const v = store.sound.screen;
  if (!v || v.state === "off") return ["Off: no output is set to “Video & Audio”, or the Display Module is off", ""];
  const hw = v.hardware_decoders || [], last = v.decoder ? `Last video: ${v.decoder}, ${hw.includes(v.decoder) ? "hardware" : "software"}` : "";
  if (!hw.length) return [[last, "Decoded in software: this board's kernel offers no video decoder GStreamer can use. 1080p plays on most boards."].filter(Boolean).join(" · "), "warn"];
  return [[last, "Hardware decoders: " + hw.join(", ")].filter(Boolean).join(" · "), v.decoder && !hw.includes(v.decoder) ? "warn" : "ok"];
}

// The details: [name, what it says].
function detailLines() {
  const { sound: s, tv } = store, n = s.stats;
  const ports = (tv?.ports || []).map((p) => {
    const snap = store.port(p.id)?.snap;
    return [`HDMI ${p.hdmi}`, p.device + (snap ? ` · address ${snap.state.bus.physical_address || "none"} · id ${snap.info.node}` : p.enabled ? " · not running" : " · off")];
  });
  const sessions = store.portIds().flatMap((id) => store.port(id)?.snap?.sessions || []).map((x) => `${x.owner}: ${x.held.map((h) => `${h.device} ${h.field}`).join(", ")}`);
  return [
    ...ports,
    ["Bluetooth adapter", s.status.adapter_address || "None"],
    ["Sound", `${n.packets} packets · ${n.decode_errors} decode errors · ${n.underruns} underruns`],
    ["Open sessions", sessions.join("; ") || "None"],
    ["Video decoders", s.screen?.decoders?.join(", ") || "None"],
    ...store.problems("info").map((p) => [p.title, p.detail]),
  ];
}

// The HDMI cabling the TVs and receivers report: [Device, "input N of Device"].
function connectionLines() {
  const a = store.sound.activities || {}, devices = a.devices || [];
  const name = (key) => devices.find((d) => `${d.port}/${d.id}` === key)?.name || key;
  const cable = (c) => ({ hdmi: "HDMI", optical: "Optical", coaxial: "Coaxial", analog: "Analog" })[c.cable] || c.cable;
  return (a.connections || []).filter((c) => !c.drawn).map((c) => [name(c.from), `${cable(c)} ${c.input} of ${name(c.to)}`]);
}

define("system-page", class extends Live {
  static properties = { checking: { state: true } };

  static css = css`
    .dot { margin-right: 4px; }
    .dot.ok { background: var(--ok); }
    h3 { margin-top: 14px; }
    .log { max-height: 220px; overflow: auto; font: var(--fs-s)/1.6 ui-monospace, monospace; background: var(--bg); border: 1px solid var(--line); border-radius: 8px; padding: 8px 10px; overflow-wrap: anywhere; }
  `;

  render() {
    const problems = store.problems(), log = store.ui.log;
    return html`
      <page-head key="system"></page-head>
      <page-card heading="Setup" ?warn=${problems.length}>
        <button slot="actions" ?disabled=${this.checking} @click=${this.check}>${this.checking ? "Checking…" : "Check again"}</button>
        ${problems.map((p) => html`<problem-item .problem=${p}></problem-item>`)}
        <div class="muted" ?hidden=${problems.length}>Everything needed is in place.</div>
      </page-card>
      <page-card heading="Modules">
        ${moduleLines().map(([name, value, state]) => html`
          <info-row quiet label=${name}>
            <span class="dot ${state}"></span>
            ${value}
          </info-row>
        `)}
      </page-card>
      <page-card heading="Connections" ?hidden=${!store.sound.activities?.devices?.length}>
        ${connectionLines().map(([from, to]) => html`<info-row quiet label=${from}>${to}</info-row>`)}
        <drawn-connections></drawn-connections>
      </page-card>
      <page-card heading="Status">
        ${statusLines().map(([name, value, state]) => html`
          <info-row quiet label=${name}>
            <span class="dot ${state}"></span>
            ${value}
          </info-row>
        `)}
      </page-card>
      <fold-panel key="diag" ?open=${store.ui.open.diag} heading="Diagnostics">
        ${detailLines().map(([name, value]) => html`<info-row quiet label=${name}>${value}</info-row>`)}
        <div ?hidden=${!store.tv}>
          <h3>Events</h3>
          <div class="log">
            ${log.length ? log.map((line) => html`${line}<br>`) : "None yet."}
          </div>
        </div>
      </fold-panel>
    `;
  }

  async check() {
    this.checking = true;
    await store.run(store.checkAgain());
    this.checking = false;
  }
});

/** A setup problem: what is wrong, how to fix it, with a Copy button, and where to read more. */
define("problem-item", class extends Live {
  static properties = { problem: { attribute: false }, copied: { state: true } };

  static css = css`
    pre { white-space: pre-wrap; overflow-wrap: anywhere; margin: 10px 0; padding: 8px 10px; border: 1px solid var(--line); border-radius: 8px; background: var(--card); font: var(--fs-code)/1.5 ui-monospace, monospace; }
  `;

  render() {
    const p = this.problem, fix = p.fix?.join("\n") || "";
    return html`
      <list-item heading=${p.title} detail=${p.detail}>
        <div slot="more">
          <pre ?hidden=${!fix}>${fix}</pre>
          <button ?hidden=${!fix} @click=${this.copy}>${this.copied || "Copy"}</button>
          <a ?hidden=${!p.help} href=${p.help || "#"} target="_blank" rel="noopener">More help</a>
        </div>
      </list-item>
    `;
  }

  async copy() {
    this.copied = (await copyText(this.problem.fix.join("\n"))) ? "Copied" : "Select and copy";
  }
});

// navigator.clipboard is there only on https and localhost. The board is mostly opened over http:
// there it copies from a hidden text field.
async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (e) {
    const field = Object.assign(document.createElement("textarea"), { value: text, readOnly: true });
    field.style.cssText = "position: fixed; opacity: 0; pointer-events: none";
    document.body.append(field);
    field.select();
    const copied = document.execCommand("copy");
    field.remove();
    return copied;
  }
}
