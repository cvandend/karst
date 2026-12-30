// Rendezvous server: brings a host (the computer) and its clients (the phones) together.
// It only passes messages. Hosts and clients sign what matters with their own keys, so this
// server can neither read a session nor pretend to be either side.

export interface Env {
  ROOMS: DurableObjectNamespace;
  TURN_KEY_ID?: string;
  TURN_KEY_TOKEN?: string;
  // The public half of the release key. Without it this server hands out no updates.
  RELEASE_PUB?: string;
  // The relay key. When it is set, only hosts and clients that send it are let in, so nobody
  // else can use this relay (and its TURN allowance) for computers of their own.
  RELAY_KEY?: string;
  // The public half of an account key. When it is set, a client is only passed on after it
  // has sent a token signed with that key, and TURN is only handed out while such a client
  // is connected. Hosts are not asked for one. Unset, the default, nothing is checked.
  ACCOUNT_PUB?: string;
  // Where a client signs in and gets its token: https://account.example. Told to every client.
  ACCOUNT_URL?: string;
}

// True when the request carries the relay key, or when this relay asks for none.
function allowed(req: Request, env: Env): boolean {
  const key = env.RELAY_KEY?.trim();
  if (!key) return true;
  const given = new TextEncoder().encode((req.headers.get("Authorization") ?? "").replace(/^Bearer\s+/i, ""));
  const wanted = new TextEncoder().encode(key);
  return given.byteLength === wanted.byteLength && crypto.subtle.timingSafeEqual(given, wanted);
}

const MAX_MESSAGE = 64 * 1024;
const MAX_CLIENTS = 8;
const PART = 1 << 20;
const MAX_PARTS = 200;

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    const url = new URL(req.url);
    // Releases are kept by one room of their own.
    if (url.pathname.startsWith("/v1/update/")) return env.ROOMS.get(env.ROOMS.idFromName("updates")).fetch(req);
    // Karst Support, the program for someone who wants help once, comes from the same release.
    if (url.pathname === "/support" && req.method === "GET") return env.ROOMS.get(env.ROOMS.idFromName("updates")).fetch(new Request(new URL("/v1/update/support/windows-x64", url), req));
    // The web client asks this to learn that the page it came with is served by a relay.
    if (url.pathname === "/v1/hello") return new Response("karst-relay", { headers: { "Cache-Control": "no-store" } });
    const m = url.pathname.match(/^\/v1\/(host|client)\/([0-9a-f]{32})$/);
    if (!m) return new Response(url.pathname === "/" ? "ok" : "not found", { status: url.pathname === "/" ? 200 : 404 });
    if (req.headers.get("Upgrade") !== "websocket") return new Response("expected a websocket", { status: 426 });
    if (!allowed(req, env)) return new Response("this relay needs its key", { status: 401 });
    return env.ROOMS.get(env.ROOMS.idFromName(m[2])).fetch(req);
  },
};

type Attachment =
  | { role: "host"; hostId: string; nonce: string; authed: boolean; at?: number }
  // `until` is when the client's account token runs out, in seconds; absent until it sent one.
  | { role: "client"; cid: string; until?: number };

const b64u = (s: string) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
const hex = (b: ArrayBuffer | Uint8Array) => [...new Uint8Array(b as ArrayBuffer)].map((x) => x.toString(16).padStart(2, "0")).join("");
const randomHex = (n: number) => hex(crypto.getRandomValues(new Uint8Array(n)));

// An account token is `<payload>.<signature>`, both base64url. The payload is JSON with `exp`
// (seconds) and `sub`, an id that says nothing about the person. The signature is ECDSA P-256
// over `karst1|account|<payload>`. Answers when the token runs out, or why it is not taken.
export async function accountToken(token: unknown, pub: string, now: number): Promise<number | "invalid" | "expired"> {
  try {
    if (typeof token !== "string" || token.length > 2048) return "invalid";
    const [payload, sig, more] = token.split(".");
    if (!payload || !sig || more !== undefined) return "invalid";
    const key = await crypto.subtle.importKey("raw", b64u(pub.trim()), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
    const data = new TextEncoder().encode(`karst1|account|${payload}`);
    if (!(await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, b64u(sig), data))) return "invalid";
    const p = JSON.parse(new TextDecoder().decode(b64u(payload))) as { exp?: unknown; sub?: unknown };
    if (typeof p.exp !== "number" || !Number.isFinite(p.exp) || typeof p.sub !== "string" || !p.sub) return "invalid";
    return p.exp > now ? p.exp : "expired";
  } catch {
    return "invalid";
  }
}

