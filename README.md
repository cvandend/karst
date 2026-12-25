<p align="center">
  <img src="assets/icon/source/karst.svg" width="128" height="128" alt="The Karst logo">
</p>

# Karst

Karst lets you use your own computer from your phone or tablet: you see its screen, move the
mouse with your finger, type, and send files both ways. It is built for one person and their own
devices. There is no account and no company in the middle.

It has four parts:

- **karstd** runs on the computer (Windows or macOS) and shows its screen to your phone.
- **karst** is the command line that goes with it.
- **The Android app** is what you hold in your hand.
- **Karst Relay** is a small program on Cloudflare Workers. It introduces your phone and your
  computer to each other. Your screen and your typing never pass through it.

Everyone runs their own relay. It takes about five minutes and, for one person, fits in
Cloudflare's free plan.

## How it stays private

- Pairing happens with a QR code that your computer shows. From then on, the phone and the
  computer check each other's keys at every connection.
- The session itself is encrypted between phone and computer (WebRTC). The relay only passes
  the first few messages and cannot read or change them.
- Updates are signed. A computer only installs a release signed with the release key it was
  built with.

## How a connection is made

The relay only helps the two sides find each other. Once they have, the session runs between
phone and computer and the relay is out of the picture.

```
    Phone                        Karst Relay                      Computer
  (Karst app)                (Cloudflare Worker)                  (karstd)
      |                              |                                |
      |                              |<==== 1. waits here, proves ====|
      |                              |         its key to the relay   |
      |                              |                                |
      |--- 2. "hello", signed ------>|------------------------------->|
      |       with the phone's key   |      checks: is this phone     |
      |                              |      paired with me?           |
      |                              |                                |
      |                              |<--- 3. asks for STUN/TURN -----|
      |                              |---- servers and credentials -->|
      |                              |                                |
      |<-----------------------------|<--- 4. offer, signed with -----|
      |   checks the computer's key  |        the computer's key      |
      |                              |                                |
      |--- 5. answer, signed ------->|------------------------------->|
      |                              |                                |
      |                                                               |
      |<======= 6. both try every route to each other (ICE) =========>|
      |                                                               |
      |        same network:   phone <-------------------> computer   |
      |        through routers: phone <--- hole punch ---> computer   |
      |        nothing else works: phone <--> TURN <-----> computer   |
      |                                                               |
      |<=============== 7. encrypted tunnel (DTLS) ==================>|
      |                                                               |
      |     screen (H.264 video)                       <-----------   |
      |     mouse, keyboard, clipboard                 ----------->   |
      |     files                                      <---------->   |
      |                                                               |
      |--- 8. closes its relay connection                             |
```

A few things worth knowing about this:

- The offer and the answer in steps 4 and 5 carry the fingerprints of the keys that encrypt
  the tunnel, and both are signed with the keys that were exchanged at pairing. So even a
  relay that lies cannot put itself in the middle.
- A TURN server in step 6 only carries packets that are already encrypted.
- When a computer is asleep, the app asks another of your computers on the same network to
  wake it (Wake-on-LAN) and then starts again at step 2.

## Set it up

### 1. Deploy your relay

You need a Cloudflare account and Node.js.

```
cd server
npx wrangler deploy
```

Wrangler prints the address of your relay, something like
`https://karst-relay.your-name.workers.dev`. Keep it for step 3.

Phones on mobile networks often need a helper to get through (TURN). To switch it on, create a
TURN key under **Realtime** in the Cloudflare dashboard and give it to the relay:

```
npx wrangler secret put TURN_KEY_ID
npx wrangler secret put TURN_KEY_TOKEN
```

Without it, Karst still works on most home and office networks.

### 2. Build Karst for your computer

You need [Rust](https://rustup.rs).

```
cd host
cargo build --release
```

### 3. Install it and tell it where your relay is

On Windows, in PowerShell:

```
.\install-service.ps1 wss://karst-relay.your-name.workers.dev
```

On a Mac:

```
bash mac-install.sh wss://karst-relay.your-name.workers.dev
```

macOS will ask you to allow Karst under **Screen & System Audio Recording** and
**Accessibility** in System Settings.

You can change the relay later with `karst relay ADDRESS`.

### 4. Pair your phone

Build the app in `android` with Android Studio, or install a ready-made APK. Then click the
Karst icon next to the clock (Windows) or in the menu bar (Mac), choose **Pair a new phone**,
and scan the code with the app. The code tells the app where your relay is, so there is
nothing to type.

## Updates

A computer looks for a new release every six hours and installs it when no phone is connected.
If the new version does not come online, the old one is put back. You can also ask at any time
with **Check for updates** in the Karst menu, or with `karst update`.

Karst looks in two places and takes the newer release:

- the [releases of this project](https://github.com/cvandend/karst/releases) on GitHub
- your own relay, if you publish your own builds there

Wherever a release comes from, it is only installed when it carries the signature of the
release key that your Karst was built with. So a ready-made Karst updates itself from this
project, and a Karst you built with your own key only takes your own releases.

### Publishing your own builds

Make a release key once:

```
karst release keygen
```

Put its public half in `host/release-key.pub` and in `RELEASE_PUB` in `server/wrangler.jsonc`,
build again and deploy the relay again. Keep the private key somewhere safe and never in the
repository. Then, for every release:

```
karst release make out
karst release publish --from out
```

The first command writes the signed list and the programs into the folder `out`. The second
puts them on your relay. If you would rather use the releases of your own fork on GitHub, add
the files in `out` to a release with the tag `v` plus the version (for example `v0.5.1`), and
build Karst with `KARST_RELEASES` set to the address of your releases page.

## Folders

| Folder | What is in it |
| --- | --- |
| `host` | karstd, karst and the Windows tray icon (Rust, with Objective-C for macOS) |
| `android` | the Android app (Kotlin, Jetpack Compose) |
| `server` | Karst Relay (TypeScript, Cloudflare Workers) |
| `assets` | the icon |

## Licence

Karst is licensed under the [Apache License 2.0](LICENSE).
