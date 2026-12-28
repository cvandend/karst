// Karst in a browser: the same pairing and the same session as the Android app.
//
// The relay only carries the set-up messages. This side signs its hello and its answer and
// checks the host's signature on the offer, so the relay cannot put itself in the middle.
// The device key is made in the browser, is kept in IndexedDB and cannot be exported.

import { qrSvg } from "./qr.js";

const $ = (id) => document.getElementById(id);
const utf8 = (s) => new TextEncoder().encode(s);
const hex = (b) => [...new Uint8Array(b)].map((x) => x.toString(16).padStart(2, "0")).join("");
const b64 = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const unb64 = (s) => Uint8Array.from(atob(s.trim().replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
const sha256 = async (b) => new Uint8Array(await crypto.subtle.digest("SHA-256", b));
const nonce = () => hex(crypto.getRandomValues(new Uint8Array(16)));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const ECDSA = { name: "ECDSA", namedCurve: "P-256" };
const SIGN = { name: "ECDSA", hash: "SHA-256" };
const PAIR_WITH_RELAY = 2;
const ASK_WITH_RELAY = 4;

// ── The device key ──────────────────────────────────────────────────────────

const Keys = {
  db() {
    return new Promise((done, fail) => {
      const open = indexedDB.open("karst", 1);
      open.onupgradeneeded = () => open.result.createObjectStore("keys");
      open.onsuccess = () => done(open.result);
      open.onerror = () => fail(open.error);
    });
  },
  async pair() {
    if (this.known) return this.known;
    const db = await this.db();
    const stored = await new Promise((done, fail) => {
      const get = db.transaction("keys").objectStore("keys").get("device");
      get.onsuccess = () => done(get.result);
      get.onerror = () => fail(get.error);
    });
    if (stored) return (this.known = stored);
    // Not extractable: a script can sign with it, but the key itself never leaves the browser.
    const made = await crypto.subtle.generateKey(ECDSA, false, ["sign", "verify"]);
    await new Promise((done, fail) => {
      const put = db.transaction("keys", "readwrite").objectStore("keys").put(made, "device");
      put.onsuccess = () => done();
      put.onerror = () => fail(put.error);
    });
    return (this.known = made);
  },
  /** Uncompressed point, as text. */
  async pub() {
    return b64(await crypto.subtle.exportKey("raw", (await this.pair()).publicKey));
  },
  /** r and s, 32 bytes each: what WebCrypto gives is the wire format already. */
  async sign(text) {
    return b64(await crypto.subtle.sign(SIGN, (await this.pair()).privateKey, utf8(text)));
  },
};

async function verify(pub, text, sig) {
  try {
    const key = await crypto.subtle.importKey("raw", pub, ECDSA, false, ["verify"]);
    return await crypto.subtle.verify(SIGN, key, unb64(sig), utf8(text));
  } catch {
    return false;
  }
}

async function hmac(secret, text) {
  const key = await crypto.subtle.importKey("raw", secret, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, utf8(text)));
}

// ── What is kept ────────────────────────────────────────────────────────────

const Store = {
  get(key, fallback) {
    try {
      const v = localStorage.getItem("karst." + key);
      return v === null ? fallback : JSON.parse(v);
    } catch {
      return fallback;
    }
  },
  set(key, value) {
    localStorage.setItem("karst." + key, JSON.stringify(value));
  },
  hosts() {
    return this.get("hosts", []);
  },
  add(host) {
    this.set("hosts", [...this.hosts().filter((h) => h.id !== host.id), host]);
  },
  remove(id) {
    this.set("hosts", this.hosts().filter((h) => h.id !== id));
  },
  /** A host says in every session where it is; kept for the day it sleeps or moves. */
  learn(id, change) {
    this.set("hosts", this.hosts().map((h) => (h.id === id ? { ...h, ...change } : h)));
  },
};

// ── The relay ───────────────────────────────────────────────────────────────

const isRelay = (t) => /^wss?:\/\/\S{2,190}$/.test(t);

class Relay {
  constructor(relay, hostId, onEvent, onClosed) {
    // A relay key (after #) travels in a header, which a browser cannot set.
    const address = relay.split("#")[0];
    this.shut = false;
    try {
      this.ws = new WebSocket(`${address}/v1/client/${hostId}`);
    } catch {
      setTimeout(onClosed, 0);
      return;
    }
    this.ws.onmessage = (m) => {
      try { onEvent(JSON.parse(m.data)); } catch {}
    };
    this.ws.onclose = () => { if (!this.shut) onClosed(); };
  }
  send(d) {
    if (this.ws?.readyState === 1) this.ws.send(JSON.stringify({ t: "msg", d }));
  }
  close() {
    this.shut = true;
    try { this.ws?.close(1000); } catch {}
  }
}

// ── Pairing ─────────────────────────────────────────────────────────────────

class KarstError extends Error {}

async function pair(code, name) {
  let raw;
  try {
    raw = unb64(code.replace(/\s+/g, ""));
  } catch {
    throw new KarstError("Invalid pairing code.");
  }
  if (raw.length <= 82 || raw[0] !== 4 || raw[81] !== PAIR_WITH_RELAY) throw new KarstError("Invalid pairing code.");
  const relayAt = new TextDecoder().decode(raw.slice(82));
  if (!isRelay(relayAt)) throw new KarstError("Invalid pairing code.");
  const hostPub = raw.slice(0, 65);
  const secret = raw.slice(65, 81);
  const hostId = hex(await sha256(hostPub)).slice(0, 32);
  const myPub = await Keys.pub();

  return new Promise((done, fail) => {
    let sent = false;
    const end = (error, host) => {
      clearTimeout(timer);
      relay.close();
      error ? fail(error) : done(host);
    };
    const timer = setTimeout(() => end(new KarstError("Host did not answer.")), 15000);
    const offline = () => end(new KarstError("Host offline."));
    const relay = new Relay(relayAt, hostId, async (ev) => {
      if (ev.t === "hello") {
        if (sent) return;
        if (!ev.online) return offline();
        sent = true;
        relay.send({ t: "pair", pub: myPub, name, mac: b64(await hmac(secret, `karst1|pair|${hostId}|${myPub}`)) });
      } else if (ev.t === "offline") {
        offline();
      } else if (ev.t === "msg") {
        if (ev.d?.t !== "paired") return end(new KarstError("Pairing code rejected."));
        const expect = b64(await hmac(secret, `karst1|paired|${hostId}|${myPub}`));
        if (expect !== ev.d.mac) return end(new KarstError("Host answer not trusted."));
        end(null, { id: hostId, name: ev.d.name || "Computer", pub: b64(hostPub), relay: relayAt });
      }
    }, () => end(new KarstError("Relay unreachable.")));
  });
}

// ── Computers from the phone ────────────────────────────────────────────────
// This browser shows a code: its key, a secret made for this once, and the relay to meet at.
// A phone that already has the computers reads it and, once its owner agrees, sends the list
// and a signed note, "this device is mine too". Everything is sealed with the secret, so the
// relay can neither read nor change it. A host that knows the phone accepts the note the
// first time this browser connects.

async function sealKey(secret) {
  return crypto.subtle.importKey("raw", await sha256(new Uint8Array([...utf8("karst1|share|"), ...secret])), "AES-GCM", false, ["encrypt", "decrypt"]);
}
async function seal(secret, what) {
  const n = crypto.getRandomValues(new Uint8Array(12));
  return { n: b64(n), c: b64(await crypto.subtle.encrypt({ name: "AES-GCM", iv: n }, await sealKey(secret), utf8(JSON.stringify(what)))) };
}
async function unseal(secret, sealed) {
  try {
    return JSON.parse(new TextDecoder().decode(await crypto.subtle.decrypt({ name: "AES-GCM", iv: unb64(sealed.n) }, await sealKey(secret), unb64(sealed.c))));
  } catch {
    return null;
  }
}

class Ask {
  /** on: { ready(code), done(hosts), lost() } */
  constructor(relay, name, on) {
    this.relay = relay.split("#")[0];
    this.name = name;
    this.on = on;
    this.secret = crypto.getRandomValues(new Uint8Array(16));
    this.closed = false;
    this.start();
  }

  async start() {
    const pub = unb64(await Keys.pub());
    const id = hex(await sha256(pub)).slice(0, 32);
    if (this.closed) return;
    // This browser waits where a host would: under the name its own key gives it.
    const ws = (this.ws = new WebSocket(`${this.relay}/v1/host/${id}`));
    const say = (to, d) => ws.send(JSON.stringify({ t: "msg", to, d }));
    ws.onclose = () => { if (!this.closed) this.on.lost(); };
    ws.onmessage = async (m) => {
      let msg;
      try { msg = JSON.parse(m.data); } catch { return; }
      if (msg.t === "challenge") {
        ws.send(JSON.stringify({ t: "auth", pub: b64(pub), sig: await Keys.sign(`karst1|host-auth|${id}|${msg.nonce}`) }));
      } else if (msg.t === "ready") {
        this.on.ready(b64(new Uint8Array([...pub, ...this.secret, ASK_WITH_RELAY, ...utf8(this.relay)])));
      } else if (msg.t === "msg" && msg.d) {
        // Only the phone that read the code can have sealed this.
        const got = await unseal(this.secret, msg.d);
        if (!got || this.closed) return;
        if (msg.d.t === "who") {
          say(msg.from, { ...(await seal(this.secret, { name: this.name })), t: "me" });
        } else if (msg.d.t === "grant") {
          const hosts = [];
          for (const h of Array.isArray(got.hosts) ? got.hosts : []) {
            // Only a computer whose key belongs to its name on the relay is taken.
            if (typeof h.pub !== "string" || hex(await sha256(unb64(h.pub))).slice(0, 32) !== h.id) return;
            hosts.push({ id: h.id, name: String(h.name || "Computer"), pub: h.pub, relay: isRelay(h.relay || "") ? h.relay : this.relay, macs: Array.isArray(h.macs) ? h.macs.filter(Boolean) : [], net: h.net || "" });
          }
          hosts.forEach((h) => Store.add(h));
          if (got.vouch) Store.set("vouch", got.vouch);
          say(msg.from, { ...(await seal(this.secret, { n: hosts.length })), t: "granted" });
          this.on.done(hosts);
        }
      }
    };
  }

  close() {
    this.closed = true;
    try { this.ws?.close(1000); } catch {}
  }
}

// ── A session ───────────────────────────────────────────────────────────────

const LOST = "lost";

class Session {
  /** on: { state(state, reason), message(msg), track(stream), waking() } */
  constructor(host, on) {
    this.host = host;
    this.on = on;
    this.state = "connecting";
    this.nc = nonce();
    this.nh = "";
    this.helloSent = false;
    this.answered = false;
    this.waking = false;
    this.wakers = 0;
    this.helpers = [];
    this.timers = [];
    this.stream = new MediaStream();
    this.ping = { n: 0, at: 0 };
    this.tap = 0;
    this.before = null;
  }

  later(ms, f) {
    const t = setTimeout(f, ms);
    this.timers.push(t);
    return t;
  }

  start() {
    // Only a session that never got going is given up on.
    this.timeout = this.later(30000, () => this.state === "connecting" && this.end(this.waking ? `${this.host.name} did not wake up.` : "Host did not answer."));
    this.openRelay(true);
  }

  openRelay(again) {
    this.relay = new Relay(this.host.relay, this.host.id, (ev) => this.onRelay(ev), () => {
      if (this.state !== "connecting" || this.answered) return;
      if (this.waking && !this.helloSent) this.later(2000, () => this.state === "connecting" && this.openRelay(false));
      else if (again && !this.helloSent) this.later(1500, () => this.state === "connecting" && this.openRelay(false));
      else this.end("Relay unreachable.");
    });
  }

  async onRelay(ev) {
    if (this.state !== "connecting") return;
    if (ev.t === "hello" && ev.online) {
      if (this.helloSent) return;
      this.helloSent = true;
      const hello = { t: "hello", pub: await Keys.pub(), nc: this.nc, sig: await Keys.sign(`karst1|hello|${this.host.id}|${this.nc}`) };
      // A host that has not seen this browser yet takes it on the phone's word.
      const vouch = Store.get("vouch", null);
      if (vouch && vouch.exp > Date.now() / 1000) hello.vouch = vouch;
      this.relay.send(hello);
    } else if (ev.t === "hello" || ev.t === "offline") {
      if (!this.wake()) this.end(`${this.host.name} offline.`);
    } else if (ev.t === "msg") {
      const d = ev.d || {};
      if (d.t === "offer") this.onOffer(d);
      else if (d.t === "error") this.end(d.code === "unknown-device" ? `${this.host.name} no longer knows this browser. Remove and pair again.` : `Session failed: ${d.detail || d.code}`);
    }
  }

  /**
   * A sleeping host cannot be reached, but its network card still listens for one packet.
   * Every other paired host on the same network is asked to send it. False when there is
   * nobody to ask.
   */
  wake() {
    if (this.waking) return true;
    const { macs = [], net = "" } = this.host;
    const others = Store.hosts().filter((h) => h.id !== this.host.id && net && h.net === net);
    if (!macs.length || !others.length) return false;
    this.waking = true;
    this.on.waking?.();
    clearTimeout(this.timeout);
    this.timeout = this.later(75000, () => this.state === "connecting" && this.end(`${this.host.name} did not wake up.`));
    for (const other of others) {
      const nc = nonce();
      const relay = new Relay(other.relay, other.id, async (ev) => {
        if (ev.t !== "hello" || this.state !== "connecting") return;
        if (!ev.online) return relay.close();
        this.wakers++;
        const ask = { t: "wake", pub: await Keys.pub(), nc, macs, net, sig: await Keys.sign(`karst1|wake|${other.id}|${nc}|${macs.join(",")}`) };
        relay.send(ask);
        // Twice: the first packet may come too early for a host that is just falling asleep.
        this.later(8000, () => this.state === "connecting" && !this.helloSent && relay.send(ask));
        this.later(12000, () => relay.close());
      }, () => {});
      this.helpers.push(relay);
    }
    this.later(8000, () => {
      if (this.state === "connecting" && this.waking && !this.wakers) this.end(`${this.host.name} offline. No host on its network to wake it.`);
    });
    return true;
  }

  async onOffer(d) {
    if (this.pc) return;
    const sdp = d.sdp || "";
    this.nh = d.nh || "";
    const text = `karst1|offer|${this.nc}|${this.nh}|${hex(await sha256(utf8(sdp)))}`;
    if (!(await verify(unb64(this.host.pub), text, d.sig || ""))) return this.end("Host identity not confirmed.");
    if (this.state !== "connecting" || this.pc) return;

    const pc = (this.pc = new RTCPeerConnection({ iceServers: Array.isArray(d.ice) ? d.ice : [] }));
    pc.ontrack = (e) => {
      // A screen is shown the moment it arrives; a browser would hold it back as for a film.
      try { e.receiver.jitterBufferTarget = 0; } catch {}
      try { e.receiver.playoutDelayHint = 0; } catch {}
      this.stream.addTrack(e.track);
      this.on.track(this.stream);
    };
    pc.ondatachannel = (e) => {
      const ch = e.channel;
      if (ch.label === "files") {
        this.files = ch;
      } else if (ch.label === "input") {
        this.channel = ch;
        ch.onmessage = (m) => this.onInput(m.data);
      }
    };
    pc.onicegatheringstatechange = () => pc.iceGatheringState === "complete" && this.sendAnswer();
    pc.onconnectionstatechange = () => this.onConnection(pc.connectionState);
    try {
      await pc.setRemoteDescription({ type: "offer", sdp });
      const made = await pc.createAnswer();
      // Sound is taken in stereo only when the answer says so.
      const stereo = made.sdp.split("\r\n").map((l) => (l.startsWith("a=fmtp:") && l.includes("useinbandfec") && !l.includes("stereo=1") ? `${l};stereo=1` : l)).join("\r\n");
      await pc.setLocalDescription({ type: "answer", sdp: stereo });
      // The answer leaves once every address is in it, or shortly with what there is.
      this.later(1200, () => this.sendAnswer());
    } catch {
      this.end("Session set-up failed.");
    }
  }

  async sendAnswer() {
    const sdp = this.pc?.localDescription?.sdp;
    if (!sdp || this.answered || this.state !== "connecting") return;
    this.answered = true;
    const text = `karst1|answer|${this.nh}|${this.nc}|${hex(await sha256(utf8(sdp)))}`;
    this.relay?.send({ t: "answer", sdp, sig: await Keys.sign(text) });
  }

  onConnection(s) {
    if (s === "connected") {
      clearTimeout(this.lostTimer);
      if (this.state !== "connecting") return;
      this.state = "connected";
      clearTimeout(this.timeout);
      // From here on the session runs directly; the relay is no longer needed.
      this.relay?.close();
      this.relay = null;
      this.on.state("connected");
      this.measure = setInterval(() => this.report(), 1000);
    } else if (s === "disconnected") {
      // A connection that has gone quiet rarely comes back.
      if (this.state === "connected") {
        clearTimeout(this.lostTimer);
        this.lostTimer = this.later(6000, () => this.end(LOST));
      }
    } else if (s === "failed") {
      this.end(this.state === "connected" ? LOST : `Connection to ${this.host.name} failed.`);
    } else if (s === "closed") {
      this.end(null);
    }
  }

  onInput(data) {
    if (this.state === "ended" || typeof data !== "string") return;
    let msg;
    try { msg = JSON.parse(data); } catch { return; }
    if (msg.t === "pong") {
      if (msg.n === this.ping.n) this.tap = Math.round((performance.now() - this.ping.at) / 2);
      return;
    }
    if (msg.t === "scr") {
      const change = { net: msg.net || "" };
      if (isRelay(msg.relay || "")) change.relay = msg.relay;
      if (Array.isArray(msg.mac) && msg.mac.length) change.macs = msg.mac.filter(Boolean);
      Store.learn(this.host.id, change);
    }
    this.on.message(msg);
  }

  /** Once a second: how long this side holds a picture, and an echo to time the way there. */
  async report() {
    if (this.state !== "connected") return;
    try {
      const stats = await this.pc.getStats();
      let m = null;
      stats.forEach((s) => { if (s.type === "inbound-rtp" && s.kind === "video") m = s; });
      if (m) {
        const was = this.before;
        this.before = m;
        const grew = (k) => (m[k] || 0) - (was?.[k] || 0);
        const each = (sum, count) => (grew(count) > 0 ? Math.min(600000, Math.max(0, Math.round((grew(sum) / grew(count)) * 1000))) : 0);
        if (was && grew("framesDecoded") > 0) {
          const buf = each("jitterBufferDelay", "jitterBufferEmittedCount");
          const dec = each("totalDecodeTime", "framesDecoded");
          const held = m.totalProcessingDelay > 0 ? each("totalProcessingDelay", "framesDecoded") : buf + dec;
          this.send({ t: "ph", held, tap: this.tap, buf, dec, want: each("jitterBufferTargetDelay", "jitterBufferEmittedCount"), least: each("jitterBufferMinimumDelay", "jitterBufferEmittedCount"), asm: each("totalAssemblyTime", "framesAssembledFromMultiplePackets"), n: grew("framesDecoded"), drop: grew("framesDropped"), by: m.decoderImplementation || "browser" });
        }
      }
    } catch {}
    this.ping = { n: this.ping.n + 1, at: performance.now() };
    this.send({ t: "ping", n: this.ping.n });
  }

  send(msg) {
    if (this.channel?.readyState === "open") this.channel.send(JSON.stringify(msg));
  }

  close() {
    this.end(null);
  }

  end(reason) {
    if (this.state === "ended") return;
    this.state = "ended";
    this.timers.forEach(clearTimeout);
    clearInterval(this.measure);
    // Tell the host at once, over whichever path is open.
    try { this.relay?.send({ t: "bye" }); } catch {}
    try { if (this.channel?.readyState === "open") this.channel.send(JSON.stringify({ t: "bye" })); } catch {}
    this.relay?.close();
    this.helpers.forEach((h) => h.close());
    const pc = this.pc;
    this.pc = null;
    setTimeout(() => { try { pc?.close(); } catch {} }, 200);
    this.on.state("ended", reason);
  }
}

// ── Keys ────────────────────────────────────────────────────────────────────
// Text goes as text, whatever the keyboard layout. Everything else goes as a key, named the
// way Windows numbers them; a Mac host translates.

const VK = {
  Backspace: 8, Tab: 9, Enter: 13, NumpadEnter: 13, ShiftLeft: 16, ShiftRight: 16, ControlLeft: 17, ControlRight: 17,
  AltLeft: 18, AltRight: 18, Pause: 19, CapsLock: 20, Escape: 27, Space: 32, PageUp: 33, PageDown: 34, End: 35, Home: 36,
  ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, PrintScreen: 44, Insert: 45, Delete: 46,
  MetaLeft: 91, MetaRight: 92, OSLeft: 91, OSRight: 92, ContextMenu: 93,
  NumpadMultiply: 106, NumpadAdd: 107, NumpadSubtract: 109, NumpadDecimal: 110, NumpadDivide: 111, NumLock: 144, ScrollLock: 145,
  Semicolon: 0xba, Equal: 0xbb, Comma: 0xbc, Minus: 0xbd, Period: 0xbe, Slash: 0xbf, Backquote: 0xc0,
  BracketLeft: 0xdb, Backslash: 0xdc, BracketRight: 0xdd, Quote: 0xde,
};
for (let i = 0; i < 26; i++) VK["Key" + String.fromCharCode(65 + i)] = 65 + i;
for (let i = 0; i < 10; i++) { VK["Digit" + i] = 48 + i; VK["Numpad" + i] = 96 + i; }
for (let i = 1; i <= 12; i++) VK["F" + i] = 111 + i;
const MODIFIERS = new Set([16, 17, 18, 91, 92]);

// ── The screens of this page ────────────────────────────────────────────────

const video = $("video");
const stage = $("stage");
const keys = $("keys");
const touch = matchMedia("(pointer: coarse)").matches;

const ui = {
  session: null,
  host: null,
  screen: { w: 0, h: 0 },
  can: new Set(),
  first: true,
  tries: 0,
  closing: false,
  held: new Set(),
  moves: 0,
  clip: "",
  // 1 shows the whole screen; more shows a part of it, and pan says which (0 to 1 each way).
  zoom: 1,
  pan: { x: 0.5, y: 0.5 },
};

function deviceName() {
  const ua = navigator.userAgent;
  const browser = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "Browser";
  const os = /Windows/.test(ua) ? "Windows" : /Android/.test(ua) ? "Android" : /iPhone|iPad/.test(ua) ? "iOS" : /Mac OS X/.test(ua) ? "Mac" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${browser}, ${os}` : browser;
}

function listHosts() {
  const list = $("hosts");
  list.replaceChildren();
  const hosts = Store.hosts();
  $("empty").hidden = hosts.length > 0;
  for (const host of hosts) {
    const li = document.createElement("li");
    const open = Object.assign(document.createElement("button"), { className: "open", textContent: host.name });
    open.onclick = () => connect(host);
    const remove = Object.assign(document.createElement("button"), { className: "remove", textContent: "Remove", title: `Remove ${host.name}` });
    remove.onclick = () => {
      if (confirm(`Remove ${host.name}?`)) { Store.remove(host.id); listHosts(); }
    };
    li.append(open, remove);
    list.append(li);
  }
}

// Where this browser and the phone meet: the relay of a computer it already has, or the
// relay that serves this page.
let homeRelay = (document.querySelector('meta[name="karst-relay"]')?.content || "").trim().replace(/^http/, "ws").replace(/\/+$/, "");
if (!isRelay(homeRelay)) {
  homeRelay = "";
  fetch("/v1/hello").then((r) => r.ok && r.text()).then((t) => { if (t === "karst-relay") homeRelay = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}`; }).catch(() => {});
}
const meetAt = () => Store.hosts().find((h) => isRelay(h.relay))?.relay || homeRelay;

