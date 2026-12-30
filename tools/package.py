#!/usr/bin/env python3
"""Makes the packages for a first install from a folder written by `karst release make`:
karst-windows-x64.zip and karst-macos-arm64.tar.gz, with the same programs an installed Karst
fetches when it updates itself, karst-web.zip, the web client for any static host, and
karst-android.apk, a copy of the karst-android-VERSION.apk in the folder under a fixed name.

With host/target/release/karst-setup.exe built, also KarstSetup.exe: that program with the
Windows programs packed behind it (see host/src/bin/karst-setup/imp.rs). --relay names the
relay a new install uses; without it the person gives one: KarstSetup.exe wss://…

    python tools/package.py RELEASE_FOLDER [--relay wss://relay.example]
"""
import hashlib, io, json, os, struct, sys, tarfile, zipfile, zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXTRA = ["LICENSE", "THIRD-PARTY-NOTICES.md"]


def read(path):
    with open(path, "rb") as f:
        return f.read()


def program_end(exe):
    """Where the program ends in its file: the end of its last section."""
    pe = struct.unpack_from("<I", exe, 0x3C)[0]
    assert exe[pe:pe + 4] == b"PE\0\0"
    sections, optional = struct.unpack_from("<H", exe, pe + 6)[0], struct.unpack_from("<H", exe, pe + 20)[0]
    table = pe + 24 + optional
    return max(sum(struct.unpack_from("<II", exe, table + 40 * i + 16)) for i in range(sections))


def setup(folder, windows, relay):
    stub = os.path.join(ROOT, "host", "target", "release", "karst-setup.exe")
    manifest = os.path.join(folder, "karst-windows-x64.json")
    if not os.path.exists(stub) or not os.path.exists(manifest):
        return None
    exe = read(stub)
    if len(exe) != program_end(exe):
        sys.exit("karst-setup.exe has something behind its program already")
    version = json.loads(json.loads(read(manifest))["m"])["v"]
    files, packed = [], []
    for n in windows:
        data = read(os.path.join(folder, n))
        packed.append(zlib.compress(data, 9))
        files.append({"name": n[len("windows-x64-"):], "packed": len(packed[-1]), "sha256": hashlib.sha256(data).hexdigest()})
    index = json.dumps({"version": version, "relay": relay, "files": files}).encode()
    path = os.path.join(folder, "KarstSetup.exe")
    with open(path, "wb") as f:
        f.write(exe + b"KARSTPK1" + struct.pack("<I", len(index)) + index + b"".join(packed))
    return path


def main(folder, relay=""):
    made = []
    windows = [n for n in sorted(os.listdir(folder)) if n.startswith("windows-x64-") and n.endswith(".exe")]
    if windows and (path := setup(folder, windows, relay)):
        made.append(path)
    if windows:
        path = os.path.join(folder, "karst-windows-x64.zip")
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            for n in windows:
                z.writestr("karst/" + n[len("windows-x64-"):], read(os.path.join(folder, n)))
            z.writestr("karst/install-service.ps1", read(os.path.join(ROOT, "host", "install-service.ps1")))
            for n in EXTRA:
                z.writestr("karst/" + n, read(os.path.join(ROOT, n)))
        made.append(path)
    # The programs alone: mac-install.sh signs them on the Mac. The signed app's files
    # (macos-arm64-app-…) belong to Karst.dmg.
    mac = [n for n in sorted(os.listdir(folder)) if n.startswith("macos-arm64-") and not n.startswith("macos-arm64-app-")]
    if mac:
        path = os.path.join(folder, "karst-macos-arm64.tar.gz")
        with tarfile.open(path, "w:gz") as t:
            def add(name, data, mode):
                info = tarfile.TarInfo("karst/" + name)
                info.size, info.mode, info.mtime = len(data), mode, int(os.path.getmtime(folder))
                t.addfile(info, io.BytesIO(data))
            for n in mac:
                add(n[len("macos-arm64-"):], read(os.path.join(folder, n)), 0o755)
            for n in ["mac-install.sh", "mac-install-login.sh"]:
                add(n, read(os.path.join(ROOT, "host", n)), 0o755)
            add("Karst.icns", read(os.path.join(ROOT, "host", "mac", "Karst.icns")), 0o644)
            for n in EXTRA:
                add(n, read(os.path.join(ROOT, n)), 0o644)
        made.append(path)
    # The app under a name without a version, so that one address always gives the newest:
    # https://github.com/OWNER/REPO/releases/latest/download/karst-android.apk
    apks = [n for n in sorted(os.listdir(folder)) if n.startswith("karst-android-") and n.endswith(".apk")]
    if apks:
        path = os.path.join(folder, "karst-android.apk")
        with open(path, "wb") as f:
            f.write(read(os.path.join(folder, apks[-1])))
        made.append(path)
    # The web client as it is in the repository: whoever hosts it names their relay in index.html.
    web = os.path.join(ROOT, "web")
    if made and os.path.isdir(web):
        path = os.path.join(folder, "karst-web.zip")
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            for n in sorted(os.listdir(web)):
                z.writestr("karst-web/" + n, read(os.path.join(web, n)))
            z.writestr("karst-web/LICENSE", read(os.path.join(ROOT, "LICENSE")))
        made.append(path)
    for p in made:
        print(f"{os.path.basename(p)}: {os.path.getsize(p) // 1000} kB")
    if not made:
        sys.exit("no programs found in " + folder)


args = sys.argv[1:]
relay = args.pop(args.index("--relay") + 1) if "--relay" in args[:-1] else ""
args = [a for a in args if a != "--relay"]
main(args[0] if args else sys.exit(__doc__), relay)
