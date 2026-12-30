#!/usr/bin/env python3
"""Writes a copy of the web client that knows its relay, ready for any static host (HTTPS).

    python tools/web.py RELAY [FOLDER] [--account URL] [--site URL]

RELAY is the relay's address (wss://relay.example, or its https:// form). FOLDER is where
the copy goes; dist/web when left out. --account is the account site of a hosted relay (an
icon on the home screen leads there), --site the page the logo leads to. The only changes
are the karst-relay, karst-account and karst-site lines of index.html.
"""
import os, re, shutil, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LINE = re.compile(r'(<meta name="karst-relay" content=")[^"]*(">)')


def tidy(relay):
    relay = relay.strip().rstrip("/")
    for web, socket in (("https://", "wss://"), ("http://", "ws://")):
        if relay.startswith(web):
            relay = socket + relay[len(web):]
    if "://" not in relay:
        relay = "wss://" + relay
    # A relay key has no place in a page that anyone can read.
    if not re.fullmatch(r"wss?://[A-Za-z0-9.\-:\[\]/_~%]+", relay):
        sys.exit("not a relay address: " + relay)
    return relay


def link(url):
    url = url.strip().rstrip("/")
    if url and not re.fullmatch(r"https://[A-Za-z0-9.\-:]+", url):
        sys.exit("not an https address: " + url)
    return url


def main(relay, out, account="", site=""):
    relay = tidy(relay)
    source = os.path.join(ROOT, "web")
    os.makedirs(out, exist_ok=True)
    for name in sorted(os.listdir(source)):
        shutil.copyfile(os.path.join(source, name), os.path.join(out, name))
    page = os.path.join(out, "index.html")
    with open(page, encoding="utf-8") as f:
        text = f.read()
    text, count = LINE.subn(lambda m: m.group(1) + relay + m.group(2), text)
    if count != 1:
        sys.exit("index.html has no karst-relay line")
    for name, value in (("karst-account", link(account)), ("karst-site", link(site))):
        text, count = re.subn(r'(<meta name="%s" content=")[^"]*(">)' % name, lambda m: m.group(1) + value + m.group(2), text)
        if count != 1:
            sys.exit("index.html has no %s line" % name)
    with open(page, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    print(f"{out}: {len(os.listdir(out))} files, relay {relay}")


args, named = [], {"--account": "", "--site": ""}
rest = sys.argv[1:]
while rest:
    arg = rest.pop(0)
    if arg in named:
        if not rest:
            sys.exit(__doc__)
        named[arg] = rest.pop(0)
    else:
        args.append(arg)
if not 1 <= len(args) <= 2:
    sys.exit(__doc__)
main(args[0], args[1] if len(args) > 1 else os.path.join(ROOT, "dist", "web"), named["--account"], named["--site"])