let ask = null;
function showAsk() {
  ask?.close();
  ask = null;
  const relay = meetAt();
  $("ask").hidden = !isRelay(relay);
  if ($("ask").hidden) return;
  $("ask-code").replaceChildren();
  $("ask-state").textContent = "Connecting…";
  ask = new Ask(relay, $("name").value.trim() || deviceName(), {
    ready: (code) => {
      $("ask-code").innerHTML = qrSvg(`karst:${code}`);
      $("ask-state").textContent = "Scan with Karst on a paired phone.";
    },
    done: (hosts) => {
      $("pairing").close();
      listHosts();
    },
    lost: () => { $("ask-code").replaceChildren(); $("ask-state").textContent = "Relay unreachable."; },
  });
}

$("add").onclick = () => {
  $("code").value = "";
  $("name").value = Store.get("name", deviceName());
  $("pair-error").hidden = true;
  $("pairing").showModal();
  showAsk();
};
$("name").onchange = () => { Store.set("name", $("name").value.trim() || deviceName()); showAsk(); };
$("pairing").addEventListener("close", () => { ask?.close(); ask = null; });
$("pair-cancel").onclick = () => $("pairing").close();
$("pair-go").onclick = async () => {
  const name = $("name").value.trim() || deviceName();
  $("pair-go").disabled = true;
  $("pair-error").hidden = true;
  try {
    Store.add(await pair($("code").value, name));
    Store.set("name", name);
    $("pairing").close();
    listHosts();
  } catch (e) {
    $("pair-error").textContent = e instanceof KarstError ? e.message : "Pairing failed.";
    $("pair-error").hidden = false;
  }
  $("pair-go").disabled = false;
};

