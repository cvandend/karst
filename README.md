<p align="center">
  <img src="assets/icon/source/karst.svg" width="128" height="128" alt="Karst logo">
</p>

# Karst

A self-hosted remote desktop powered by WebRTC. Stream your Windows or macOS screen to a browser or Android app with full mouse, keyboard, clipboard, and file transfer support. Hosts (including Linux) can also act as tunnel endpoints—exposing internal HTTP/HTTPS web apps inside the app and forwarding SSH or other TCP services to a local port on your phone, for an SSH client such as [ConnectBot](https://connectbot.org/). (iOS coming soon.)

Hosts also serve persistent terminals of their own. Everything between host and client is
end-to-end encrypted, with a post-quantum key exchange in the Android app
([Encryption](#encryption)). Signalling goes through a small Cloudflare Worker that you deploy
yourself, without accounts; media takes a direct path, or TURN where there is none.

A hosted relay (paid, with an account) is at [getkarst.net](https://getkarst.net), the hosted web
client at [app.getkarst.net](https://app.getkarst.net). Neither is needed to run Karst.

<p align="center">
  <img src="assets/screens/session.webp" width="720" alt="Session in the Android app: a Windows desktop with the toolbar below it">
</p>

<table align="center">
  <tr>
    <th>Hosts and services</th>
    <th>File transfer</th>
    <th>Terminal</th>
  </tr>
  <tr valign="top">
    <td><picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/screens/app-dark.webp">
      <img src="assets/screens/app-light.webp" width="240" alt="Android app: hosts with their services">
    </picture></td>
    <td><picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/screens/files-dark.webp">
      <img src="assets/screens/files-light.webp" width="240" alt="Android app: remote file browser">
    </picture></td>
    <td><img src="assets/screens/terminal.webp" width="240" alt="Android app: Claude Code in a terminal on the host"></td>
  </tr>
</table>

## Components

| Component | Path | Stack | Role |
| --- | --- | --- | --- |
| `karstd` | `host/` | Rust, Objective-C on macOS | Host daemon: capture, H.264 and Opus encode, input injection, file transfer, services, terminals |
| `karst` | `host/` | Rust | CLI: pairing, relay address, service install, releases |
| Linux host | `linux/`, `homeassistant/` | Rust (same `karstd`), Docker | Host without a screen: services only. Static binary, Home Assistant add-on |
| `karst-tray` | `host/` | Rust, Win32 | Windows tray icon (macOS has a menu bar item inside `karstd`) |
| Android app | `android/` | Kotlin, Jetpack Compose, libwebrtc | Client |
| Web client | `web/` | Static HTML, CSS, JavaScript; WebRTC, WebCrypto | Client for desktop browsers |
| Karst Relay | `server/` | TypeScript, Cloudflare Workers, Durable Objects | Signalling, TURN credentials, optional release hosting |

## Features

- End-to-end encryption over DTLS and SRTP, keys verified at pairing, X25519MLKEM768 key exchange
  in the Android app
- H.264 video with hardware encoding (Media Foundation on Windows, VideoToolbox on macOS) and
  bitrate adaptation from transport-wide congestion control feedback
- Host audio as Opus, 48 kHz stereo
- Pointer and touch modes, full keyboard including modifiers and IME text
- Clipboard sync, file transfer in both directions with a remote file browser
- Windows: runs as a service, so the lock screen, the sign-in screen and UAC prompts are
  reachable; single-window mode; resolution switching; input blocking and screen blanking
- Wake-on-LAN through another paired host on the same network
- Services: HTTP and HTTPS services on the host's network, listed per host and opened in the
  Android app through the host (allowlist on the host, nothing exposed to the internet); SSH and
  raw TCP services as a loopback port on the phone
- Persistent terminals on the host (`terminal:claude`, `terminal:` for a shell), shared by all paired
  devices, in the Android app and the web client, with copy, links and full screen; no SSH server
  needed
- Fallback to TURN over TCP and TLS on port 443 where UDP is blocked
- Signed self-update with automatic rollback
- App lock with PIN or biometrics; a paired device can enrol further devices

## Encryption

Host and client encrypt end to end with DTLS and SRTP. The relay and TURN servers never hold a
session key. Between the Android app and a current host:

| | Algorithm |
| --- | --- |
| Handshake | DTLS 1.3 only |
| Key exchange | X25519MLKEM768 only: hybrid of X25519 and ML-KEM-768 (FIPS 203), ephemeral per connection |
| Data channels: input, clipboard, files, services, terminals | `TLS_AES_128_GCM_SHA256` (AES-128-GCM) |
| Video and audio | `SRTP_AEAD_AES_128_GCM` (AES-128-GCM), keys exported from the DTLS handshake |
| DTLS certificates | Self-signed ECDSA P-256; the fingerprints are covered by the signatures below |
| Host and device identity | ECDSA P-256 with SHA-256 over the relay challenge and the offer and answer |
| Pairing | HMAC-SHA-256 with a one-time 128-bit secret from the QR code |
| Passing hosts on to another device | AES-256-GCM, 96-bit random nonce, key from the secret in the QR code |
| Releases | SHA-256 per file, manifest signed with ECDSA P-256 |

- The app asks for the post-quantum exchange in its signed nonce and the host confirms it in the
  signed offer, so the relay cannot strip it. The host then accepts no other version or group.
  With a host that predates it, the app falls back to a classical exchange and shows that in the
  session's details.
- **Web client:** version, key exchange and ciphers depend on the browser. The host accepts DTLS 1.2
  and 1.3, with X25519, X25519MLKEM768, P-256 or P-384. It picks AES-128-GCM for SRTP if the browser
  offers it, and AES-CM with HMAC-SHA1 otherwise.
- The key exchange is post-quantum, the signatures are not. Recorded traffic stays safe from a
  later quantum computer; an attacker who has one at the time of the connection could forge an
  identity.

## Tunnels to internal services

A host keeps an allowlist of services on its network. Paired devices see them under the host
and reach them through it over the same end-to-end encrypted WebRTC path as a session. Nothing
is exposed to the internet, no port is forwarded on the router, and the host only ever connects
to the `host:port` of a listed entry.

| URL | In the app |
| --- | --- |
| `http://host[:port][/path]`, `https://…` | Opens in a built-in browser. Requests to the service go through the host; DNS is resolved on the host, so internal names and split-DNS certificates work |
| `ssh://[user@]host[:22]` | Opens a port on `127.0.0.1` on the phone. "Open SSH client" hands `ssh://[user@]127.0.0.1:port` to an installed SSH app. SFTP and `scp` work over the same port |
| `tcp://host:port` | Same loopback port, for any other TCP protocol (RDP, VNC, a database) |
| `terminal:[command]` | A shell on the host itself, in the app's and the web client's own terminal (xterm.js). No SSH server or key. |

A terminal belongs to its service, not to the device: `karstd` keeps it running when the device
disconnects, and every paired device that opens the service attaches to the same one and gets
the last 192 kB of output replayed. It ends when its program exits, when a device ends it, when
the service is removed, or when `karstd` stops (an update included). `terminal:` starts the
user's shell (`pwsh`/`powershell` on Windows, `$SHELL -l` elsewhere) in their home folder;
`terminal:claude` starts a command instead. The service's "Start in" folder (`--in`, `dir`) sets
where. The shell is run by a helper
(`karstd term`) that owns the pseudo-terminal (ConPTY, or a pty). As a Windows service the
helper is started with the token of the signed-in user, so a terminal needs someone signed in
and never runs as SYSTEM.

A loopback port stays open in the background (foreground service with a notification) until
it is stopped, and keeps the same number per service. It has no authentication of its own: the
service behind it must authenticate, as SSH does.

Services are managed on the host: "Services…" in the tray menu (Windows) or the menu bar
(macOS), `karst services` in a terminal, or the `services` option of the Home Assistant add-on.
A host does not need a screen for this: the Linux build and the Home Assistant add-on serve
services only. Pull down on the app's home list to fetch changes.

Setup is in [6. Services](#6-services-optional), the wire format in [Services](#services).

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
address to the client in a QR code; the client proves knowledge of the secret with an HMAC-SHA-256 and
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
- The Android app prefixes its nonce with `pq.` to require X25519MLKEM768. The host then signs
  `karst1|offer|<nc>|<nh>|<sha256(sdp)>|pq` and restricts DTLS to 1.3 and that group.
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

The releases also carry two installers, `KarstSetup.exe` and `Karst.dmg`. Both set the hosted
relay at getkarst.net on a computer that has no relay yet; `KarstSetup.exe wss://...` names
another one. For your own relay, use the packages above or build the installers yourself
(`tools/package.py --relay`, `host/mac-package.sh --relay`).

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

The web client is a static page in `web/`. There is no build step and no server side: the page
talks to the relay over WebSocket and to the host over WebRTC. It needs HTTPS (or `localhost`)
and the address of your relay.

**On the relay (simplest).** `server/wrangler.jsonc` lists `web/` as static assets, so the
`npx wrangler deploy` of step 1 already serves the client at the relay's address. Nothing else
to do.

**On any other static host.** Write a copy that knows your relay, then upload `dist/web`
(nginx, Caddy, GitHub Pages, ...):

```
python tools/web.py wss://your-relay.example dist/web
```

Without the repository, take `karst-web.zip` from a release and set the relay in `index.html`:

```html
<meta name="karst-relay" content="wss://your-relay.example">
```

Do not put a relay key (`#...`) in that address: every visitor could read it.

**On Cloudflare, under its own name.** An assets-only Worker. Save this as
`server/web.local.jsonc` (`*.local.jsonc` is git-ignored) and deploy it after `tools/web.py`:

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
npx wrangler deploy --config server/web.local.jsonc
```

The API token needs Workers Scripts: Edit, plus Workers Routes: Edit and DNS: Edit on the zone
for a custom domain. Run `tools/web.py` and the deploy again after every change to `web/`.

**Locally, to try it.**

```
cd web
python -m http.server 8377 --bind 127.0.0.1
```

#### Pairing

Open the page and choose **Add computer**. It shows a QR code: scan it with the Android app
(**Add a computer**) on a phone that is already paired, and confirm. The phone passes on its
hosts. Without a phone, paste the code that `karst pair` prints.

**Log out** removes everything from the browser (hosts, settings, device key) and tells each
host that is online to drop the browser from its device list. A host that was offline keeps
the entry until `karst unpair`; without the key it cannot be used.

#### What it can do

Screen, zoom, sound, mouse, touch, keyboard, clipboard, file transfer, terminals, quality,
screen choice, lock, restart, Ctrl+Alt+Del and wake-on-LAN through another paired host.

Not in the web client: web page and port services, single-window mode, passing hosts on to
other devices, and relays with `RELAY_KEY` (a browser cannot set the `Authorization` header on
a WebSocket).

#### Trust

The device key is a non-extractable P-256 key in IndexedDB; clearing site data removes it and
the browser has to be paired again. Whoever serves the page controls the code that uses the
key, so host it yourself.

### 6. Services (optional)

```
karst services add "Home Assistant" http://192.168.1.10:8123
karst services
karst services remove 1
karst services add "NAS shell" ssh://admin@192.168.1.20
karst services add "Remote Desktop" tcp://192.168.1.30:3389
karst services add "Shell" terminal:
karst services add "Claude" terminal:claude --in ~/src/app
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
| `KARST_OPTIONS` | JSON file applied at start: `{"relay": "wss://…#key", "name": "…", "services": [{"name": "…", "url": "…", "dir": "…"}]}`. `dir` is optional: the folder a terminal starts in. `services` replaces the stored list |
| `KARST_PAGE` | `address:port` of the pairing page (QR code, paired devices, services). Off when unset |
| `KARST_PAGE_FROM` | The only source address the page answers |

The pairing page has no authentication of its own; bind it where only the right people reach
it. Without it: `docker exec <container> /usr/local/bin/karst pair`.

Home Assistant app (add-on, `homeassistant/karst`): host network, pairing page through
ingress (bound to `172.30.32.1`, answers `172.30.32.2` only), options `relay`, `name`,
`services`. This repository is also the app repository (`repository.yaml`):

1. Settings > Apps > Install app > menu > Repositories, add
   `https://github.com/cvandend/karst`.
2. Install "Karst", set the relay in the configuration, start it, open the web UI and scan
   the code with the app.

The Supervisor pulls `ghcr.io/cvandend/karst-homeassistant:<version>` (amd64 and aarch64).
The `homeassistant` job of `.github/workflows/build.yml` builds it from the `homeassistant`
target of `linux/Dockerfile` and pushes it for a version tag. `version` in
`homeassistant/karst/config.yaml` follows `host/Cargo.toml`; the job fails when they differ
or `CHANGELOG.md` has no entry. In a fork, change `image` in `config.yaml` and `url` in
`repository.yaml`.

Local copy instead: remove `image` from `config.yaml`, put `karstd` and `karst` in
`homeassistant/karst/bin/<arch>/` and copy the folder to `/addons/karst` on the Home
Assistant machine.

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
| `karst services add NAME URL [--in FOLDER]` | Add a service (`http`, `https`, `ssh`, `tcp`, `terminal`). `--in`: the folder a terminal starts in |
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

macOS has two kinds of release. `macos-arm64` is `karstd` and `karst` alone, for installs made
by `mac-install.sh`, which sign locally. `macos-arm64-app` adds `Info.plist`, `CodeResources`
and `Karst.icns` of one Developer ID signed app, for installs from `Karst.dmg`, which keep that
signature. `host/mac-package.sh OUT --relay wss://...` (on the Mac; needs a "Developer ID
Application" certificate and notary credentials, see the script) writes `OUT/Karst.dmg` and
`OUT/release/`:

```
karst release make out macos-arm64 OUT/release
karst release make out macos-arm64-app OUT/release
```

`python tools/package.py out --relay wss://...` adds the packages for a first install to `out`
(`karst-windows-x64.zip`, `karst-macos-arm64.tar.gz`, `karst-web.zip`), and `KarstSetup.exe`
when `host/target/release/karst-setup.exe` is built: that program with the Windows programs
appended. Run without a package inside, the same program is the uninstaller. With the signed app in
`out` as `karst-android-<version>.apk`, it also writes `karst-android.apk`, so that
`https://github.com/<owner>/<repo>/releases/latest/download/karst-android.apk` always gives the
newest app.

## Continuous integration

`.github/workflows/build.yml` builds the host on Windows and macOS, the Android app and the
relay bundle from a clean checkout, for every `v*` tag and on manual dispatch. The Android
job has no keystore and signs with the runner's debug key.

## Limitations

- Android and web clients only; no iOS app yet
- Services: web pages and loopback ports in the Android app only (the web client has terminals);
  no UDP; a sleeping host is not woken for a service; cookies are per origin, not per host; `ssh://`
  needs an SSH client app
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
