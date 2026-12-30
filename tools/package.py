#!/usr/bin/env python3
"""Makes the packages for a first install from a folder written by `karst release make`:
karst-windows-x64.zip and karst-macos-arm64.tar.gz, with the same programs an installed Karst
fetches when it updates itself, karst-web.zip, the web client for any static host, and
karst-android.apk, a copy of the karst-android-VERSION.apk in the folder under a fixed name.

    python tools/package.py RELEASE_FOLDER
"""
import io, os, sys, tarfile, zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXTRA = ["LICENSE", "THIRD-PARTY-NOTICES.md"]


def read(path):
    with open(path, "rb") as f:
        return f.read()


def main(folder):
    made = []
    windows = [n for n in sorted(os.listdir(folder)) if n.startswith("windows-x64-") and n.endswith(".exe")]
    if windows:
        path = os.path.join(folder, "karst-windows-x64.zip")
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            for n in windows:
                z.writestr("karst/" + n[len("windows-x64-"):], read(os.path.join(folder, n)))
            z.writestr("karst/install-service.ps1", read(os.path.join(ROOT, "host", "install-service.ps1")))
            for n in EXTRA:
                z.writestr("karst/" + n, read(os.path.join(ROOT, n)))
        made.append(path)
    mac = [n for n in sorted(os.listdir(folder)) if n.startswith("macos-arm64-")]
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


main(sys.argv[1] if len(sys.argv) > 1 else sys.exit(__doc__))