function veil(text, retry) {
  $("veil").hidden = text === null;
  $("veil-text").textContent = text || "";
  $("veil-retry").hidden = !retry;
}

function connect(host, again = false) {
  // The newest of what this host said about itself.
  host = Store.hosts().find((h) => h.id === host.id) || host;
  ui.host = host;
  ui.first = true;
  ui.closing = false;
  ui.can = new Set();
  if (!again) { ui.tries = 0; ui.pan = { x: 0.5, y: 0.5 }; setZoom(1); }
  $("home").hidden = true;
  $("session").hidden = false;
  $("menu").hidden = true;
  $("bar-name").textContent = host.name;
  $("bar-stats").textContent = "";
  veil(again ? "Connection lost. Reconnecting…" : `Connecting to ${host.name}…`, false);

  const session = (ui.session = new Session(host, {
    waking: () => veil(`Waking ${host.name}…`, false),
    track: (stream) => {
      if (video.srcObject !== stream) video.srcObject = stream;
      video.play().catch(() => {});
    },
    message: onHost,
    state: (state, reason) => {
      if (session !== ui.session) return;
      if (state === "connected") {
        ui.tries = 0;
        veil(null);
        showBar();
        if (!touch) keys.focus();
        return;
      }
      releaseKeys();
      video.srcObject = null;
      ui.session = null;
      if (ui.closing || reason === null) return leave();
      // A session that was running comes back by itself, a few times.
      if (reason === LOST && ui.tries < 4) {
        ui.tries++;
        veil("Connection lost. Reconnecting…", false);
        ui.retry = setTimeout(() => connect(host, true), 1500);
        return;
      }
      veil(reason === LOST ? "Connection lost." : reason, true);
    },
  }));
  session.start();
}

