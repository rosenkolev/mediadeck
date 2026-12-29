// What the board says, the forms until Save, the page's own state and the calls that change them.
// Components read it and draw again on each change (see Live in base.js).
import { api } from "./api.js";

/** The limits the board sets. */
export const LIMITS = { name: 40, bluetoothName: 248, volume: 100, groupOutputs: 2 };
/** What an HDMI-CEC device is, in words. */
export const KINDS = { tv: "TV", audio_system: "Receiver", playback: "Player", recorder: "Recorder", tuner: "Tuner" };

export const store = (() => {
  const SOUND_POLL_MS = 1500, TV_POLL_MS = 5000, CHECK_WAIT_MS = 2500, SAVED_MS = 4000, EVENT_BURST_MS = 300, LOG_LINES = 200;
  // Not a TV or receiver: the bus itself, and the board's own sound system.
  const HIDDEN_DEVICES = ["bus", "board_audio"];
  // Rules an earlier page wrote for "Turn on and switch to this board"; rules edited by hand stay.
  const managed = (r) => ["idle", "phone_connected", "phone_disconnected"].includes(r.when) || (r.when === "playing" && (r.source || "any") === "any");

  const board = {
    sound: null, // the sound state (api/state)
    cards: [], // the sound cards of the board (api/outputs)
    tv: null, // TV control (tv/api/ports); null without an HDMI-CEC adapter
    ports: {}, // by port id (cecN): { snap, cfg }
    phones: [], // paired phones, with their keyboard flag (tv/api/phones)
    links: { links: [], gateways: [] },
  };
  // The settings as the board uses them (saved) and the forms until Save (draft), by part:
  // "m" the Modules' switches, "a" the sound, "b" the board's TV settings, "p:cecN" an HDMI port, "l:node" a port's link.
  let saved = {}, draft = {};
  const ui = { section: "home", tab: "", open: {}, wantPort: "", saved: "", msg: "", login: false, offline: false, log: [] };

  // --- changes, and actions with their errors
  const bus = new EventTarget();
  const notify = () => bus.dispatchEvent(new Event("change"));

  function subscribe(f) {
    bus.addEventListener("change", f);
    return () => bus.removeEventListener("change", f);
  }

  api.whenPasswordNeeded(() => {
    ui.login = true;
    notify();
  });

  /** Waits for an action; its error shows at the top of the page. */
  async function run(work) {
    try {
      return await work;
    } catch (e) {
      ui.msg = e.message;
      notify();
    }
  }

  // Actions that run now, by key. A second click does nothing until the first one ends.
  const running = new Set();

  /** Starts work() unless the action of this key still runs; like run(), its error shows on the page. */
  async function act(key, work) {
    if (running.has(key)) return;
    running.add(key);
    notify();
    try {
      return await run(work());
    } finally {
      running.delete(key);
      notify();
    }
  }

  const clone = (x) => JSON.parse(JSON.stringify(x ?? null));
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

  // --- the forms. A field names its part and the path in it: "a|outputs.0.name".
  const read = (obj, path) => path.split(".").reduce((o, k) => o?.[k], obj);

  function write(obj, path, value) {
    const keys = path.split("."), last = keys.pop();
    keys.reduce((o, k) => o[k], obj)[last] = value;
  }

  function val(f) {
    const [part, path] = f.split("|");
    return read(draft[part], path);
  }

  function edit(f, value) {
    const [part, path] = f.split("|");
    write(draft[part], path, value);
    ui.saved = "";
    notify();
  }

  // A part keeps its form while it has changes; else the form follows the board. True when the board's
  // value is another one.
  function loaded(part, value) {
    const other = !same(saved[part], value);
    if (!(part in draft) || same(draft[part], saved[part])) draft[part] = clone(value);
    saved[part] = value;
    return other;
  }

  const changed = (part) => !same(saved[part], draft[part]);

  function discard() {
    draft = clone(saved);
    ui.saved = "";
    notify();
  }

  // --- the page's own state
  function show(changes) {
    Object.assign(ui, changes);
    notify();
  }

  /**
   * A part of the page that a Module adds ("menu" "phones", "settings" "dlna"): shown while that
   * Module is on. A part no Module adds is always shown.
   */
  function shows(place, part) {
    const owners = (board.sound?.modules || []).filter((m) => (m.parts || []).some((p) => p.place === place && p.part === part));
    return !owners.length || owners.some((m) => m.state === "on");
  }

  function nav(section) {
    scrollTo(0, 0);
    show({ section, msg: "" });
  }

  function setOpen(key, open) {
    ui.open[key] = open;
    if (!open) ui.wantPort = "";
  }

  // --- players and HDMI ports
  const outputName = (device) => board.sound.outputs.find((o) => o.device === device)?.name || device;
  // Phones' music has play and pause; a DLNA stream counts as playing until it is paused.
  const playing = (p) => (p.source === "bluetooth" ? p.id === board.sound.phones_play_on && board.sound.playback === "playing" : p.source === "network" && p.network?.state !== "PAUSED_PLAYBACK");
  const portIds = () => (board.tv?.ports || []).map((p) => p.id);
  const portInfo = (id) => board.tv?.ports.find((p) => p.id === id);
  const cecOn = (id) => portInfo(id)?.enabled && portInfo(id)?.started;
  /** The TVs and receivers of a port, without the bus and the board itself. */
  const portDevices = (id) => (board.ports[id]?.snap?.devices || []).filter((d) => !HIDDEN_DEVICES.includes(d.id));

  // The HDMI port an output plays on: the one whose address the output learned from its receiver or TV.
  function portOf(device) {
    const address = board.sound.outputs.find((o) => o.device === device)?.hdmi_address;
    return address ? portIds().find((id) => board.ports[id]?.snap?.state?.bus?.physical_address === address) : undefined;
  }

  const unmatched = () => portIds().filter((id) => !draft.a.outputs.some((o) => portOf(o.device) === id));

  function problems(level) {
    const all = [...(board.sound.problems || []), ...portIds().flatMap((id) => board.ports[id]?.snap?.problems || [])];
    const unique = all.filter((p, i) => all.findIndex((x) => x.id === p.id && x.title === p.title) === i);
    return unique.filter((p) => (level === "info" ? p.level === "info" : p.level !== "info"));
  }

  // --- loading. The page draws again only when the board says something new. A load and an action can
  // ask for the same thing at once: the newest answer is kept, an older one that comes after it is dropped.
  const loads = {};

  /** Counts a load of key; the check it gives says whether no newer one has started since. */
  function newest(key) {
    const n = (loads[key] = (loads[key] || 0) + 1);
    return () => n === loads[key];
  }

  async function loadSound() {
    const fresh = newest("sound");
    let next = board.sound, offline = false;
    try {
      next = await api.call("api/state");
    } catch (e) {
      offline = !ui.login;
    }
    if (!fresh() || (offline === ui.offline && same(next, board.sound))) return;
    board.sound = next;
    ui.offline = offline;
    notify();
  }

  async function loadConfig(cards) {
    const fresh = newest("config");
    const cardList = cards ? await api.call("api/outputs").catch(() => board.cards) : board.cards;
    const [a, m] = await Promise.all([api.call("api/config"), api.call("api/modules")]);
    if (!fresh()) return;
    // The cards of the board that are not outputs yet, so they can be turned on.
    for (const c of cardList) {
      if (!a.outputs.some((o) => o.device === c.id)) a.outputs.push({ device: c.id, name: c.name, enabled: false, delay_ms: 0, volume: LIMITS.volume, default_volume: LIMITS.volume, mixer: "", use_for: "audio", lip_sync_ms: 0 });
    }
    const other = !same(cardList, board.cards);
    board.cards = cardList;
    const modules = loaded("m", m);
    if (loaded("a", a) || modules || other) notify();
  }

  async function loadPort(id) {
    const p = portInfo(id);
    if (!p) return;
    const fresh = newest("p:" + id);
    const [snap, cfg] = await Promise.all([p.started ? api.call(`tv/${id}/api/state`).catch(() => null) : null, api.call(`tv/${id}/api/config`).catch(() => null)]);
    const next = { snap, cfg };
    if (!fresh() || same(next, board.ports[id])) return;
    board.ports[id] = next;
    if (cfg) loaded("p:" + id, cfg);
    notify();
  }

  async function loadTv() {
    const fresh = newest("tv");
    const ports = await api.call("tv/api/ports").catch(() => null);
    if (!fresh()) return;
    let other = !same(ports, board.tv);
    board.tv = ports;
    if (!ports) return other && notify();
    await Promise.all(portIds().map(loadPort));
    const [b, phones, links] = await Promise.all([
      api.call("tv/api/config").catch(() => null),
      api.call("tv/api/phones").catch(() => board.phones),
      api.call("api/links").catch(() => board.links),
    ]);
    if (!fresh()) return;
    if (b) other = loaded("b", b) || other;
    other = other || !same(phones, board.phones) || !same(links, board.links);
    Object.assign(board, { phones, links });
    for (const g of links.gateways) {
      const link = links.links.find((l) => l.gateway === g.info.node) || { gateway: g.info.node, rules: [], auto: false };
      other = loaded("l:" + g.info.node, link) || other;
    }
    listen();
    if (other) notify();
  }

  const loadAll = (cards) => Promise.all([loadSound(), loadConfig(cards), loadTv()]);

  // Events of every running port, newest first. They come in bursts (a held volume key): one reload per burst.
  const streams = {}, bursts = {};

  function listen() {
    for (const p of board.tv.ports) {
      if (!p.started || streams[p.id]) continue;
      const s = api.events(`tv/${p.id}/api/events`);
      s.onmessage = (m) => {
        ui.log.unshift(`${new Date().toLocaleTimeString()} HDMI ${p.hdmi} ${m.data}`);
        ui.log.length = Math.min(ui.log.length, LOG_LINES);
        notify();
        clearTimeout(bursts[p.id]);
        bursts[p.id] = setTimeout(() => loadPort(p.id), EVENT_BURST_MS);
      };
      streams[p.id] = s;
    }
    for (const id of Object.keys(streams)) {
      if (!board.tv.ports.some((p) => p.id === id && p.started)) {
        streams[id].close();
        delete streams[id];
      }
    }
  }

  /**
   * Loads now and then every ms, while the page is in view: a hidden tab does not keep the board busy.
   * A poll waits for the last one to answer. Back in view, it loads at once.
   */
  function poll(ms, load) {
    let loading = false;
    const tick = async () => {
      if (loading || document.visibilityState !== "visible") return;
      loading = true;
      try {
        await load();
      } finally {
        loading = false;
      }
    };
    setInterval(tick, ms);
    document.addEventListener("visibilitychange", tick);
  }

  function start() {
    run(loadAll(true));
    poll(SOUND_POLL_MS, loadSound);
    poll(TV_POLL_MS, () => Promise.all([loadConfig().catch(() => {}), loadTv()]));
  }

  // --- actions. Each returns a promise: pass it to run() or act() to show its error.
  const soon = () => setTimeout(loadSound, EVENT_BURST_MS);
  const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const thenPort = (id) => () => loadPort(id);

  async function saveGroup(group) {
    const r = await api.send("api/groups", group);
    show({ open: { ...ui.open, [r.id]: true } });
    await loadSound();
  }

  /** Changes a device on an HDMI port: { device, power | volume | source | audio_input }. */
  async function apply(id, target) {
    const r = await api.send(`tv/${id}/api/cmd`, { id: "web-" + Date.now(), from: "web", action: "apply", targets: [target] });
    show({ msg: (r?.results || []).filter((x) => !x.ok).map((x) => x.message || x.error).join(". ") });
    await loadPort(id);
  }

  function power(id, device) {
    const s = board.ports[id].snap.state.devices[device] || {};
    return apply(id, { device, power: s.power === "on" ? "standby" : "on" });
  }

  // Phone keys work at once; other board settings wait for Save.
  async function saveKeys(value) {
    const b = clone(saved.b);
    b.hid.enabled = value !== "off";
    if (b.hid.enabled) b.hid.target = value;
    await api.send("tv/api/config", b, "PUT");
    if (draft.b) draft.b.hid = clone(b.hid);
    saved.b = b;
    notify();
  }

  // The links of the ports as the board keeps them: those not on this page stay as they are.
  function linkList(parts) {
    const shown = parts.map((k) => draft[k].gateway);
    const list = board.links.links.filter((l) => !shown.includes(l.gateway));
    for (const l of parts.map((k) => draft[k])) {
      if (l.auto || board.links.links.some((x) => x.gateway === l.gateway)) list.push({ ...l, rules: (l.rules || []).filter((r) => !managed(r)) });
    }
    return list;
  }

  async function save() {
    const done = [];
    let restart = false;
    try {
      // Modules first: a Module turned on takes the settings saved after it.
      if (changed("m")) {
        await api.send("api/modules", draft.m, "PUT");
        done.push("m");
      }
      if (changed("a")) {
        // Cards that were never turned on stay out of the list.
        const a = { ...clone(draft.a), volume: board.sound.volume };
        a.outputs = a.outputs.filter((o) => o.enabled || board.sound.outputs.some((x) => x.device === o.device));
        restart = !!(await api.send("api/config", a, "PUT"))?.restart_needed;
        done.push("a");
      }
      if (saved.b && changed("b")) {
        await api.send("tv/api/config", draft.b, "PUT");
        done.push("b");
      }
      for (const id of portIds()) {
        const k = "p:" + id, d = draft[k], v = saved[k];
        if (!v || !changed(k)) continue;
        // The port opens or closes first; its other settings then go to the running port.
        if (d.cec.enabled !== v.cec.enabled) await api.send(`tv/api/ports/${id}/enabled`, { enabled: d.cec.enabled });
        if (!same({ ...d, cec: { ...d.cec, enabled: v.cec.enabled } }, v)) await api.send(`tv/${id}/api/config`, d, "PUT");
        done.push(k);
      }
      const links = Object.keys(draft).filter((k) => k.startsWith("l:"));
      if (links.some(changed)) {
        await api.send("api/links", linkList(links), "PUT");
        done.push(...links);
      }
      ui.saved = restart ? "Saved. Restart the app to apply all changes." : "Saved.";
    } catch (e) {
      ui.saved = "Not saved: " + e.message;
    }
    await loadAll(true);
    for (const k of done) draft[k] = clone(saved[k]);
    notify();
    setTimeout(() => show({ saved: "" }), SAVED_MS);
  }

  return {
    // what the board says
    get sound() {
      return board.sound;
    },
    get cards() {
      return board.cards;
    },
    get tv() {
      return board.tv;
    },
    get phones() {
      return board.phones;
    },
    port: (id) => board.ports[id],
    ui,

    // drawing again, and actions with their errors
    subscribe,
    run,
    act,
    busy: (key) => running.has(key),

    // the forms: the settings as the board uses them, and as edited until Save
    saved: (part) => saved[part],
    draft: (part) => draft[part],
    val,
    edit,
    dirty: () => Object.keys(saved).some(changed),
    discard,
    save,

    // the page
    start,
    refresh: () => loadSound(),
    nav,
    setOpen,
    setTab: (tab) => show({ tab }),
    dismiss: () => show({ msg: "" }),

    // players and HDMI ports
    outputName,
    playing,
    portIds,
    portInfo,
    cecOn,
    portDevices,
    /** The devices of a port the user turned off. */
    disabledDevices: (id) => board.ports[id]?.snap?.disabled || [],
    portOf,
    unmatched,
    problems,
    shows,

    // actions
    media: (action) => api.send("api/media/" + action).then(soon),
    pair: () => api.send(board.sound.pairing_secs_left > 0 ? "api/pair/cancel" : "api/pair").then(soon),
    /** connect, disconnect, remove or play */
    phone: (address, action) => api.send(`api/devices/${address}/${action}`).then(soon),
    phonesPlayOn: (player) => api.send("api/phones/player", { player }).then(loadSound),
    /** start or end an Activity */
    activity: (id, action) => act("activity", () => api.send(`api/activities/${id}/${action}`).then(loadSound)),
    /** stop, pause or resume what the screen shows */
    screen: (action) => act("screen", () => api.send("api/screen/" + action).then(loadSound)),
    restoreVolumes: () => api.send("api/outputs/restore").then(loadSound),
    playerVolume: (id, volume) => api.send(`api/players/${encodeURIComponent(id)}/volume`, { volume }).then(loadSound),
    outputVolume: (device, volume) => api.send("api/outputs/volume", { device, volume }).then(loadSound),
    renameBluetooth: (name) => api.send("api/bluetooth-name", { name }).then(loadSound),
    checkAgain: () => api.send("api/checks").then(() => pause(CHECK_WAIT_MS)).then(() => loadAll()),
    saveGroup,
    removeGroup: (id) => api.call("api/groups/" + encodeURIComponent(id), { method: "DELETE" }).then(loadSound),
    apply,
    power,
    /** An empty name gives the device back the name it reports. */
    renameDevice: (id, device, name) => api.send(`tv/${id}/api/devices/${device}/name`, { name }).then(thenPort(id)),
    /** disable or enable a device of a port, saved */
    turnDevice: (id, device, turn) => api.send(`tv/${id}/api/devices/${device}/${turn}`).then(thenPort(id)),
    saveKeys,
  };
})();
