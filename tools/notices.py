#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.md: every crate that is linked into the host programs, with its
licence, and the licence texts that have to travel with the binaries.

Run from the repository root after a change of host/Cargo.lock:  python tools/notices.py
Needs cargo and the crates in ~/.cargo/registry (a build fetches them).
"""
import glob, hashlib, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGETS = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin"]
# Where a crate offers a choice, the first of these that it offers is taken.
PREFER = ["Apache-2.0", "MIT", "BSD-3-Clause", "BSD-2-Clause", "ISC", "Zlib", "0BSD", "Unicode-3.0", "Unlicense", "CC0-1.0", "BSL-1.0"]
# Licences whose one text is the same for every crate and is printed once.
SHARED = {"Apache-2.0"}


def crates():
    found = {}
    for target in TARGETS:
        out = subprocess.run(["cargo", "tree", "--prefix", "none", "-e", "normal", "--target", target, "--format", "{p}|{l}"],
                             cwd=os.path.join(ROOT, "host"), capture_output=True, text=True, check=True).stdout
        for line in out.splitlines():
            m = re.match(r"(\S+) v(\S+)(?: \(.*\))?\|(.*)$", line.strip())
            if m and m.group(1) != "karst":
                # "(*)" marks a crate that cargo has listed before.
                found[(m.group(1), m.group(2))] = m.group(3).replace("(*)", "").strip()
    return found


def choice(expression):
    """The licence taken from an expression such as "MIT OR Apache-2.0"."""
    # Where several licences apply together there is nothing to choose: all of them go in.
    if " AND " in expression:
        return expression
    offered = [p.strip("() ") for p in re.split(r"\s+OR\s+|/", expression)]
    for name in PREFER:
        for o in offered:
            if o == name:
                return name
    return offered[0] if offered else expression


def texts(name, version, licence):
    home = os.path.expanduser("~/.cargo/registry/src")
    dirs = glob.glob(os.path.join(home, "*", f"{name}-{version}"))
    if not dirs:
        return None
    # By name without regard to capitals, so that the list is the same on every system.
    starts = ("license", "licence", "copying", "notice", "unlicense")
    files = sorted(os.path.join(dirs[0], f) for f in os.listdir(dirs[0]) if f.lower().startswith(starts) and os.path.isfile(os.path.join(dirs[0], f)))
    # Of a crate with a choice only the chosen licence's file is wanted, and always a notice.
    words = {"Apache-2.0": "apache", "MIT": "mit", "BSD-3-Clause": "bsd", "BSD-2-Clause": "bsd", "Zlib": "zlib", "Unicode-3.0": "unicode"}
    word = words.get(licence)
    kinds = [w for w in set(words.values()) if any(w in os.path.basename(f).lower() for f in files)]
    picked = []
    for f in files:
        base = os.path.basename(f).lower()
        if " AND " in licence or "notice" in base or len(kinds) < 2 or (word and word in base) or not any(k in base for k in kinds):
            picked.append(f)
    return [(os.path.basename(f), open(f, encoding="utf-8", errors="replace").read().replace("\r\n", "\n").strip()) for f in picked]


def main():
    all_crates = crates()
    rows, bodies, missing = [], {}, []
    for (name, version), expression in sorted(all_crates.items()):
        licence = choice(expression)
        rows.append((name, version, licence))
        found = texts(name, version, licence)
        if found is None:
            missing.append(f"{name} {version}")
            continue
        for file, text in found:
            if licence in SHARED and "notice" not in file.lower():
                continue
            key = hashlib.sha256(re.sub(r"\s+", " ", text).encode()).hexdigest()
            bodies.setdefault(key, (text, []))[1].append(f"{name} {version}")
    if missing:
        sys.exit("not in the cargo registry (build the host first): " + ", ".join(missing))

    hand = open(os.path.join(ROOT, "tools", "notices-head.md"), encoding="utf-8").read().replace("\r\n", "\n").rstrip()
    out = [hand, "", "## Rust crates in the host programs", "",
           "Linked into `karstd`, `karst`, `karst-tray` and `karst-support` on Windows and macOS. Where a",
           "crate offers a choice of licences, the one listed is the one Karst uses it under.", "",
           "| Crate | Version | Licence |", "| --- | --- | --- |"]
    out += [f"| {n} | {v} | {l} |" for n, v, l in rows]
    out += ["", "### Apache License 2.0", "", "The text is in [LICENSE](LICENSE); it applies to every crate listed with Apache-2.0.", "",
            "### Other licence texts and notices", ""]
    for text, users in sorted(bodies.values(), key=lambda b: b[1][0]):
        out += ["Applies to: " + ", ".join(users), "", "```", text.replace("```", "'''"), "```", ""]
    path = os.path.join(ROOT, "THIRD-PARTY-NOTICES.md")
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out).rstrip() + "\n")
    print(f"{len(rows)} crates, {len(bodies)} texts, {os.path.getsize(path) // 1000} kB")
    counts = {}
    for _, _, l in rows:
        counts[l] = counts.get(l, 0) + 1
    print(counts)


main()