function leave() {
  clearTimeout(ui.retry);
  ui.closing = true;
  ui.session?.close();
  ui.session = null;
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  $("session").hidden = true;
  $("home").hidden = false;
  listHosts();
}

$("veil-close").onclick = leave;
$("veil-retry").onclick = () => connect(ui.host);
$("act-end").onclick = leave;

// ── What the host says ──────────────────────────────────────────────────────

const setting = (change) => ui.session?.send({ t: "set", ...change });

function onHost(msg) {
  if (msg.t === "scr") {
    ui.can = new Set(msg.can || []);
    ui.screen = { w: msg.w | 0, h: msg.h | 0 };
    $("act-cad").hidden = !ui.can.has("cad");
    $("row-sound").hidden = !ui.can.has("sound");
    $("row-clip").hidden = !ui.can.has("clip") || !navigator.clipboard;
    $("act-restart").hidden = msg.os === "macos";
    if (ui.first) {
      // The host's first word in a session: now it can be told what is wanted.
      ui.first = false;
      const quality = Store.get("quality", "auto");
      if (quality !== "auto") setting({ q: quality });
      if (Store.get("wall", false)) setting({ wall: true });
      if (ui.can.has("clip")) setting({ clip: Store.get("clip", true) });
      if (ui.can.has("sound")) setting({ sound: Store.get("sound", true) });
    }
    // Monitors are numbered from left to right; a virtual screen has no number.
    const screens = msg.screens || [];
    let monitors = 0;
    $("set-screen").replaceChildren(...screens.map((s) => new Option(`${s.virt ? "Virtual screen" : `Screen ${++monitors}`} · ${s.w} x ${s.h}`, s.id, false, s.id === msg.screen)));
    $("row-screen").hidden = screens.length < 2;
    layout();
  } else if (msg.t === "cur") {
    stage.style.cursor = msg.k === 1 ? "text" : msg.k === 2 ? "pointer" : "default";
  } else if (msg.t === "st") {
    $("bar-stats").textContent = `${msg.w} x ${msg.h} · ${msg.fps} frames/s`;
  } else if (msg.t === "clip") {
    if (Store.get("clip", true) && typeof msg.s === "string") {
      ui.clip = msg.s;
      navigator.clipboard?.writeText(msg.s).catch(() => {});
    }
  } else if (msg.t === "end" && msg.why === "replaced") {
    ui.session?.end("Session taken over by another device.");
  }
}

