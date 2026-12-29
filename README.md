<p align="center">
  <img src="assets/icon/source/karst.svg" width="128" height="128" alt="Karst logo">
</p>

# Karst

Self-hosted remote desktop. A host daemon on Windows or macOS streams the screen to an Android
client over WebRTC and takes mouse, keyboard, clipboard and file transfers back. Signalling goes
through a small Cloudflare Worker that you deploy yourself. There are no accounts and no
third-party servers in the media path.

Beyond the screen, a host can act as a tunnel endpoint for services on its own network:
internal HTTP(S) sites open in the app, and SSH or raw TCP services appear as a loopback port on
the phone. See [Tunnels to internal services](#tunnels-to-internal-services).

## Components

| Component | Path | Stack | Role |
| --- | --- | --- | --- |
| `karstd` | `host/` | Rust, Objective-C on macOS | Host daemon: capture, H.264 encode, input injection, file transfer |
| `karst` | `host/` | Rust | CLI: pairing, relay address, service install, releases |
| Linux host | `linux/`, `homeassistant/` | Rust (same `karstd`), Docker | Host without a screen: services only. Static binary, Home Assistant add-on |
| `karst-tray` | `host/` | Rust, Win32 | Windows tray icon (macOS has a menu bar item inside `karstd`) |
| Android app | `android/` | Kotlin, Jetpack Compose, libwebrtc | Client |
| Web client | `web/` | Static HTML, CSS, JavaScript; WebRTC, WebCrypto | Client for desktop browsers |
| Karst Relay | `server/` | TypeScript, Cloudflare Workers, Durable Objects | Signalling, TURN credentials, optional release hosting |

## Features

- H.264 video with hardware encoding (Media Foundation on Windows, VideoToolbox on macOS) and
  bitrate adaptation from transport-wide congestion control feedback
- Pointer and touch modes, full keyboard including modifiers and IME text
- Clipboard sync, file transfer in both directions with a remote file browser
- Windows: runs as a service, so the lock screen, the sign-in screen and UAC prompts are
  reachable; single-window mode; resolution switching; input blocking and screen blanking
- Wake-on-LAN through another paired host on the same network
- Services: HTTP and HTTPS services on the host's network, listed per host and opened in the
  Android app through the host (allowlist on the host, nothing exposed to the internet); SSH and
  raw TCP services as a loopback port on the phone
- Fallback to TURN over TCP and TLS on port 443 where UDP is blocked
- Signed self-update with automatic rollback
- App lock with PIN or biometrics; a paired device can enrol further devices

## Tunnels to internal services

<img src="assets/screens/services.png" width="270" align="right" alt="Android app: hosts with their services">

A host keeps an allowlist of services on its network. Paired devices see them under the host
and reach them through it over the same end-to-end encrypted WebRTC path as a session. Nothing
is exposed to the internet, no port is forwarded on the router, and the host only ever connects
to the `host:port` of a listed entry.

| URL | In the app |
| --- | --- |
| `http://host[:port][/path]`, `https://…` | Opens in a built-in browser. Requests to the service go through the host; DNS is resolved on the host, so internal names and split-DNS certificates work |
| `ssh://[user@]host[:22]` | Opens a port on `127.0.0.1` on the phone. "Open SSH client" hands `ssh://[user@]127.0.0.1:port` to an installed SSH app. SFTP and `scp` work over the same port |
| `tcp://host:port` | Same loopback port, for any other TCP protocol (RDP, VNC, a database) |

A loopback port stays open in the background (foreground service with a notification) until
it is stopped, and keeps the same number per service. It has no authentication of its own: the
service behind it must authenticate, as SSH does.

Services are managed on the host: "Services…" in the tray menu (Windows) or the menu bar
(macOS), `karst services` in a terminal, or the `services` option of the Home Assistant add-on.
A host does not need a screen for this: the Linux build and the Home Assistant add-on serve
services only. Pull down on the app's home list to fetch changes.

Setup is in [6. Services](#6-services-optional), the wire format in [Services](#services).

<br clear="right">

## Requirements

| | |
| --- | --- |
| Host | Windows 10/11 x64, or macOS on Apple silicon |
| Client | Android 9 (API 28) or later |
| Relay | Cloudflare account (Workers with Durable Objects), Node.js for `wrangler` |
| Build | Rust (stable), JDK 17 and the Android SDK |

## Protocol

Each host has a P-256 key pair. Its relay ID is the first 32 hex digits of the SHA-256 of its
public key. Pairing transfers the host's public key, a one-time 16-byte secret and the relay
address to the client in a QR code; the client proves knowledge of the secret with an HMAC and
registers its own P-256 public key (held in the Android Keystore) with the host.

```
   Client                         Relay                            Host
 (Android)                 (Cloudflare Worker)                   (karstd)
     |                              |                               |
     |                              |<== 1. WebSocket, challenge ===|
     |                              |       signed with host key    |
     |                              |                               |
     |--- 2. hello {pub, nonce, --->|------------------------------>|
     |       sig}                   |       verify sig, look up     |
     |                              |       paired device           |
     |                              |                               |
     |                              |<--- 3. request ICE servers ---|
     |                              |---- STUN + TURN credentials ->|
     |                              |                               |
     |<-----------------------------|<--- 4. SDP offer + sig -------|
     |    verify against host key   |                               |
     |                              |                               |
     |--- 5. SDP answer + sig ----->|------------------------------>|
     |                              |       verify against          |
     |                              |       device key              |
     |                                                              |
     |<================ 6. ICE connectivity checks ================>|
     |        host candidates      (same LAN)                       |
     |        srflx candidates     (UDP hole punching)              |
     |        relay candidates     (TURN)                           |
     |                                                              |
     |<================ 7. DTLS handshake, SRTP/SCTP ==============>|
     |                                                              |
     |    RTP H.264 video                           <------------   |
     |    data channel "input" (JSON)               <----------->   |
     |    data channel "files" (JSON + binary)      <----------->   |
     |                                                              |
     |--- 8. close relay WebSocket                                  |
```

Notes:

- The signatures in steps 4 and 5 cover the SHA-256 of the SDP, which contains the DTLS
  certificate fingerprints. A malicious relay can drop or delay messages but cannot
  impersonate either side or insert itself into the session.
- All ICE candidates are gathered before the offer and answer are sent (no trickle), so the
  signatures cover them as well.
- TURN only relays packets that are already encrypted by DTLS/SRTP.
- The relay keeps one Durable Object per host ID. It stores no session data. It can observe
  which host IDs are online and the IP addresses of both peers.
- If the host is offline, the client asks another paired host that reports the same network
  ID to send a Wake-on-LAN packet, then retries from step 2.

### Services

A host keeps an allowlist of services (`id`, `name`, `url`). The URL is `http://` or `https://`
for a page, `ssh://[user@]host[:22]` or `tcp://host:port` for a plain TCP connection; for those
nothing may follow the port, and the user of an `ssh` URL is only passed to the SSH client on
the device. A paired device
reaches them over a second peer connection that carries data channels only and runs beside a
screen session.

- Relay message `tunnel {pub, nc, sig("karst1|tunnel|<hostId>|<nc>")}`; the host answers with the
  same signed `offer` as for a session. Up to 8 tunnels per host.
- Host-created channel `svc`: `{t:"svcs", list:[{id,name,url}], screen}` on open; accepts `ls`,
  `ping`, `bye`.
- Device-created channels labelled `tcp` carry connections, one at a time per channel, and are
  reused: `{t:"open", id}` → `{t:"ok"}` or `{t:"err", code}` (`unknown`, `unreachable`, `busy`);
  binary messages are bytes (at most 16000 each); `{t:"eof"}` each way; `{t:"end"}` each way closes
  the connection and frees the channel. Channels are never closed while the tunnel lasts.
- Limits: 64 open connections per device, 256 channels per tunnel, 10 s connect timeout.

The host only connects to the `host:port` of a listed service. In the Android app a local HTTP
proxy (loopback, random port, random credentials) feeds a WebView; requests to a listed service go
through the tunnel, a different port on a listed host is refused, anything else goes out
directly from the phone.

For an `ssh` or `tcp` service the app listens on `127.0.0.1` (port derived from host and service
id, so it stays the same; a free one if taken) and forwards each accepted connection over one
`tcp` channel. The listener lives in a foreground service until stopped, with its own tunnel
that is re-established when it breaks. "Open SSH client" fires an `ssh://[user@]127.0.0.1:port`
view intent. The port has no authentication of its own: any app on the phone can connect while
it is open, so the service behind it must authenticate (as SSH does).

### UDP blocked

Before each connection the host sends one STUN binding request over UDP. Without an answer
within a second it gathers relay candidates only, from the `turn:…?transport=tcp` and `turns:`
URLs the relay hands out (ports 80, 443, 3478, 5349), with TLS verified against the WebPKI
roots. `KARST_NO_UDP=1` forces this path for testing (`=tls` or `=tcp` to pick one).

## Setup

### 1. Deploy the relay

```
cd server
npx wrangler deploy
```

Note the URL that wrangler prints (`https://karst-relay.<subdomain>.workers.dev`).

TURN is optional but needed on most mobile networks. Create a TURN key under Realtime in the
Cloudflare dashboard and store it as secrets:

```
npx wrangler secret put TURN_KEY_ID
npx wrangler secret put TURN_KEY_TOKEN
```

Without these the relay hands out STUN only.

To restrict the relay to your own hosts and clients, set a relay key (any random string):

```
npx wrangler secret put RELAY_KEY
```

With `RELAY_KEY` set, the relay answers 401 to every host and client WebSocket that does not
send `Authorization: Bearer <key>`. Hosts take the key as a fragment of the relay address
(`wss://...#<key>`), and pass it to clients in the pairing code and at each session.

### 2. Build the host

```
cd host
cargo build --release
```

Or take a package from the [releases](../../releases): `karst-windows-x64.zip` or
`karst-macos-arm64.tar.gz`. Each holds the programs and the install script of step 3. These
programs carry this repository's release key and update themselves from its releases.

### 3. Install the host

Windows (elevates once, installs a service under `%ProgramFiles%\Karst`, state in
`%ProgramData%\Karst`):

```
.\install-service.ps1 "wss://karst-relay.<subdomain>.workers.dev#<relay key>"
```

macOS (installs `~/Applications/Karst.app` and a per-user LaunchAgent, state in
`~/Library/Application Support/Karst`):

```
bash mac-install.sh "wss://karst-relay.<subdomain>.workers.dev#<relay key>"
```

The macOS installer signs the app with a self-signed certificate that it creates on first run,
so that TCC permissions survive rebuilds and updates. Grant **Screen & System Audio Recording**
and **Accessibility** in System Settings when prompted.

`mac-install-login.sh` (run with `sudo`) additionally installs an agent for the macOS login
window. This is experimental.

### 4. Build the client and pair

```
cd android
./gradlew :app:assembleRelease
```

The release build is signed with the keystore named by `karst.keystore` and
`karst.keystorePassFile` in `~/.gradle/gradle.properties` (PKCS12, key alias `karst`), or with
the local debug key if these are not set.

On the host, choose **Pair a new phone** in the tray or menu bar (or run `karst pair`) and scan
the QR code in the app. The code includes the relay address.

### 5. Web client (optional)

`web/` is five static files (`index.html`, `karst.js`, `karst.css`, `qr.js`, `karst.svg`, about
80 kB) with no build step and no server side. Requirements for the host:

- HTTPS, or `localhost`. WebCrypto and the clipboard need a secure context.
- Files served with their usual content types; `karst.js` and `qr.js` are ES modules.
- No headers, rewrites or cookies needed. The page talks to the relay over WebSocket and to
  the host over WebRTC; nothing goes back to the server it came from.

The page has to know the relay before the first host is paired, for the QR hand-over. It takes
the address from, in this order: a host it already has, the `karst-relay` line in `index.html`,
or the server it came from if that answers `GET /v1/hello` with `karst-relay`.

`tools/web.py` writes a copy with the `karst-relay` line filled in:

```
python tools/web.py wss://your-relay.example dist/web
```

It refuses an address with a relay key (`#...`): the key would be readable by every visitor.
Releases carry the unpatched files as `karst-web.zip`; there, set the line by hand:

```html
<meta name="karst-relay" content="wss://your-relay.example">
```

**Any static host.** Upload the contents of `dist/web` (nginx, Caddy, GitHub Pages, S3 behind
HTTPS, ...).

**Cloudflare Workers, own address.** An assets-only Worker next to the relay. Put the config in
`server/web.local.jsonc` (`*.local.jsonc` is git-ignored):

```jsonc
{
  "name": "karst-web",
  "compatibility_date": "2026-11-01",
  "assets": { "directory": "../dist/web" },
  "workers_dev": true,
  // Optional: a name in a zone of the same account. Wrangler creates the DNS record.
  "routes": [{ "pattern": "karst.example.com", "custom_domain": true }]
}
```

```
python tools/web.py wss://your-relay.example dist/web
npx wrangler deploy --config server/web.local.jsonc
```

Run both again after every change to `web/`. The API token needs Workers Scripts: Edit, and
Workers Routes: Edit plus DNS: Edit on the zone for a custom domain.

**Cloudflare Workers, on the relay.** `server/wrangler.jsonc` lists `web/` as static assets, so
`npx wrangler deploy` in `server/` serves the client at the relay's own address. `/v1/*` stays
the Worker's, and the page finds the relay through `/v1/hello`, so no patching is needed.

**Local.**

```
cd web
python -m http.server 8377 --bind 127.0.0.1
```

#### Pairing

Open the page and choose **Add computer**.

- QR hand-over: the page shows a QR code. Scan it with the Android app (**Add a computer**) on
  a phone that is already paired. After a confirmation the phone passes on its hosts and a
  signed note, valid 30 days, that each host accepts on the browser's first connection.
- Pairing code: paste the text that `karst pair` prints.

**Log out** removes the hosts, the notes, the settings and the device key from the browser.
Before that it sends each host that is online a signed `forget` message
(`karst1|forget|<hostId>|<nonce>`), and the host takes the browser off its device list (host
0.6.10 or later). A host that is offline keeps the entry until `karst unpair`; without the key
it cannot be used. Removing a single host from the list does the same for that host.

#### Storage and trust

The device key is a non-extractable P-256 key in IndexedDB; paired hosts are kept in
`localStorage`. Clearing site data removes both, and the browser has to be paired again. Whoever
serves the page controls the code that uses the key, so host it yourself.

#### Coverage

Covered: screen, zoom, sound, mouse, touch, keyboard, clipboard, file transfer (remote file browser
with search and sorting, drag and drop to send), quality, screen choice, lock, restart, Ctrl+Alt+Del,
wake-on-LAN through another paired host. A file is written straight to disk where the browser has
`showSaveFilePicker` (Chromium); elsewhere it is held in memory until it is complete. Not covered:
single-window mode, passing hosts on to other devices, relays with `RELAY_KEY` (a browser cannot set the
`Authorization` header on a WebSocket).

### 6. Services (optional)

```
karst services add "Home Assistant" http://192.168.1.10:8123
karst services
karst services remove 1
karst services add "NAS shell" ssh://admin@192.168.1.20
karst services add "Remote Desktop" tcp://192.168.1.30:3389
```

The same list is in the tray menu (Windows) and the menu bar (macOS) under "Services…".
"Paired devices…" there lists the paired devices and removes one (`karst devices`,
`karst unpair N`); a removed device's session and tunnels are ended at once, and devices it
vouched for go with it.
Paired devices see the list the next time the app opens. The URL is resolved and connected
from the host.

### 7. Linux host and Home Assistant add-on (optional)

On Linux `karstd` has no screen: it answers `hello` with `error no-screen` and serves
services only. It builds as a static musl binary.

```
docker build -f linux/Dockerfile -t karst .                                               # image
docker build -f linux/Dockerfile --target bin --output type=local,dest=out .              # binaries
docker run -d --init --network host -v karst:/data karst
```

| Variable | |
| --- | --- |
| `KARST_DATA` | State directory (`/data/karst` in the image) |
| `KARST_OPTIONS` | JSON file applied at start: `{"relay": "wss://…#key", "name": "…", "services": [{"name": "…", "url": "…"}]}`. `services` replaces the stored list |
| `KARST_PAGE` | `address:port` of the pairing page (QR code, paired devices, services). Off when unset |
| `KARST_PAGE_FROM` | The only source address the page answers |

The pairing page has no authentication of its own; bind it where only the right people reach
it. Without it: `docker exec <container> /usr/local/bin/karst pair`.

Home Assistant add-on (`homeassistant/karst`): host network, pairing page through ingress
(bound to `172.30.32.1`, answers `172.30.32.2` only), options `relay`, `name`, `services`.
Until images are published, install it as a local add-on:

1. Build the binaries for the machine's architecture and copy `karstd` and `karst` to
   `homeassistant/karst/bin/<arch>/` (`aarch64` or `amd64`).
2. Copy `homeassistant/karst` to `/addons/karst` on the Home Assistant machine.
3. Reload the store, install "Karst", set the relay in the configuration, start it, open
   the web UI and scan the code with the app.

The default service is `http://127.0.0.1:8123`. With TLS on Home Assistant, use the name the
certificate is for.

## CLI

| Command | |
| --- | --- |
| `karst pair [MINUTES]` | Print a one-time pairing code |
| `karst devices` | List paired devices |
| `karst unpair N` | Remove a paired device |
| `karst relay [ADDRESS]` | Show or set the relay address |
| `karst update` | Check for a release and install it |
| `karst wake MAC` | Send a Wake-on-LAN packet |
| `karst services` | List services |
| `karst services add NAME URL` | Add a service (`http`, `https`, `ssh`, `tcp`) |
| `karst services remove N` | Remove a service |
| `karst service install \| remove` | Windows service |
| `karst display install DIR \| remove` | Windows virtual display driver, for hosts without a monitor |
| `karst release keygen \| pub \| make OUT \| publish` | Release signing and publishing |

Logs: `%ProgramData%\Karst\logs\karstd.log` on Windows,
`~/Library/Application Support/Karst/logs/karstd.log` on macOS.

## Updates

`karstd` checks for a release every six hours and on `karst update`. It installs when no
session is active, keeps the previous binaries, and rolls back if the new version does not
reach the relay within three minutes. A rolled-back release is not retried.

Two sources are queried and the higher release number wins:

1. GitHub Releases of this repository (`KARST_RELEASES` at build time points to another URL)
2. The host's own relay (`/v1/update/<target>`)

A release is a manifest with the SHA-256 of every file, signed with a P-256 release key. The
public key is compiled in from `host/release-key.pub`. A manifest with a missing or foreign
signature is ignored, so builds with your own key do not pick up releases of this repository
and vice versa.

### Publishing your own releases

```
karst release keygen            # once; private key goes to ~/.karst/release.key
```

Put the printed public key into `host/release-key.pub` and into `RELEASE_PUB` in
`server/wrangler.jsonc`, then rebuild the host and redeploy the relay. For each release:

```
karst release make out                  # manifest + binaries for this platform
karst release publish --from out        # upload to your relay
```

To use GitHub Releases of a fork instead, attach the files in `out` to a release tagged
`v<version>` and build with `KARST_RELEASES=https://github.com/<owner>/<repo>/releases`.

`python tools/package.py out` adds the packages for a first install to `out`
(`karst-windows-x64.zip`, `karst-macos-arm64.tar.gz`, `karst-web.zip`).

## Continuous integration

`.github/workflows/build.yml` builds the host on Windows and macOS, the Android app and the
relay bundle from a clean checkout, for every `v*` tag and on manual dispatch. The Android
job has no keystore and signs with the runner's debug key.

## Limitations

- Android and web clients only; no iOS app yet
- Services: Android app only; no downloads or file uploads in a page; no UDP; a sleeping host
  is not woken for a service; cookies are per origin, not per host; no built-in terminal (an
  SSH client app is needed)
- Linux host: no self-update; `aarch64` and `amd64` builds are not published yet
- One display per session
- macOS host: no single-window mode, resolution switching, input blocking or screen blanking
- The macOS app is not notarized
- Without `RELAY_KEY`, anyone who knows a relay's URL can register a host on it
- Release hosting on the relay (`/v1/update/...`) is readable without the relay key; uploads
  need a signature of the release key

## License

[Apache License 2.0](LICENSE). Third-party software in the binaries is listed in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md); regenerate it with `python tools/notices.py`
after a change of `host/Cargo.lock`.