export class Room {
  constructor(private ctx: DurableObjectState, private env: Env) {
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(req: Request): Promise<Response> {
    if (new URL(req.url).pathname.startsWith("/v1/update/")) return this.update(req);
    const m = new URL(req.url).pathname.match(/^\/v1\/(host|client)\/([0-9a-f]{32})$/)!;
    const role = m[1] as "host" | "client";
    const pair = new WebSocketPair();
    const ws = pair[1];
    if (role === "host") {
      const att: Attachment = { role, hostId: m[2], nonce: randomHex(16), authed: false };
      this.ctx.acceptWebSocket(ws, ["host"]);
      ws.serializeAttachment(att);
      ws.send(JSON.stringify({ t: "challenge", nonce: att.nonce }));
    } else {
      if (this.ctx.getWebSockets("client").length >= MAX_CLIENTS) return new Response("busy", { status: 503 });
      const att: Attachment = { role, cid: randomHex(8) };
      this.ctx.acceptWebSocket(ws, ["client", "c:" + att.cid]);
      ws.serializeAttachment(att);
      ws.send(JSON.stringify(this.hello(this.host() !== null)));
    }
    return new Response(null, { status: 101, webSocket: pair[0] });
  }

  // ── Releases ──
  // A release is a signed list of programs plus their parts of at most a megabyte. Anyone may
  // offer one, but only what the release key has signed is taken, and every part must have
  // the hash the signed list gives it. So no password is needed to publish, and this server
  // could not slip in a program of its own: the computers check the same signature again.

  private async manifest(text: string): Promise<{ n: number; os: string; parts: string[] } | null> {
    try {
      if (!this.env.RELEASE_PUB) return null;
      const e = JSON.parse(text) as { m: string; sig: string };
      const key = await crypto.subtle.importKey("raw", b64u(this.env.RELEASE_PUB.trim()), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
      const data = new TextEncoder().encode(`karst1|release|${e.m}`);
      if (!(await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, b64u(e.sig), data))) return null;
      const m = JSON.parse(e.m) as { n: number; os: string; files: { parts: string[] }[] };
      const parts = m.files.flatMap((f) => f.parts);
      if (!Number.isSafeInteger(m.n) || parts.length > MAX_PARTS || !parts.every((p) => /^[0-9a-f]{64}$/.test(p))) return null;
      return { n: m.n, os: m.os, parts };
    } catch {
      return null;
    }
  }

  private async update(req: Request): Promise<Response> {
    const store = this.ctx.storage;
    const path = new URL(req.url).pathname.slice("/v1/update/".length).split("/");
    const no = (status: number, text: string) => new Response(text, { status });

    if (path[0] === "support") {
      // The parts of karst-support.exe, one after the other, as a download.
      const live = await store.get<string>("live:" + (path[1] ?? ""));
      let file: { size: number; parts: string[] } | undefined;
      try {
        file = JSON.parse(JSON.parse(live ?? "{}").m ?? "{}").files?.find((f: { name: string }) => f.name === "karst-support.exe");
      } catch {}
      if (req.method !== "GET" || !file) return no(404, "not found");
      const parts = file.parts;
      let i = 0;
      const body = new ReadableStream({
        async pull(controller) {
          if (i >= parts.length) return controller.close();
          const data = await store.get<ArrayBuffer>("part:" + parts[i++]);
          if (!data) return controller.error(new Error("a part is missing"));
          controller.enqueue(new Uint8Array(data));
        },
      });
      return new Response(body, { headers: { "Content-Type": "application/octet-stream", "Content-Length": String(file.size), "Content-Disposition": 'attachment; filename="karst-support.exe"', "Cache-Control": "no-store" } });
    }

    if (path[0] === "part" && /^[0-9a-f]{64}$/.test(path[1] ?? "")) {
      const hash = path[1];
      if (req.method === "GET") {
        const data = await store.get<ArrayBuffer>("part:" + hash);
        return data ? new Response(data, { headers: { "Content-Type": "application/octet-stream", "Cache-Control": "public, max-age=31536000, immutable" } }) : no(404, "not found");
      }
      if (req.method !== "PUT") return no(405, "no");
      // Only parts of a release that was offered a moment ago are taken.
      const offered = await store.list<string>({ prefix: "offered:" });
      let wanted = false;
      for (const text of offered.values()) wanted ||= (await this.manifest(text))?.parts.includes(hash) ?? false;
      if (!wanted) return no(403, "not part of an offered release");
      const body = await req.arrayBuffer();
      if (body.byteLength > PART || hex(await crypto.subtle.digest("SHA-256", body)) !== hash) return no(400, "not this part");
      await store.put("part:" + hash, body);
      return new Response("ok");
    }

    const os = path[0] ?? "";
    if (!/^[a-z0-9-]{1,24}$/.test(os)) return no(404, "not found");
    if (req.method === "GET" && path.length === 1) {
      const live = await store.get<string>("live:" + os);
      return live ? new Response(live, { headers: { "Content-Type": "application/json", "Cache-Control": "no-store" } }) : no(404, "no release");
    }
    if (req.method === "PUT" && path.length === 1) {
      const text = await req.text();
      const m = text.length <= MAX_MESSAGE ? await this.manifest(text) : null;
      if (!m || m.os !== os) return no(403, "not signed with the release key");
      const live = await store.get<string>("live:" + os);
      if (live && ((await this.manifest(live))?.n ?? 0) >= m.n) return no(409, "not newer than the release that is out");
      await store.put("offered:" + os, text);
      return new Response("ok");
    }
    if (req.method === "POST" && path[1] === "live") {
      const text = await store.get<string>("offered:" + os);
      const m = text ? await this.manifest(text) : null;
      if (!text || !m) return no(404, "nothing was offered");
      for (const p of m.parts) if ((await store.get("part:" + p)) === undefined) return no(409, "a part is missing");
      const before = await store.get<string>("live:" + os);
      await store.put("live:" + os, text);
      await store.delete("offered:" + os);
      // Parts that no release needs any more are thrown away.
      const keep = new Set(m.parts);
      for (const other of (await store.list<string>({ prefix: "live:" })).values()) for (const p of (await this.manifest(other))?.parts ?? []) keep.add(p);
      for (const p of (before ? await this.manifest(before) : null)?.parts ?? []) if (!keep.has(p)) await store.delete("part:" + p);
      return new Response("ok");
    }
    return no(404, "not found");
  }

  // What a client is told first. `account` asks it for its token before anything is passed on.
  private hello(online: boolean): object {
    return this.env.ACCOUNT_PUB?.trim() ? { t: "hello", online, account: this.env.ACCOUNT_URL?.trim().replace(/\/+$/, "") || true } : { t: "hello", online };
  }

  // True while a client with a token that has not run out is connected.
  private subscriber(): boolean {
    const now = Date.now() / 1000;
    return this.ctx.getWebSockets("client").some((c) => {
      const a = c.readyState === 1 ? (c.deserializeAttachment() as Attachment | null) : null;
      return a?.role === "client" && (a.until ?? 0) > now;
    });
  }

  private host(): WebSocket | null {
    // Only a socket that is still open counts, and of several the one that signed in last:
    // a host that was stopped abruptly can linger in the list.
    let best: WebSocket | null = null;
    let bestAt = -1;
    for (const ws of this.ctx.getWebSockets("host")) {
      if (ws.readyState !== 1) continue;
      const a = ws.deserializeAttachment() as Attachment | null;
      if (!a || a.role !== "host" || !a.authed) continue;
      const at = a.at ?? 0;
      if (at >= bestAt) { best = ws; bestAt = at; }
    }
    return best;
  }

  async webSocketMessage(ws: WebSocket, raw: string | ArrayBuffer) {
    if (typeof raw !== "string" || raw.length > MAX_MESSAGE) return ws.close(1009, "too large");
    let msg: any;
    try { msg = JSON.parse(raw); } catch { return ws.close(1003, "not json"); }
    const att = ws.deserializeAttachment() as Attachment;

    if (att.role === "client") {
      const pub = this.env.ACCOUNT_PUB?.trim();
      if (pub && msg.t === "account") {
        // A client may send a fresh token on the same connection whenever its old one runs out.
        const until = await accountToken(msg.token, pub, Date.now() / 1000);
        if (typeof until !== "number") return ws.send(JSON.stringify({ t: "account", ok: false, why: until }));
        ws.serializeAttachment({ ...att, until });
        return ws.send(JSON.stringify({ t: "account", ok: true, until }));
      }
      if (msg.t !== "msg") return;
      if (pub && (att.until ?? 0) <= Date.now() / 1000) {
        return ws.send(JSON.stringify({ t: "account", ok: false, why: att.until === undefined ? "missing" : "expired" }));
      }
      const host = this.host();
      if (!host) return ws.send(JSON.stringify({ t: "offline" }));
      host.send(JSON.stringify({ t: "msg", from: att.cid, d: msg.d }));
      return;
    }

    if (!att.authed) {
      if (msg.t !== "auth" || !(await this.checkHost(att, msg))) return ws.close(1008, "auth failed");
      // A host that crashed never finishes closing, so its socket can stay in the list for a
      // long time. It must no longer count as the host, or messages go to nobody.
      for (const other of this.ctx.getWebSockets("host")) {
        if (other === ws) continue;
        const old = other.deserializeAttachment() as Attachment | null;
        if (old && old.role === "host") other.serializeAttachment({ ...old, authed: false });
        try { other.close(1012, "replaced"); } catch {}
      }
      att.authed = true;
      att.at = Date.now();
      ws.serializeAttachment(att);
      ws.send(JSON.stringify({ t: "ready" }));
      for (const c of this.ctx.getWebSockets("client")) c.send(JSON.stringify(this.hello(true)));
      return;
    }
    if (msg.t === "msg" && typeof msg.to === "string") {
      for (const c of this.ctx.getWebSockets("c:" + msg.to)) c.send(JSON.stringify({ t: "msg", d: msg.d }));
    } else if (msg.t === "ice") {
      ws.send(JSON.stringify({ t: "ice", id: msg.id, servers: await this.iceServers() }));
    }
  }

  // The host id is the hash of the host's public key, so only the owner of that key can
  // register under it.
  private async checkHost(att: Extract<Attachment, { role: "host" }>, msg: any): Promise<boolean> {
    try {
      const pub = b64u(msg.pub);
      const digest = hex(await crypto.subtle.digest("SHA-256", pub)).slice(0, 32);
      if (digest !== att.hostId) return false;
      const key = await crypto.subtle.importKey("raw", pub, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
      const data = new TextEncoder().encode(`karst1|host-auth|${att.hostId}|${att.nonce}`);
      return await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, b64u(msg.sig), data);
    } catch {
      return false;
    }
  }

  private async iceServers(): Promise<unknown[]> {
    const stun = [{ urls: ["stun:stun.cloudflare.com:3478"] }];
    if (!this.env.TURN_KEY_ID || !this.env.TURN_KEY_TOKEN) return stun;
    // With accounts on, TURN is for subscribers: a host alone gets none.
    if (this.env.ACCOUNT_PUB?.trim() && !this.subscriber()) return stun;
    try {
      const r = await fetch(`https://rtc.live.cloudflare.com/v1/turn/keys/${this.env.TURN_KEY_ID}/credentials/generate-ice-servers`, {
        method: "POST",
        headers: { Authorization: `Bearer ${this.env.TURN_KEY_TOKEN}`, "Content-Type": "application/json" },
        body: JSON.stringify({ ttl: 86400 }),
      });
      if (!r.ok) return stun;
      const j = (await r.json()) as { iceServers?: unknown };
      const list = Array.isArray(j.iceServers) ? j.iceServers : j.iceServers ? [j.iceServers] : [];
      return list.length ? list : stun;
    } catch {
      return stun;
    }
  }

  async webSocketClose(ws: WebSocket) { this.gone(ws); }
  async webSocketError(ws: WebSocket) { this.gone(ws); }

  private gone(ws: WebSocket) {
    const att = ws.deserializeAttachment() as Attachment | null;
    if (!att) return;
    if (att.role === "client") {
      this.host()?.send(JSON.stringify({ t: "gone", from: att.cid }));
    } else if (att.authed) {
      for (const c of this.ctx.getWebSockets("client")) c.send(JSON.stringify(this.hello(false)));
    }
  }
}