/** The picture keeps its proportions and fills what room there is, times the zoom. */
function layout() {
  const { w, h } = ui.screen.w ? ui.screen : { w: video.videoWidth, h: video.videoHeight };
  if (!w || !h) return;
  const [sw, sh] = [stage.clientWidth, stage.clientHeight];
  const scale = Math.min(sw / w, sh / h) * ui.zoom;
  const [cw, ch] = [w * scale, h * scale];
  // What does not fit is moved by the pan; what fits sits in the middle.
  const place = (room, size, pan) => (size > room ? -(size - room) * pan : (room - size) / 2);
  Object.assign(video.style, { width: `${cw}px`, height: `${ch}px`, left: `${place(sw, cw, ui.pan.x)}px`, top: `${place(sh, ch, ui.pan.y)}px` });
}

const clamp01 = (v) => Math.min(1, Math.max(0, v));

/** Sets the zoom. With [keep], the point of the picture under that place stays under it. */
function setZoom(zoom, keep) {
  zoom = Math.min(8, Math.max(1, zoom));
  const box = video.getBoundingClientRect();
  const u = keep && box.width ? (keep.x - box.left) / box.width : null;
  const v = keep && box.height ? (keep.y - box.top) / box.height : null;
  ui.zoom = Math.abs(zoom - 1) < 0.02 ? 1 : zoom;
  layout();
  if (u !== null) {
    const now = video.getBoundingClientRect();
    const over = { x: now.width - stage.clientWidth, y: now.height - stage.clientHeight };
    if (over.x > 0) ui.pan.x = clamp01((u * now.width - keep.x) / over.x);
    if (over.y > 0) ui.pan.y = clamp01((v * now.height - keep.y) / over.y);
    layout();
  }
  $("zoom-fit").textContent = `${Math.round(ui.zoom * 100)} %`;
}

