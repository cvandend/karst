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
  /** Throws the key away. What a host knows this browser by is then of no use to anybody. */
  async forget() {
    this.known = null;
    await new Promise((done) => {
      const gone = indexedDB.deleteDatabase("karst");
      gone.onsuccess = gone.onerror = gone.onblocked = () => done();
    });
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
  /** Everything this page has kept: computers, vouch notes, settings. */
  clear() {
    for (const key of Object.keys(localStorage)) if (key.startsWith("karst.")) localStorage.removeItem(key);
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

// ── Light or dark ───────────────────────────────────────────────────────────
// As the device has it, until the switch is used; then as chosen, also the next time.

const Theme = {
  now: () => document.documentElement.dataset.theme || (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark"),
  set(theme) {
    if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
  },
};
// A hosted copy shares the choice with its site (the karst-site line of the page), when both
// are on one domain: a cookie of that domain, which the site sets and reads as well.
const Look = {
  domain: (() => {
    try {
      const site = new URL(document.querySelector('meta[name="karst-site"]')?.content || "").hostname;
      return site && (location.hostname === site || location.hostname.endsWith(`.${site}`)) ? site : "";
    } catch { return ""; }
  })(),
  get() {
    return this.domain ? (document.cookie.match(/(?:^|;\s*)karst-look=(light|dark)(?:;|$)/)?.[1] ?? null) : null;
  },
  set(theme) {
    if (this.domain) document.cookie = `karst-look=${theme}; Domain=${this.domain}; Path=/; Max-Age=34560000; Secure; SameSite=Lax`;
  },
};
const showLook = () => { try { Theme.set(Look.get() ?? localStorage.getItem("karst-theme")); } catch {} };
showLook();
// Changed on the site in another tab: this one follows when it is looked at again.
addEventListener("focus", showLook);
document.addEventListener("visibilitychange", () => { if (!document.hidden) showLook(); });
// Every computer is asked again what it has.
$("refresh").onclick = () => {
  askedTerminals.clear();
  learnTries.clear();
  listHosts();
  const button = $("refresh");
  button.classList.remove("busy");
  void button.offsetWidth;
  button.classList.add("busy");
};

$("theme").onclick = () => {
  Theme.set(Theme.now() === "light" ? "dark" : "light");
  try { localStorage.setItem("karst-theme", Theme.now()); } catch {}
  Look.set(Theme.now());
};

// ── The relay ───────────────────────────────────────────────────────────────

const isRelay = (t) => /^wss?:\/\/\S{2,190}$/.test(t);

/**
 * Asks a host to take this browser off its list. True when the host did; a host that is
 * offline keeps the entry, which is of no use to anybody once the key here is gone.
 */
async function forget(host) {
  const myPub = await Keys.pub();
  const nc = b64(crypto.getRandomValues(new Uint8Array(16)));
  const sig = await Keys.sign(`karst1|forget|${host.id}|${nc}`);
  return new Promise((done) => {
    let sent = false;
    const end = (ok) => { clearTimeout(timer); relay.close(); done(ok); };
    const timer = setTimeout(() => end(false), 5000);
    const relay = new Relay(host.relay, host.id, (ev) => {
      if (ev.t === "hello" && !sent) {
        if (!ev.online) return end(false);
        sent = true;
        relay.send({ t: "forget", pub: myPub, nc, sig });
      } else if (ev.t === "offline" || ev.t === "account") {
        end(false);
      } else if (ev.t === "msg") {
        end(ev.d?.t === "forgotten");
      }
    }, () => end(false));
  });
}

// ── The account ─────────────────────────────────────────────────────────────
// A hosted relay passes nothing on before it has a token from its account site, which it
// names in its first message. The token is fetched with the cookie of that site, so the
// person signs in there, in a tab of its own. A relay one runs oneself asks for none.

const Account = {
  tokens: new Map(),
  /** The site whose notice is on the home screen. */
  shown: "",
  ok: (site) => typeof site === "string" && (/^https:\/\/[^\s/?#]{3,200}$/.test(site) || /^http:\/\/(127\.0\.0\.1|localhost)(:\d+)?$/.test(site)),
  /** { token, until } or { why }. */
  async token(site, minValid = 120) {
    if (!this.ok(site)) return { why: "unavailable" };
    const had = this.tokens.get(site);
    if (had && had.until > Date.now() / 1000 + minValid) return had;
    try {
      const r = await fetch(`${site}/v1/token`, { credentials: "include", cache: "no-store" });
      if (r.status === 401 || r.status === 402) {
        this.tokens.delete(site);
        return this.notice(site, r.status === 401 ? "signed-out" : "no-subscription");
      }
      const j = r.ok ? await r.json() : null;
      if (typeof j?.token !== "string" || typeof j.until !== "number") return { why: "unavailable" };
      const got = { token: j.token, until: j.until };
      this.tokens.set(site, got);
      this.notice(site, "");
      return got;
    } catch {
      return { why: "unavailable" };
    }
  },
  notice(site, why) {
    const p = $("account");
    this.shown = why ? site : "";
    p.hidden = !why;
    p.firstElementChild.textContent = this.text(why);
    Object.assign(p.lastElementChild, { href: site, textContent: why === "signed-out" ? "Sign in" : "Account" });
    return { why };
  },
  text: (why) => ({ "signed-out": "Sign-in required.", missing: "Sign-in required.", "no-subscription": "No subscription.", expired: "No subscription.", invalid: "Relay rejected the account." })[why] || "Account server unreachable.",
};
// Back from the tab where the person signed in: the notice goes once a token is to be had.
addEventListener("focus", () => { if (Account.shown) Account.token(Account.shown); });

// A hosted copy of this page names its account site and its front page; the logo and an icon
// lead there. A copy one hosts oneself names neither and shows no links.
{
  const named = (name) => document.querySelector(`meta[name="${name}"]`)?.content.trim() || "";
  const [account, site] = [named("karst-account"), named("karst-site")];
  if (Account.ok(site)) $("brand").href = site;
  if (Account.ok(account)) Object.assign($("account-link"), { href: account, hidden: false });
}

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
    this.onEvent = onEvent;
    this.ws.onmessage = (m) => {
      let ev;
      try { ev = JSON.parse(m.data); } catch { return; }
      try { this.onMessage(ev); } catch {}
    };
    this.ws.onclose = () => { clearTimeout(this.renew); if (!this.shut) onClosed(); };
  }
  /** Whoever opened the relay hears of the host only once the relay has taken the token. */
  onMessage(ev) {
    if (ev.t === "hello" && ev.account && !this.authed) {
      this.held = ev;
      if (!this.asking) this.account(ev.account, 120);
    } else if (ev.t === "account") {
      this.asking = false;
      if (ev.ok) {
        this.authed = true;
        this.retried = false;
        // A fresh token goes in a while before this one runs out.
        clearTimeout(this.renew);
        this.renew = setTimeout(() => this.account(this.site, 3600), Math.max(5, ev.until - Date.now() / 1000 - 300) * 1000);
        const held = this.held;
        this.held = null;
        if (held) this.onEvent(held);
      } else if (this.authed && !this.retried && (ev.why === "expired" || ev.why === "missing")) {
        this.retried = true;
        this.account(this.site, 3600);
      } else {
        this.onEvent({ t: "account", ok: false, why: ev.why });
      }
    } else {
      this.onEvent(ev);
    }
  }
  async account(site, minValid) {
    this.site = site;
    this.asking = true;
    const got = await Account.token(site, minValid);
    if (this.shut) return;
    if (got.token) {
      if (this.ws.readyState === 1) this.ws.send(JSON.stringify({ t: "account", token: got.token }));
    } else {
      this.asking = false;
      this.onEvent({ t: "account", ok: false, why: got.why });
    }
  }
  send(d) {
    if (this.ws?.readyState === 1) this.ws.send(JSON.stringify({ t: "msg", d }));
  }
  close() {
    this.shut = true;
    clearTimeout(this.renew);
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
      } else if (ev.t === "account") {
        end(new KarstError(Account.text(ev.why)));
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
    // A quiet connection is cut after a minute or two, and the code with it. A word now and
    // then keeps it; if it is cut all the same, the same code waits again.
    clearInterval(this.alive);
    this.alive = setInterval(() => { if (ws.readyState === WebSocket.OPEN) ws.send("ping"); }, 25_000);
    ws.onclose = () => {
      clearInterval(this.alive);
      if (this.closed || this.ws !== ws) return;
      this.misses = (this.misses || 0) + 1;
      if (this.misses > 5) return this.on.lost();
      setTimeout(() => { if (!this.closed) this.start(); }, 1000 * this.misses);
    };
    ws.onmessage = async (m) => {
      let msg;
      try { msg = JSON.parse(m.data); } catch { return; }
      if (msg.t === "ready") this.misses = 0;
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
            // The phone knows which computers have no screen; no need to wait for their answer.
            if (h.screen === false) Store.set(`screen.${h.id}`, false);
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
    clearInterval(this.alive);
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
    } else if (ev.t === "account") {
      this.end(Account.text(ev.why));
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
        ch.binaryType = "arraybuffer";
        // The host waits when this much file data is still on its way; so does this side.
        ch.bufferedAmountLowThreshold = 256 * 1024;
        ch.onmessage = (m) => this.state !== "ended" && this.on.file?.(m.data);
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

  /** A message on the "files" channel. False when it could not be sent. */
  sendFile(data) {
    if (this.files?.readyState !== "open") return false;
    try {
      this.files.send(typeof data === "string" || data instanceof ArrayBuffer || ArrayBuffer.isView(data) ? data : JSON.stringify(data));
      return true;
    } catch {
      return false;
    }
  }

  /** Waits until the file data that was handed over has mostly left. */
  async fileRoom() {
    const ch = this.files;
    while (ch?.readyState === "open" && ch.bufferedAmount > 1024 * 1024) {
      await new Promise((go) => {
        const done = () => { ch.removeEventListener("bufferedamountlow", done); clearTimeout(timer); go(); };
        const timer = setTimeout(done, 1000);
        ch.addEventListener("bufferedamountlow", done);
      });
    }
    return ch?.readyState === "open";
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

// ── Terminals ─────────────────────────────────────────────────────────────────
// A computer's services are reached through a tunnel: a connection of data channels only,
// asked for like a session. This page uses it for terminals; pages and ports of a service
// need the app.

class Tunnel {
  /** on: { state(state, reason), services(list) } */
  constructor(host, on) {
    this.host = host;
    this.on = on;
    this.state = "connecting";
    this.nc = nonce();
    this.nh = "";
    this.asked = false;
    this.answered = false;
  }

  start() {
    this.timeout = setTimeout(() => this.state === "connecting" && this.end("Host did not answer."), 30000);
    this.relay = new Relay(this.host.relay, this.host.id, (ev) => this.onRelay(ev), () => {
      if (this.state === "connecting" && !this.answered) this.end("Relay unreachable.");
    });
  }

  async onRelay(ev) {
    if (this.state !== "connecting") return;
    if (ev.t === "hello" && ev.online) {
      if (this.asked) return;
      this.asked = true;
      const ask = { t: "tunnel", pub: await Keys.pub(), nc: this.nc, sig: await Keys.sign(`karst1|tunnel|${this.host.id}|${this.nc}`) };
      const vouch = Store.get("vouch", null);
      if (vouch && vouch.exp > Date.now() / 1000) ask.vouch = vouch;
      this.relay.send(ask);
    } else if (ev.t === "hello" || ev.t === "offline") {
      this.end(`${this.host.name} offline.`);
    } else if (ev.t === "account") {
      this.end(Account.text(ev.why));
    } else if (ev.t === "msg") {
      const d = ev.d || {};
      if (d.t === "offer") this.onOffer(d);
      else if (d.t === "error") this.end(d.code === "unknown-device" ? `${this.host.name} no longer knows this browser. Remove and pair again.` : d.code === "busy" ? `${this.host.name} busy.` : "Connection failed.");
    }
  }

  async onOffer(d) {
    if (this.pc) return;
    const sdp = d.sdp || "";
    this.nh = d.nh || "";
    const text = `karst1|offer|${this.nc}|${this.nh}|${hex(await sha256(utf8(sdp)))}`;
    if (!(await verify(unb64(this.host.pub), text, d.sig || ""))) return this.end("Host identity not confirmed.");
    if (this.state !== "connecting" || this.pc) return;
    const pc = (this.pc = new RTCPeerConnection({ iceServers: Array.isArray(d.ice) ? d.ice : [] }));
    pc.ondatachannel = (e) => {
      const ch = e.channel;
      if (ch.label !== "svc") return;
      this.control = ch;
      ch.onmessage = (m) => {
        let v;
        try { v = JSON.parse(m.data); } catch { return; }
        if (v.t === "svcs" && Array.isArray(v.list)) this.on.services?.(v.list.filter((x) => x && typeof x.id === "string" && typeof x.name === "string" && typeof x.url === "string"), v.screen !== false);
      };
    };
    pc.onicegatheringstatechange = () => pc.iceGatheringState === "complete" && this.sendAnswer();
    pc.onconnectionstatechange = () => {
      const s = pc.connectionState;
      if (s === "connected") {
        clearTimeout(this.lostTimer);
        if (this.state !== "connecting") return;
        this.state = "connected";
        clearTimeout(this.timeout);
        this.relay?.close();
        this.relay = null;
        this.on.state("connected");
      } else if (s === "disconnected") {
        if (this.state === "connected") {
          clearTimeout(this.lostTimer);
          this.lostTimer = setTimeout(() => this.end(LOST), 6000);
        }
      } else if (s === "failed") {
        this.end(this.state === "connected" ? LOST : `Connection to ${this.host.name} failed.`);
      } else if (s === "closed") {
        this.end(null);
      }
    };
    try {
      await pc.setRemoteDescription({ type: "offer", sdp });
      await pc.setLocalDescription(await pc.createAnswer());
      setTimeout(() => this.sendAnswer(), 1200);
    } catch {
      this.end("Connection set-up failed.");
    }
  }

  async sendAnswer() {
    const sdp = this.pc?.localDescription?.sdp;
    if (!sdp || this.answered || this.state !== "connecting") return;
    this.answered = true;
    const text = `karst1|answer|${this.nh}|${this.nc}|${hex(await sha256(utf8(sdp)))}`;
    this.relay?.send({ t: "answer", sdp, sig: await Keys.sign(text) });
  }

  /**
   * One connection to a service, on a channel of its own.
   * on: { ok(), err(code), data(bytes), eof() }
   */
  open(id, extra, on) {
    const ch = this.pc.createDataChannel("tcp");
    ch.binaryType = "arraybuffer";
    const say = (v) => { try { if (ch.readyState === "open") ch.send(JSON.stringify(v)); } catch {} };
    ch.onopen = () => say({ t: "open", id, ...extra });
    ch.onmessage = (m) => {
      if (typeof m.data !== "string") return on.data(new Uint8Array(m.data));
      let v;
      try { v = JSON.parse(m.data); } catch { return; }
      if (v.t === "ok") on.ok?.(v);
      else if (v.t === "err") on.err?.(v.code || "");
      else if (v.t === "eof") on.eof?.();
    };
    return {
      send: (bytes) => { try { if (ch.readyState === "open") ch.send(bytes); } catch {} },
      say,
      close: () => say({ t: "end" }),
    };
  }

  close() {
    this.end(null);
  }

  end(reason) {
    if (this.state === "ended") return;
    this.state = "ended";
    clearTimeout(this.timeout);
    clearTimeout(this.lostTimer);
    try { this.relay?.send({ t: "bye" }); } catch {}
    try { if (this.control?.readyState === "open") this.control.send(JSON.stringify({ t: "bye" })); } catch {}
    this.relay?.close();
    const pc = this.pc;
    this.pc = null;
    setTimeout(() => { try { pc?.close(); } catch {} }, 200);
    this.on.state("ended", reason);
  }
}

const isTerminal = (service) => /^terminal:/i.test((service.url || "").trim());
const terminalsOf = (host) => Store.get(`terminals.${host.id}`, []);
// A computer without a screen (a server) only has services.
const hasScreen = (host) => Store.get(`screen.${host.id}`, true) !== false;

// Each computer is asked once, when the page opens, which terminals it has.
const askedTerminals = new Set();
const learnTries = new Map();
function learnTerminals(host) {
  if (askedTerminals.has(host.id) || !window.RTCPeerConnection) return;
  askedTerminals.add(host.id);
  let answered = false;
  const tunnel = new Tunnel(host, {
    // No answer this time (the computer was busy or away): it is asked again later, at most
    // a few times, so that a wrong first guess does not stay until the page is reloaded.
    state: (state) => {
      if (state !== "ended" || answered) return;
      const tries = (learnTries.get(host.id) || 0) + 1;
      learnTries.set(host.id, tries);
      if (tries < 4) setTimeout(() => { askedTerminals.delete(host.id); learnTerminals(host); }, 5000 * tries);
    },
    services: (list, screen) => {
      answered = true;
      const now = list.filter(isTerminal).map(({ id, name, url }) => ({ id, name, url }));
      const pages = list.length - now.length;
      tunnel.close();
      if (JSON.stringify(now) === JSON.stringify(terminalsOf(host)) && screen === hasScreen(host) && pages === Store.get(`pages.${host.id}`, 0)) return;
      Store.set(`pages.${host.id}`, pages);
      Store.set(`terminals.${host.id}`, now);
      Store.set(`screen.${host.id}`, screen);
      if (!$("home").hidden) listHosts();
    },
  });
  tunnel.start();
}

const shell = { tunnel: null, conn: null, term: null, host: null, service: null, tries: 0, closing: false, retry: 0 };

let termKit = null;
function loadTermKit() {
  termKit ??= (async () => {
    for (const href of ["xterm.css", "term.css"]) document.head.append(Object.assign(document.createElement("link"), { rel: "stylesheet", href }));
    for (const src of ["xterm.js", "xterm-fit.js", "term.js"]) {
      await new Promise((ok, no) => document.head.append(Object.assign(document.createElement("script"), { src, onload: ok, onerror: no })));
    }
  })();
  return termKit;
}

function shellNote(text, action) {
  $("shell-note").hidden = !text;
  $("shell-note-text").textContent = text || "";
  $("shell-again").hidden = !action;
  $("shell-again").textContent = action || "";
  $("shell-end").disabled = !!text;
}

const SHELL_ERRORS = { nobody: "No user signed in.", busy: "Too many terminals.", unknown: "Service removed." };

async function openShell(host, service, again = false) {
  clearTimeout(shell.retry);
  shell.tunnel?.close();
  Object.assign(shell, { host, service, closing: false, conn: null });
  if (!again) shell.tries = 0;
  leaveHome();
  $("home").hidden = true;
  $("shell").hidden = false;
  $("shell-name").textContent = `${service.name} — ${host.name}`;
  shellNote(again ? "Connection lost. Reconnecting…" : "Connecting…");
  try {
    await loadTermKit();
  } catch {
    termKit = null;
    return shellNote("Terminal not loaded.", "Retry");
  }
  if (shell.closing) return;
  shell.term ??= KarstTerm($("shell-screen"), {
    send: (bytes) => shell.conn?.send(bytes),
    size: (cols, rows) => shell.conn?.say({ t: "size", cols, rows }),
    paste: navigator.clipboard?.readText ? () => navigator.clipboard.readText().catch(() => "") : undefined,
    copy: navigator.clipboard?.writeText ? (text) => navigator.clipboard.writeText(text).catch(() => {}) : undefined,
    open: (address) => { window.open(address, "_blank", "noopener"); },
  });
  const term = shell.term;
  const tunnel = (shell.tunnel = new Tunnel(host, {
    state: (state, reason) => {
      if (tunnel !== shell.tunnel) return;
      if (state === "connected") {
        shell.tries = 0;
        // The computer sends what was on the screen: this one starts clean.
        term.reset();
        shell.conn = tunnel.open(service.id, { cols: term.cols, rows: term.rows }, {
          // The size may have changed while the computer was asked.
          ok: (v) => { term.windows(v?.os === "windows"); shell.conn?.say({ t: "size", cols: term.cols, rows: term.rows }); shellNote(null); term.focus(); },
          data: (bytes) => term.write(bytes),
          err: (code) => { shell.conn = null; shellNote(SHELL_ERRORS[code] || "Terminal not started.", "Retry"); },
          eof: () => { shell.conn = null; shellNote("Terminal ended.", "Start again"); },
        });
        return;
      }
      shell.conn = null;
      if (shell.closing || reason === null) return;
      if (reason === LOST && shell.tries < 4) {
        shell.tries++;
        shellNote("Connection lost. Reconnecting…");
        shell.retry = setTimeout(() => openShell(host, service, true), 1500);
        return;
      }
      shellNote(reason === LOST ? "Connection lost." : reason, "Retry");
    },
  }));
  tunnel.start();
}

function leaveShell() {
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  clearTimeout(shell.retry);
  shell.closing = true;
  shell.conn?.close();
  shell.conn = null;
  shell.tunnel?.close();
  shell.tunnel = null;
  shell.term?.close();
  shell.term = null;
  $("shell").hidden = true;
  $("home").hidden = false;
  backHome();
  listHosts();
}

$("shell-close").onclick = leaveShell;
// Full screen for the terminal: the same key leaves it again.
$("shell-full").onclick = () => {
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  else $("shell").requestFullscreen().catch(() => {});
};
$("shell-again").onclick = () => openShell(shell.host, shell.service);
$("shell-end").onclick = () => {
  if (shell.conn && confirm("End terminal? Running programs stop.")) shell.conn.say({ t: "kill" });
};
// A phone's keyboard covers the page's lower part: the terminal keeps to what is left.
window.visualViewport?.addEventListener("resize", () => {
  $("shell").style.height = `${window.visualViewport.height}px`;
});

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

// ── Icons ───────────────────────────────────────────────────────────────────
// The Android app's own: one line weight, round ends, on a 24 by 24 grid. A stroke that
// starts with "fill:" is filled instead.

const ICONS = {
  Leave: ["M3 20 V11 A6 6 0 0 1 13.2 6.8", "M9 15 H21 M17.5 11.5 L21 15 L17.5 18.5"],
  Keyboard: ["M4.5 6 H19.5 A2.5 2.5 0 0 1 22 8.5 V15.5 A2.5 2.5 0 0 1 19.5 18 H4.5 A2.5 2.5 0 0 1 2 15.5 V8.5 A2.5 2.5 0 0 1 4.5 6 Z", "M6.5 10 H6.6 M10.2 10 H10.3 M13.8 10 H13.9 M17.4 10 H17.5 M8.5 14 H15.5"],
  Settings: ["M4 7 H13 M17 7 H20 M4 12 H7 M11 12 H20 M4 17 H13 M17 17 H20", "M15 5 A2 2 0 1 1 15 9 A2 2 0 1 1 15 5 Z", "M9 10 A2 2 0 1 1 9 14 A2 2 0 1 1 9 10 Z", "M15 15 A2 2 0 1 1 15 19 A2 2 0 1 1 15 15 Z"],
  Keys: ["M12 3 L19 5.8 V11.5 C19 16 16.2 19.4 12 21 C7.8 19.4 5 16 5 11.5 V5.8 Z", "fill:M12 9 A1.7 1.7 0 1 1 12 12.4 A1.7 1.7 0 1 1 12 9 Z", "M12 12 V15"],
  Folder: ["M3 7.5 A1.5 1.5 0 0 1 4.5 6 H9 L11 8 H19.5 A1.5 1.5 0 0 1 21 9.5 V17.5 A1.5 1.5 0 0 1 19.5 19 H4.5 A1.5 1.5 0 0 1 3 17.5 Z"],
  // Full screen: the four corners of the picture.
  Full: ["M4 9 V6 A2 2 0 0 1 6 4 H9 M15 4 H18 A2 2 0 0 1 20 6 V9 M20 15 V18 A2 2 0 0 1 18 20 H15 M9 20 H6 A2 2 0 0 1 4 18 V15"],
  Remove: ["M4.5 7 H19.5 M9.5 7 V4.5 H14.5 V7", "M6.5 7 L7.5 19.5 H16.5 L17.5 7", "M10.3 10.5 V16 M13.7 10.5 V16"],
  ArrowUp: ["M12 19 V5 M6.5 10.5 L12 5 L17.5 10.5"],
  Close: ["M6 6 L18 18 M18 6 L6 18"],
  Prompt: ["M5 7 L11 12 L5 17 M13 17.5 H19.5"],
  Computer: ["M5 5 H19 A2 2 0 0 1 21 7 V14 A2 2 0 0 1 19 16 H5 A2 2 0 0 1 3 14 V7 A2 2 0 0 1 5 5 Z", "M9 20 H15 M12 16 V20"],
  Stop: ["M7 7 H17 V17 H7 Z"],
};

/** Turns a button into its icon; what it said becomes what it is called. */
function iconButton(button, name) {
  const label = button.title || button.textContent.trim();
  button.title = label;
  button.setAttribute("aria-label", label);
  button.classList.add("icon");
  button.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true">${ICONS[name].map((s) => (s.startsWith("fill:") ? `<path class="fill" d="${s.slice(5)}"/>` : `<path d="${s}"/>`)).join("")}</svg>`;
}
document.querySelectorAll("button[data-icon]").forEach((b) => iconButton(b, b.dataset.icon));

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

// The list is found again where it was left, after a session or a terminal.
let homeAt = 0;
function leaveHome() { if (!$("home").hidden) homeAt = window.scrollY; }
function backHome() { requestAnimationFrame(() => window.scrollTo(0, homeAt)); }

function listHosts() {
  const list = $("hosts");
  list.replaceChildren();
  const hosts = Store.hosts();
  $("empty").hidden = hosts.length > 0;
  $("logout").hidden = hosts.length === 0;
  for (const host of hosts) {
    const li = document.createElement("li");
    // The name opens and closes the computer's rows. A computer starts closed.
    const shown = Store.get("expanded", []).includes(host.id);
    const open = Object.assign(document.createElement("button"), { className: "open" });
    open.setAttribute("aria-expanded", String(shown));
    open.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="${shown ? "M6.5 9.5 L12 15 L17.5 9.5" : "M9.5 6.5 L15 12 L9.5 17.5"}"/></svg>`;
    open.append(Object.assign(document.createElement("span"), { textContent: host.name }));
    open.onclick = () => {
      const all = Store.get("expanded", []).filter((id) => id !== host.id);
      Store.set("expanded", shown ? all : [...all, host.id]);
      listHosts();
    };
    const remove = Object.assign(document.createElement("button"), { className: "remove", title: `Remove ${host.name}` });
    iconButton(remove, "Remove");
    remove.onclick = () => {
      if (!confirm(`Remove ${host.name}?`)) return;
      // The computer drops this browser as well, when it is online.
      forget(host).catch(() => {});
      Store.remove(host.id);
      listHosts();
    };
    li.append(open, remove);
    const row = (icon, name, act) => {
      const go = Object.assign(document.createElement("button"), { className: "service" });
      go.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true">${icon.map((d) => `<path d="${d}"/>`).join("")}</svg>`;
      go.append(Object.assign(document.createElement("span"), { textContent: name }));
      go.onclick = act;
      li.append(go);
    };
    // Its screen comes first, a row like any other.
    if (shown && hasScreen(host)) row(ICONS.Computer, "Screen", () => connect(host));
    if (shown && !hasScreen(host) && !terminalsOf(host).length) li.append(Object.assign(document.createElement("p"), { className: "none", textContent: Store.get(`pages.${host.id}`, 0) ? "Web pages open in the Android app only." : "No services." }));
    // Its terminals, each opened with a click.
    for (const service of shown ? terminalsOf(host) : []) {
      row(ICONS.Prompt, service.name, () => openShell(host, service));
    }
    list.append(li);
    learnTerminals(host);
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
  $("ask-copy").hidden = true;
  ask = new Ask(relay, $("name").value.trim() || deviceName(), {
    ready: (code) => {
      $("ask-code").innerHTML = qrSvg(`karst:${code}`);
      $("ask-state").textContent = "Scan with Karst on a paired phone.";
      // The same code as text, for a phone that cannot scan this screen.
      $("ask-copy").textContent = "Copy code";
      $("ask-copy").hidden = !navigator.clipboard?.writeText;
      $("ask-copy").onclick = () => navigator.clipboard.writeText(code).then(() => { $("ask-copy").textContent = "Copied"; }).catch(() => {});
    },
    done: (hosts) => {
      $("pairing").close();
      listHosts();
    },
    lost: () => { $("ask-code").replaceChildren(); $("ask-copy").hidden = true; $("ask-state").textContent = "Relay unreachable."; },
  });
}

// For a browser that is not one's own: nothing of Karst is left in it afterwards.
$("logout").onclick = () => { $("leaving").returnValue = ""; $("leaving").showModal(); };
$("leaving").addEventListener("close", async () => {
  if ($("leaving").returnValue !== "yes") return;
  $("logout").disabled = $("add").disabled = true;
  $("logout").textContent = "Logging out…";
  // While the key is still here: every computer that is online drops this browser too.
  await Promise.all(Store.hosts().map((host) => forget(host).catch(() => false)));
  Store.clear();
  await Keys.forget();
  location.reload();
});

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
  leaveHome();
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
    file: onFile,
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
      filesLost();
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
  backHome();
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
    // The trackpad's pointer starts in the middle of a screen it has not been on.
    if (!pad.at || pad.w !== ui.screen.w || pad.h !== ui.screen.h) Object.assign(pad, { at: { x: ui.screen.w >> 1, y: ui.screen.h >> 1 }, w: ui.screen.w, h: ui.screen.h });
    $("act-cad").hidden = !ui.can.has("cad");
    $("act-files").hidden = !ui.can.has("files");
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
  placePointer();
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
$("act-cad").onclick = () => { ui.session?.send({ t: "act", a: "cad" }); $("menu").hidden = true; back(); };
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
  const label = document.fullscreenElement ? "Exit full screen" : "Full screen";
  $("act-full").title = label;
  $("act-full").setAttribute("aria-label", label);
  $("shell-full").title = label;
  $("shell-full").setAttribute("aria-label", label);
  if (!document.fullscreenElement) navigator.keyboard?.unlock?.();
  layout();
});

// ── Files ───────────────────────────────────────────────────────────────────
// The host's folders are looked through here; a file is got with a click and sent with the
// button or by dropping it on this window. Requests and answers are text, file data is
// binary: four bytes that say which transfer, then the bytes.

const CHUNK = 16000;
const FILE_ERRORS = { locked: "Computer locked.", nobody: "Nobody signed in.", denied: "Access denied.", gone: "Not found.", full: "Disk full.", late: "No answer.", failed: "Transfer failed." };
const files = {
  id: 1,
  path: "",
  up: null,
  items: [],
  listing: 0,
  late: 0,
  job: null,
  sort: Store.get("fileSort", "name"),
};

function filesNote(text) {
  $("files-note").hidden = !text;
  $("files-note").textContent = text || "";
}

function listFiles(path, query) {
  const id = (files.listing = ++files.id);
  files.pending = [];
  filesNote(query ? "Searching…" : "");
  clearTimeout(files.late);
  // A Mac may first ask its owner whether Karst may open the folder.
  files.late = setTimeout(() => { if (files.listing === id) { files.listing = 0; filesNote(FILE_ERRORS.late); } }, 20000);
  const ask = { t: "ls", id, p: path };
  if (query) ask.q = query;
  if (!ui.session?.sendFile(ask)) filesNote(FILE_ERRORS.failed);
}

const sizeText = (n) => (n < 1000 ? `${n} B` : n < 1e6 ? `${(n / 1e3).toFixed(0)} kB` : n < 1e9 ? `${(n / 1e6).toFixed(1)} MB` : `${(n / 1e9).toFixed(2)} GB`);
const dateText = (s) => (s ? new Date(s * 1000).toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" }) : "");
// A folder's listing gives names; the host's way of joining folder and name is Windows'.
const pathOf = (item) => item.p || (files.path.endsWith("\\") ? files.path + item.n : `${files.path}\\${item.n}`);

function showFiles() {
  const key = files.sort.replace(/^-/, "");
  const turn = files.sort.startsWith("-") ? -1 : 1;
  const by = { name: (a, b) => a.n.localeCompare(b.n, undefined, { numeric: true, sensitivity: "base" }), date: (a, b) => a.m - b.m, size: (a, b) => a.s - b.s }[key];
  const sorted = [...files.items].sort((a, b) => (!!b.d - !!a.d) || turn * by(a, b) || a.n.localeCompare(b.n));
  document.querySelectorAll(".files-sort button").forEach((b) => {
    b.classList.toggle("on", b.dataset.sort === key);
    b.textContent = { name: "Name", date: "Modified", size: "Size" }[b.dataset.sort] + (b.dataset.sort === key ? (turn > 0 ? " ↑" : " ↓") : "");
  });
  $("files-list").replaceChildren(...sorted.map((item) => {
    const li = document.createElement("li");
    if (item.d) li.className = "dir";
    for (const [cls, text] of [["n", item.n], ["m", dateText(item.m)], ["s", item.d ? "" : sizeText(item.s)]]) li.append(Object.assign(document.createElement("span"), { className: cls, textContent: text }));
    li.title = item.p || item.n;
    li.onclick = () => (item.d ? openFolder(pathOf(item)) : getFile(item));
    return li;
  }));
  $("files-title").textContent = files.name || "Files";
  $("files-up").disabled = files.up === null;
}

function openFolder(path) {
  $("files-search").value = "";
  listFiles(path);
}

function jobShow(text, part) {
  $("files-job").hidden = text === null;
  $("files-job-text").textContent = text || "";
  $("files-job-bar").value = part || 0;
}

function jobEnd(note) {
  const job = files.job;
  files.job = null;
  jobShow(null);
  if (note) filesNote(note);
  job?.finish?.();
}

/** Gets one file from the host: to a place the person picks, or to the downloads. */
async function getFile(item) {
  if (files.job) return;
  const job = (files.job = { kind: "get", id: ++files.id, name: item.n, size: item.s, got: 0, parts: [], writing: Promise.resolve() });
  jobShow(`Getting ${item.n}…`, 0);
  filesNote("");
  if (window.showSaveFilePicker) {
    try {
      // Straight to disk, so a large file does not have to fit in memory.
      job.out = await (await showSaveFilePicker({ suggestedName: item.n })).createWritable();
    } catch (e) {
      if (files.job === job) jobEnd(e?.name === "AbortError" ? "" : FILE_ERRORS.failed);
      return;
    }
  }
  if (files.job !== job) return job.out?.abort?.();
  if (!ui.session?.sendFile({ t: "get", id: job.id, p: pathOf(item) })) jobEnd(FILE_ERRORS.failed);
}

/** Sends files to the folder that is shown; from the first list, to the host's downloads. */
async function sendFiles(list) {
  const dir = files.path;
  for (const file of list) {
    if (files.job || !ui.session) return;
    const job = (files.job = { kind: "put", id: ++files.id, name: file.name, size: file.size, sent: 0 });
    jobShow(`Sending ${file.name}…`, 0);
    filesNote("");
    const ended = new Promise((finish) => { job.finish = finish; });
    const opened = new Promise((go) => { job.opened = go; });
    if (!ui.session.sendFile({ t: "put", id: job.id, dir, name: file.name, size: file.size })) jobEnd(FILE_ERRORS.failed);
    if (await Promise.race([opened, ended.then(() => false)])) {
      for (let at = 0; at < file.size && files.job === job; at += 256 * 1024) {
        let block;
        try {
          block = new Uint8Array(await file.slice(at, at + 256 * 1024).arrayBuffer());
        } catch {
          ui.session?.sendFile({ t: "stop", id: job.id });
          jobEnd(FILE_ERRORS.failed);
          break;
        }
        for (let i = 0; i < block.length && files.job === job; i += CHUNK) {
          const part = block.subarray(i, i + CHUNK);
          const msg = new Uint8Array(4 + part.length);
          new DataView(msg.buffer).setUint32(0, job.id);
          msg.set(part, 4);
          if (!(await ui.session?.fileRoom()) || !ui.session.sendFile(msg)) { jobEnd(FILE_ERRORS.failed); break; }
          job.sent += part.length;
        }
        if (files.job === job) jobShow(`Sending ${file.name}…`, job.sent / Math.max(1, file.size));
      }
      if (files.job === job) ui.session?.sendFile({ t: "end", id: job.id });
    }
    await ended;
  }
  // The new files show in the folder they went to.
  if (ui.session && $("files").open && files.path === dir && dir) listFiles(dir);
}

function onFile(data) {
  const job = files.job;
  if (typeof data !== "string") {
    if (!job || job.kind !== "get" || new DataView(data).getUint32(0) !== job.id) return;
    const part = new Uint8Array(data, 4);
    job.got += part.length;
    if (job.out) job.writing = job.writing.then(() => job.out.write(part)).catch(() => { job.broken = true; });
    else job.parts.push(part);
    jobShow(`Getting ${job.name}…`, job.got / Math.max(1, job.size));
    return;
  }
  let msg;
  try { msg = JSON.parse(data); } catch { return; }
  if (msg.t === "ls" && msg.id === files.listing) {
    files.pending.push(...(msg.items || []));
    if (msg.more) return;
    clearTimeout(files.late);
    files.listing = 0;
    Object.assign(files, { path: msg.p || "", name: msg.name || "", up: msg.up ?? null, items: files.pending });
    filesNote(msg.cut ? "List cut short." : files.items.length ? "" : "Empty.");
    showFiles();
  } else if (msg.t === "err" && msg.id === files.listing) {
    clearTimeout(files.late);
    files.listing = 0;
    filesNote(FILE_ERRORS[msg.code] || FILE_ERRORS.failed);
  } else if (job && msg.id === job.id) {
    if (msg.t === "err") {
      job.out?.abort?.().catch(() => {});
      jobEnd(FILE_ERRORS[msg.code] || FILE_ERRORS.failed);
    } else if (msg.t === "get") {
      job.size = msg.size;
    } else if (msg.t === "put") {
      job.name = msg.name || job.name;
      job.opened(true);
    } else if (msg.t === "done" && job.kind === "put") {
      jobEnd(`Sent ${job.name}.`);
    } else if (msg.t === "done") {
      finishGet(job);
    }
  }
}

async function finishGet(job) {
  if (job.out) {
    await job.writing;
    try {
      if (job.broken) throw new Error("write");
      await job.out.close();
    } catch {
      if (files.job === job) jobEnd(FILE_ERRORS.failed);
      return;
    }
  } else {
    const link = Object.assign(document.createElement("a"), { href: URL.createObjectURL(new Blob(job.parts)), download: job.name });
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
  }
  if (files.job === job) jobEnd(`Got ${job.name}.`);
}

function stopJob() {
  const job = files.job;
  if (!job) return;
  ui.session?.sendFile({ t: "stop", id: job.id });
  job.out?.abort?.().catch(() => {});
  jobEnd("Cancelled.");
}

/** The session is gone, and every transfer with it. */
function filesLost() {
  if (files.job) { files.job.out?.abort?.().catch(() => {}); jobEnd(""); }
  clearTimeout(files.late);
  if ($("files").open) $("files").close();
}

$("act-files").onclick = () => {
  $("menu").hidden = true;
  releaseKeys();
  $("files").showModal();
  if (!files.items.length || files.host !== ui.host.id) { files.host = ui.host.id; files.items = []; showFiles(); listFiles(""); }
};
$("files-close").onclick = () => $("files").close();
$("files").addEventListener("close", back);
$("files-up").onclick = () => files.up !== null && openFolder(files.up);
$("files-search").onkeydown = (e) => { if (e.key === "Enter") listFiles(files.path, e.target.value.trim()); };
$("files-search").addEventListener("search", (e) => { if (!e.target.value) listFiles(files.path); });
$("files-send").onclick = () => $("files-pick").click();
$("files-pick").onchange = (e) => { const list = [...e.target.files]; e.target.value = ""; sendFiles(list); };
$("files-job-stop").onclick = stopJob;
document.querySelectorAll(".files-sort button").forEach((b) => {
  b.onclick = () => {
    const key = b.dataset.sort;
    // A second click on the same heading turns the order round.
    files.sort = files.sort === key ? `-${key}` : key;
    Store.set("fileSort", files.sort);
    showFiles();
  };
});
for (const type of ["dragenter", "dragover"]) $("files").addEventListener(type, (e) => { e.preventDefault(); $("files").classList.add("drop"); });
$("files").addEventListener("dragleave", () => $("files").classList.remove("drop"));
$("files").addEventListener("drop", (e) => {
  e.preventDefault();
  $("files").classList.remove("drop");
  sendFiles([...e.dataTransfer.files].filter((f) => f.size || f.type));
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
/** Sends the move that was waiting for the next picture, if one is. */
function flush() {
  if (pending) ui.session?.send({ t: "mv", ...pending, n: ++ui.moves });
  pending = null;
}
function move(e) {
  const p = at(e);
  if (!p) return;
  // One move for each picture the browser draws is as many as anyone can see.
  if (!pending) requestAnimationFrame(flush);
  pending = p;
}
function moveNow(e) {
  const p = at(e);
  if (p) ui.session?.send({ t: "mv", ...p, n: ++ui.moves });
  pending = pending && p;
}
// A button goes down or up where the pointer is by now, not where it was a picture ago.
const button = (b, d) => { flush(); ui.session?.send({ t: "btn", b, d }); };
const BUTTONS = ["l", "m", "r"];

const fingers = new Map();
let press = null;
let pinch = null;

// On a touch screen there are two ways to work the mouse. Trackpad mode: the finger moves a
// pointer drawn on the picture, as on a laptop, and a tap clicks where that pointer is. Touch
// mode: a tap clicks where the finger is.
const pad = { on: Store.get("trackpad", true), at: null, w: 0, h: 0, lastTap: 0, lastAt: null };
const trackpad = () => touch && pad.on;

function placePointer() {
  const el = $("pointer");
  // An SVG element has no hidden of its own: the attribute does it.
  const shown = !!(trackpad() && ui.session && pad.at && ui.screen.w);
  el.toggleAttribute("hidden", !shown);
  if (!shown) return;
  const [box, room] = [video.getBoundingClientRect(), stage.getBoundingClientRect()];
  const x = box.left - room.left + (pad.at.x / ui.screen.w) * box.width;
  const y = box.top - room.top + (pad.at.y / ui.screen.h) * box.height;
  // The tip of the arrow is at 4, 2 of its drawing.
  el.style.transform = `translate(${x - 4}px, ${y - 2}px)`;
}

// The choice is in the settings, and only on a touch screen: a mouse has its own pointer.
$("row-pointer").hidden = !touch;
$("set-pointer").value = pad.on ? "pad" : "touch";
$("set-pointer").onchange = (e) => { pad.on = e.target.value === "pad"; Store.set("trackpad", pad.on); placePointer(); };

const sendPad = () => {
  if (!pending) requestAnimationFrame(flush);
  pending = { x: Math.round(pad.at.x), y: Math.round(pad.at.y) };
};

/** Moves the trackpad's pointer as far on the glass as the finger went. */
function padMove(dx, dy) {
  const box = video.getBoundingClientRect();
  if (!box.width || !ui.screen.w || !pad.at) return;
  pad.at.x = Math.min(ui.screen.w - 1, Math.max(0, pad.at.x + (dx / box.width) * ui.screen.w));
  pad.at.y = Math.min(ui.screen.h - 1, Math.max(0, pad.at.y + (dy / box.height) * ui.screen.h));
  sendPad();
  // Zoomed in, the picture moves along so that the pointer stays in the middle part of the window.
  const room = stage.getBoundingClientRect();
  const keep = (at, start, size, space, pan) => {
    const over = size - space;
    if (over <= 0) return pan;
    const [lo, hi] = [space * 0.3, space * 0.7];
    const now = start + at * size;
    return clamp01(pan + (now < lo ? now - lo : now > hi ? now - hi : 0) / over);
  };
  ui.pan.x = keep(pad.at.x / ui.screen.w, box.left - room.left, box.width, room.width, ui.pan.x);
  ui.pan.y = keep(pad.at.y / ui.screen.h, box.top - room.top, box.height, room.height, ui.pan.y);
  layout();
}

const click = (b) => { button(b, true); button(b, false); };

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
  fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (fingers.size === 1 && trackpad()) {
    // A finger: it moves the pointer, a tap clicks, a long press is the right button, and a
    // second tap that stays down holds the left button for a drag.
    const again = pad.lastAt && e.timeStamp - pad.lastTap < 300 && Math.hypot(e.clientX - pad.lastAt.x, e.clientY - pad.lastAt.y) < 40;
    press = { pad: true, moved: false, done: false, hold: !!again, start: e.timeStamp, two: false, timer: 0 };
    if (again) button("l", true);
    else press.timer = setTimeout(() => { if (press && !press.moved) { press.done = true; click("r"); navigator.vibrate?.(15); } }, 550);
  } else if (fingers.size === 1) {
    // A finger: one taps or drags, a long press is the right button, two scroll.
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
      if (!press.pad || press.hold) button("l", false);
      // In trackpad mode two fingers that only tap are the right button.
      press = press.pad && !press.done ? { pad: true, two: true, done: false, start: press.start, timer: 0 } : null;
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
  if (fingers.size === 1 && press?.pad && !press.two) {
    if (!press.moved && Math.hypot(e.clientX - was.x, e.clientY - was.y) > 8) {
      press.moved = true;
      clearTimeout(press.timer);
      fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      return;
    }
    if (!press.moved || press.done) return;
    padMove(e.clientX - was.x, e.clientY - was.y);
    fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  } else if (fingers.size === 1) {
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
  const tapped = e.type === "pointerup";
  if (press?.pad) {
    clearTimeout(press.timer);
    if (press.two) {
      // The first of two fingers to leave decides it; the second has nothing left to do.
      if (tapped && pinch && !pinch.mode && e.timeStamp - press.start < 350) click("r");
      press = null;
    } else {
      if (press.hold) { button("l", false); pad.lastTap = 0; }
      else if (tapped && !press.moved && !press.done) { click("l"); pad.lastTap = e.timeStamp; pad.lastAt = { x: e.clientX, y: e.clientY }; }
      press = null;
    }
    pinch = null;
    return;
  }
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