// With a mouse and a zoomed view: the picture stays still while the pointer is in the middle
// part of the window. Outside it the view scrolls that way, faster the nearer the edge, until
// the edge of the screen is reached.
const MIDDLE = 0.5;
let mouse = null;
let scrolling = 0;
let scrolled = 0;

function follow(e) {
  mouse = { clientX: e.clientX, clientY: e.clientY };
  if (ui.zoom > 1 && !scrolling) { scrolled = performance.now(); scrolling = requestAnimationFrame(scroll); }
}

function scroll(now) {
  scrolling = 0;
  if (!mouse || !ui.session || ui.zoom === 1) return;
  // By the clock, so that it is as fast on a slow screen as on a quick one.
  const passed = Math.min(0.25, Math.max(0, (now - scrolled) / 1000));
  scrolled = now;
  const box = video.getBoundingClientRect();
  const [sw, sh] = [stage.clientWidth, stage.clientHeight];
  // From -1 at one edge of the window to 1 at the other, and 0 all through the middle part.
  const pull = (at, room) => {
    const off = (at / room) * 2 - 1;
    const out = Math.max(0, Math.abs(off) - MIDDLE) / (1 - MIDDLE);
    return Math.sign(off) * out * out;
  };
  const step = (pan, at, room, size) => (size > room ? clamp01(pan + (pull(at, room) * 1700 * passed) / (size - room)) : pan);
  const next = { x: step(ui.pan.x, mouse.clientX, sw, box.width), y: step(ui.pan.y, mouse.clientY, sh, box.height) };
  // In the middle, or at the end of the screen: nothing to do until the pointer moves again.
  if (pull(mouse.clientX, sw) === 0 && pull(mouse.clientY, sh) === 0) return;
  if (next.x === ui.pan.x && next.y === ui.pan.y && passed > 0) return;
  ui.pan = next;
  layout();
  // The pointer has not moved, but what is under it has.
  move(mouse);
  scrolling = requestAnimationFrame(scroll);
}
stage.addEventListener("pointerleave", () => { mouse = null; });

$("zoom-in").onclick = () => { setZoom(ui.zoom * 1.25); back(); };
$("zoom-out").onclick = () => { setZoom(ui.zoom / 1.25); back(); };
$("zoom-fit").onclick = () => { setZoom(1); back(); };
addEventListener("resize", layout);
video.addEventListener("resize", layout);

// ── Settings ────────────────────────────────────────────────────────────────

$("set-quality").value = Store.get("quality", "auto");
$("set-sound").checked = Store.get("sound", true);
$("set-clip").checked = Store.get("clip", true);
$("set-wall").checked = Store.get("wall", false);

$("set-quality").onchange = (e) => { Store.set("quality", e.target.value); setting({ q: e.target.value }); };
$("set-sound").onchange = (e) => { Store.set("sound", e.target.checked); setting({ sound: e.target.checked }); };
$("set-clip").onchange = (e) => { Store.set("clip", e.target.checked); setting({ clip: e.target.checked }); };
$("set-wall").onchange = (e) => { Store.set("wall", e.target.checked); setting({ wall: e.target.checked }); };
$("set-screen").onchange = (e) => setting({ screen: Number(e.target.value) });

const back = () => { if (!touch && ui.session) keys.focus(); };
$("act-menu").onclick = () => { $("menu").hidden = !$("menu").hidden; };
// The toolbar puts itself away when it is left alone; its small grip stays and brings it back.
const bar = $("bar");
let barTimer = 0;
function restBar() {
  clearTimeout(barTimer);
  barTimer = setTimeout(() => {
    if (!$("menu").hidden || bar.matches(":hover")) return restBar();
    bar.classList.add("shut");
  }, 4000);
}
function showBar() {
  bar.classList.remove("shut");
  restBar();
}
bar.addEventListener("pointerleave", restBar);
bar.addEventListener("click", restBar);
$("bar-grip").onclick = () => {
  if (bar.classList.contains("shut")) showBar();
  else { clearTimeout(barTimer); bar.classList.add("shut"); $("menu").hidden = true; }
  back();
};
$("act-cad").onclick = () => { ui.session?.send({ t: "act", a: "cad" }); back(); };
$("act-lock").onclick = () => { ui.session?.send({ t: "act", a: "lock" }); $("menu").hidden = true; back(); };
$("act-restart").onclick = () => {
  if (confirm(`Restart ${ui.host.name}?`)) ui.session?.send({ t: "act", a: "restart" });
  $("menu").hidden = true;
  back();
};
$("act-keys").hidden = !touch;
$("act-keys").onclick = () => keys.focus();
$("act-full").onclick = async () => {
  if (document.fullscreenElement) return document.exitFullscreen();
  await $("session").requestFullscreen().catch(() => {});
  // In full screen the Windows key, Alt+Tab and Esc go to the host as well.
  navigator.keyboard?.lock?.().catch(() => {});
  back();
};
document.addEventListener("fullscreenchange", () => {
  $("act-full").textContent = document.fullscreenElement ? "Exit full screen" : "Full screen";
  if (!document.fullscreenElement) navigator.keyboard?.unlock?.();
  layout();
});

// ── Mouse and touch ─────────────────────────────────────────────────────────

function at(e) {
  const box = video.getBoundingClientRect();
  if (!box.width || !ui.screen.w) return null;
  const x = Math.round(((e.clientX - box.left) / box.width) * ui.screen.w);
  const y = Math.round(((e.clientY - box.top) / box.height) * ui.screen.h);
  return { x: Math.min(ui.screen.w - 1, Math.max(0, x)), y: Math.min(ui.screen.h - 1, Math.max(0, y)) };
}

let pending = null;
function move(e) {
  const p = at(e);
  if (!p) return;
  // One move for each picture the browser draws is as many as anyone can see.
  if (!pending) requestAnimationFrame(() => { ui.session?.send({ t: "mv", ...pending, n: ++ui.moves }); pending = null; });
  pending = p;
}
function moveNow(e) {
  const p = at(e);
  if (p) ui.session?.send({ t: "mv", ...p, n: ++ui.moves });
  pending = pending && p;
}
const button = (b, d) => ui.session?.send({ t: "btn", b, d });
const BUTTONS = ["l", "m", "r"];

const fingers = new Map();
let press = null;
let pinch = null;

stage.addEventListener("pointerdown", (e) => {
  if (!ui.session) return;
  e.preventDefault();
  $("menu").hidden = true;
  stage.setPointerCapture(e.pointerId);
  if (e.pointerType !== "touch") {
    keys.focus();
    follow(e);
    moveNow(e);
    if (BUTTONS[e.button]) button(BUTTONS[e.button], true);
    return;
  }
  // A finger: one taps or drags, a long press is the right button, two scroll.
  fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (fingers.size === 1) {
    moveNow(e);
    button("l", true);
    press = { moved: false, timer: setTimeout(() => {
      if (!press || press.moved) return;
      button("l", false);
      button("r", true);
      button("r", false);
      press = null;
    }, 550) };
  } else {
    if (press) {
      clearTimeout(press.timer);
      button("l", false);
      press = null;
    }
    // Two fingers: apart or together zooms, side by side scrolls. Which, the first moves tell.
    const [a, b] = [...fingers.values()];
    const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    pinch = { far: Math.hypot(a.x - b.x, a.y - b.y), zoom: ui.zoom, mid, start: mid, mode: null };
  }
});

stage.addEventListener("pointermove", (e) => {
  if (!ui.session) return;
  if (e.pointerType !== "touch") { follow(e); return move(e); }
  const was = fingers.get(e.pointerId);
  if (!was) return;
  if (fingers.size === 1) {
    if (press && Math.hypot(e.clientX - was.x, e.clientY - was.y) > 8) { press.moved = true; clearTimeout(press.timer); }
    if (press) move(e);
  } else if (pinch) {
    fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    const [a, b] = [...fingers.values()];
    const far = Math.hypot(a.x - b.x, a.y - b.y);
    const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    if (!pinch.mode) {
      if (Math.abs(far - pinch.far) > 30) pinch.mode = "zoom";
      else if (Math.hypot(mid.x - pinch.start.x, mid.y - pinch.start.y) > 12) pinch.mode = "scroll";
    }
    if (pinch.mode === "zoom") {
      // The picture goes along with the fingers, and grows or shrinks between them.
      const box = video.getBoundingClientRect();
      const over = { x: box.width - stage.clientWidth, y: box.height - stage.clientHeight };
      if (over.x > 0) ui.pan.x = clamp01(ui.pan.x - (mid.x - pinch.mid.x) / over.x);
      if (over.y > 0) ui.pan.y = clamp01(ui.pan.y - (mid.y - pinch.mid.y) / over.y);
      setZoom((pinch.zoom * far) / pinch.far, mid);
    } else if (pinch.mode === "scroll") {
      wheel((mid.y - pinch.mid.y) * 6, -(mid.x - pinch.mid.x) * 6);
    }
    pinch.mid = mid;
  }
});

function up(e) {
  if (!ui.session) return;
  if (e.pointerType !== "touch") {
    if (e.type === "pointerup" && BUTTONS[e.button]) button(BUTTONS[e.button], false);
    return;
  }
  fingers.delete(e.pointerId);
  pinch = null;
  if (press) { clearTimeout(press.timer); button("l", false); press = null; }
}
stage.addEventListener("pointerup", up);
stage.addEventListener("pointercancel", up);
stage.addEventListener("contextmenu", (e) => e.preventDefault());

// The host counts as Windows does: 120 to a notch, up is positive.
let owed = { dy: 0, dx: 0 };
function wheel(dy, dx) {
  owed.dy += dy;
  owed.dx += dx;
  const whole = { dy: Math.trunc(owed.dy), dx: Math.trunc(owed.dx) };
  if (!whole.dy && !whole.dx) return;
  owed = { dy: owed.dy - whole.dy, dx: owed.dx - whole.dx };
  ui.session?.send({ t: "whl", ...whole });
}
stage.addEventListener("wheel", (e) => {
  if (!ui.session) return;
  e.preventDefault();
  // Two fingers apart on a trackpad arrive as a wheel with Ctrl that nobody is holding: that
  // zooms here. With Ctrl really held, the wheel is the host's.
  if (e.ctrlKey && !ui.held.has(17)) return setZoom(ui.zoom * Math.exp(-e.deltaY * 0.01), { x: e.clientX, y: e.clientY });
  const unit = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1;
  wheel(-e.deltaY * unit * 1.2, e.deltaX * unit * 1.2);
}, { passive: false });

// ── Keyboard ────────────────────────────────────────────────────────────────

const key = (vk, d) => ui.session?.send({ t: "key", vk, d });

function releaseKeys() {
  for (const vk of ui.held) key(vk, false);
  ui.held.clear();
}

keys.addEventListener("keydown", (e) => {
  if (!ui.session || e.isComposing || e.key === "Dead" || e.key === "Process") return;
  const vk = VK[e.code];
  const altGr = e.getModifierState("AltGraph");
  const text = [...e.key].length === 1 && (altGr || !(e.ctrlKey || e.altKey || e.metaKey));
  if (text) {
    // The character arrives by the input event. With AltGr the host must not think that
    // Ctrl and Alt are still down when it types it.
    if (altGr) for (const m of [17, 18]) if (ui.held.delete(m)) key(m, false);
    return;
  }
  e.preventDefault();
  if (!vk) return;
  ui.held.add(vk);
  key(vk, true);
});

keys.addEventListener("keyup", (e) => {
  const vk = VK[e.code];
  if (!ui.session || !vk) return;
  // A browser does not always tell of a key coming up while Meta is down; so with Meta, all go.
  if (vk === 91 || vk === 92) return releaseKeys();
  if (ui.held.delete(vk)) key(vk, false);
  else if (MODIFIERS.has(vk)) key(vk, false);
});

function typed() {
  const text = keys.value;
  keys.value = "";
  if (text) ui.session?.send({ t: "txt", s: text });
}
keys.addEventListener("input", (e) => {
  if (e.inputType === "deleteContentBackward") return ui.session?.send({ t: "bs", n: 1 });
  if (!e.isComposing) typed();
});
keys.addEventListener("compositionend", typed);
// What is pasted here is typed there; the host's own Ctrl+V uses the shared clipboard.
keys.addEventListener("paste", (e) => e.preventDefault());

keys.addEventListener("blur", releaseKeys);
document.addEventListener("visibilitychange", () => document.hidden && releaseKeys());

// What was copied here is offered to the host when this window comes back to the front.
async function offerClipboard() {
  if (!ui.session || !ui.can.has("clip") || !Store.get("clip", true) || !navigator.clipboard?.readText) return;
  try {
    const text = await navigator.clipboard.readText();
    if (text && text !== ui.clip && text.length <= 100000) {
      ui.clip = text;
      ui.session.send({ t: "clip", s: text });
    }
  } catch {}
}
addEventListener("focus", offerClipboard);

addEventListener("pagehide", () => ui.session?.close());

// ── Start ───────────────────────────────────────────────────────────────────

if (!window.RTCPeerConnection || !crypto?.subtle || !window.indexedDB) {
  $("unsupported").hidden = false;
  $("add").disabled = true;
}
$("veil").hidden = true;
listHosts();
