// The terminal that the Android app and the web client share: xterm.js for the screen, and a
// row of keys a phone's keyboard does not have.
//
//   KarstTerm(root, { send(bytes), size(cols, rows), paste(), copy(text), open(address) })
//
// send gets what is typed as a Uint8Array, size is called whenever the screen's size in
// characters changes, paste (optional) answers with the clipboard's text, copy (optional)
// puts text on it. What comes back
// has write(bytes), reset(), focus() and the size as it is now.
function KarstTerm(root, io) {
  const box = document.createElement("div");
  box.className = "kterm";
  const screen = Object.assign(document.createElement("div"), { className: "kterm-screen" });
  const keys = Object.assign(document.createElement("div"), { className: "kterm-keys" });
  box.append(screen, keys);
  root.append(box);

  const small = Math.min(window.innerWidth, window.innerHeight) < 600;
  // The size of the letters is the person's own choice, made with two fingers, and it is kept.
  const FONT = "karst.term.font";
  const kept = (() => { try { return Number(localStorage.getItem(FONT)); } catch { return 0; } })();
  const term = new Terminal({
    fontFamily: 'ui-monospace, "Cascadia Mono", "Roboto Mono", Menlo, Consolas, monospace',
    fontSize: kept >= 6 && kept <= 28 ? kept : small ? 12 : 14,
    cursorBlink: true,
    scrollback: 5000,
    allowProposedApi: true,
    macOptionIsMeta: true,
    theme: { background: "#0e1115", foreground: "#e8e6e1", cursor: "#d98a5f", cursorAccent: "#0e1115", selectionBackground: "#3a4552" },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(screen);

  const encoder = new TextEncoder();
  const send = (text) => text && io.send(encoder.encode(text));

  // Ctrl is pressed first and holds for the next key, as on a phone's keyboard.
  let ctrl = false;
  let ctrlKey = null;
  const hold = (on) => {
    ctrl = on;
    ctrlKey?.classList.toggle("held", on);
  };
  term.onData((data) => {
    if (ctrl && data.length === 1) {
      hold(false);
      const code = data.toUpperCase().charCodeAt(0);
      if (code === 32) return send("\x00");
      if (code >= 63 && code <= 95) return send(String.fromCharCode(code === 63 ? 127 : code - 64));
    }
    send(data);
  });
  term.onBinary((data) => io.send(Uint8Array.from(data, (c) => c.charCodeAt(0))));

  const arrow = (letter) => () => send((term.modes.applicationCursorKeysMode ? "\x1bO" : "\x1b[") + letter);
  const row = [
    ["Esc", () => send("\x1b")],
    ["Tab", () => send("\t")],
    ["⇧Tab", () => send("\x1b[Z")],
    ["Ctrl", null],
    ["←", arrow("D")],
    ["↓", arrow("B")],
    ["↑", arrow("A")],
    ["→", arrow("C")],
  ];
  if (io.paste) row.push(["Paste", async () => {
    const text = await io.paste();
    if (text) term.paste(text);
  }]);
  // Copy shows only while something is picked, in front of the other keys.
  const copyKey = Object.assign(document.createElement("button"), { type: "button", textContent: "Copy", className: "copy", hidden: true });
  if (io.copy) {
    copyKey.addEventListener("pointerdown", (e) => e.preventDefault());
    copyKey.addEventListener("mousedown", (e) => e.preventDefault());
    copyKey.onclick = () => {
      const text = term.getSelection();
      if (text) { io.copy(text); note("Copied"); }
      mine = null;
      term.clearSelection();
    };
    keys.append(copyKey);
    term.onSelectionChange(() => {
      // A program that draws the whole screen makes the terminal let go of what was picked,
      // right away. What a finger picked stays until it is copied or the screen is touched.
      if (!term.hasSelection() && mine && !keeping) {
        keeping = true;
        try { pick(mine.from, mine.to); } finally { keeping = false; }
      }
      copyKey.hidden = !term.hasSelection();
      if (!copyKey.hidden) keys.scrollLeft = 0;
    });
  }
  // A word that shows for a moment, over the screen.
  const chip = Object.assign(document.createElement("div"), { className: "kterm-note", hidden: true });
  box.append(chip);
  let chipOff = 0;
  const note = (text) => {
    chip.textContent = text;
    chip.hidden = false;
    clearTimeout(chipOff);
    chipOff = setTimeout(() => { chip.hidden = true; }, 1400);
  };
  // A program may put text on the clipboard itself ("c to copy"). It may not read it.
  if (io.copy) term.parser.registerOscHandler(52, (data) => {
    const coded = data.slice(data.indexOf(";") + 1);
    if (coded === "?" || coded.length > 400000) return true;
    try {
      const text = new TextDecoder().decode(Uint8Array.from(atob(coded), (c) => c.charCodeAt(0)));
      if (text) { io.copy(text); note("Copied"); }
    } catch {}
    return true;
  });
  // A tapped web address offers these two keys, in front of the others.
  let link = "";
  const linkKeys = [
    ["Open link", () => io.open?.(link)],
    ["Copy link", () => { io.copy?.(link); note("Copied"); }],
  ].filter(([label]) => (label === "Open link" ? io.open : io.copy)).map(([label, act]) => {
    const key = Object.assign(document.createElement("button"), { type: "button", textContent: label, className: "copy", hidden: true });
    key.addEventListener("pointerdown", (e) => e.preventDefault());
    key.addEventListener("mousedown", (e) => e.preventDefault());
    key.onclick = () => { act(); offer(""); };
    keys.append(key);
    return key;
  });
  const offer = (address) => {
    link = address;
    for (const key of linkKeys) key.hidden = !address;
    if (address) keys.scrollLeft = 0;
  };
  for (const [label, act] of row) {
    const key = Object.assign(document.createElement("button"), { type: "button", textContent: label });
    // The keyboard stays up: a key of this row never takes the terminal's place.
    key.addEventListener("pointerdown", (e) => e.preventDefault());
    key.addEventListener("mousedown", (e) => e.preventDefault());
    if (act) key.onclick = () => { act(); term.focus(); };
    else {
      ctrlKey = key;
      key.onclick = () => { hold(!ctrl); term.focus(); };
    }
    keys.append(key);
  }

  // A finger scrolls what was written, by as much as it moves, and it coasts when let go.
  // (xterm itself moves about a line per stroke.) A program that fills the whole screen
  // has nothing above it: there the finger presses the arrow keys instead.
  const line = () => Math.max(8, (screen.querySelector(".xterm-rows")?.offsetHeight || 0) / term.rows || 16);
  // Two fingers make the letters smaller or larger: smaller letters are more columns.
  let touchY = null, carry = 0, speed = 0, last = 0, coast = 0, pinch = null;
  const apart = (e) => Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY);
  const scrollBy = (px) => {
    carry += px;
    const lines = Math.trunc(carry / line());
    if (!lines) return;
    carry -= lines * line();
    if (term.buffer.active.type === "alternate") {
      const key = arrow(lines < 0 ? "A" : "B");
      for (let i = 0; i < Math.min(Math.abs(lines), 20); i++) key();
    } else term.scrollLines(lines);
  };
  // Copying: a finger held still picks the word under it, and dragging on from there picks
  // everything up to where it goes. Any other touch lets go of what was picked.
  let press = 0, picked = null, downX = 0, downY = 0, touched = 0, strayed = false;
  const cellAt = (x, y) => {
    const box = screen.querySelector(".xterm-rows")?.getBoundingClientRect();
    if (!box || !box.width || !box.height) return null;
    const within = (n, most) => Math.min(most, Math.max(0, Math.floor(n)));
    return {
      col: within((x - box.left) / (box.width / term.cols), term.cols - 1),
      row: within((y - box.top) / (box.height / term.rows), term.rows - 1) + term.buffer.active.viewportY,
    };
  };
  // The web address at a place on the screen: one the program marked as a link, or one
  // written out, also when it runs over several lines.
  const linkAt = (x, y) => {
    const at = cellAt(x, y);
    if (!at) return "";
    const web = (text) => (/^https?:\/\/\S+$/i.test(text || "") ? text : "");
    try {
      const id = term._core.buffer.lines.get(at.row)?._extendedAttrs?.[at.col]?.urlId;
      const marked = web(id ? term._core._oscLinkService.getLinkData(id)?.uri : "");
      if (marked) return marked;
    } catch {}
    const buffer = term.buffer.active;
    let first = at.row;
    while (first > 0 && buffer.getLine(first)?.isWrapped) first--;
    let text = "", offset = 0;
    for (let r = first; r < buffer.length; r++) {
      const one = buffer.getLine(r);
      if (!one || (r > first && !one.isWrapped)) break;
      if (r === at.row) offset = text.length + at.col;
      text += one.translateToString(false);
    }
    for (const m of text.matchAll(/https?:\/\/[^\s"'<>`]+/gi)) {
      const found = m[0].replace(/[.,;:!?)\]]+$/, "");
      if (offset >= m.index && offset < m.index + found.length) return found;
    }
    return "";
  };
  const before = (a, b) => a.row < b.row || (a.row === b.row && a.col <= b.col);
  let mine = null, keeping = false;
  const pick = (from, to) => {
    mine = { from, to };
    term.select(from.col, from.row, (to.row - from.row) * term.cols + to.col - from.col + 1);
  };
  const pickWord = (x, y) => {
    const at = cellAt(x, y);
    if (!at) return;
    const text = term.buffer.active.getLine(at.row)?.translateToString(false) || "";
    let [first, lastCol] = [at.col, at.col];
    if (/\S/.test(text[at.col] || " ")) {
      while (first > 0 && /\S/.test(text[first - 1])) first--;
      while (lastCol < term.cols - 1 && /\S/.test(text[lastCol + 1] || " ")) lastCol++;
    }
    picked = { first: { col: first, row: at.row }, last: { col: lastCol, row: at.row } };
    pick(picked.first, picked.last);
    try { navigator.vibrate?.(15); } catch {}
  };
  const pickTo = (x, y) => {
    const at = cellAt(x, y);
    if (!at) return;
    if (before(at, picked.first)) pick(at, picked.last);
    else if (before(picked.last, at)) pick(picked.first, at);
    else pick(picked.first, picked.last);
    // At the edge the page moves on under the finger.
    const box = screen.getBoundingClientRect();
    if (y < box.top + 24) term.scrollLines(-1);
    else if (y > box.bottom - 24) term.scrollLines(1);
  };
  // A long touch is no call for the browser's own menu, nor for xterm's answer to that menu,
  // which puts the typing box under the finger and brings up the keyboard.
  screen.addEventListener("contextmenu", (e) => {
    if (performance.now() - touched > 1500) return;
    e.preventDefault();
    e.stopPropagation();
  }, { capture: true });

  // The piece of text under the finger is drawn anew as soon as the page moves, and a touch
  // goes on reporting to the piece it began on, which is then no longer in the page. So the
  // finger is followed on that piece itself, not on the screen around it.
  const move = (e) => {
    e.stopPropagation();
    if (e.cancelable) e.preventDefault();
    if (pinch && e.touches.length === 2) {
      const size = Math.round(Math.min(28, Math.max(6, pinch.size * apart(e) / Math.max(1, pinch.apart))));
      if (size !== term.options.fontSize) {
        term.options.fontSize = size;
        try { localStorage.setItem(FONT, String(size)); } catch {}
        refit();
      }
      return;
    }
    if (touchY === null || e.touches.length !== 1) return;
    if (picked) return pickTo(e.touches[0].clientX, e.touches[0].clientY);
    if (Math.hypot(e.touches[0].clientX - downX, e.touches[0].clientY - downY) > 8) { clearTimeout(press); strayed = true; }
    const y = e.touches[0].clientY;
    const moved = touchY - y;
    const time = Math.max(1, e.timeStamp - last);
    touchY = y;
    last = e.timeStamp;
    speed = 0.7 * (moved / time) + 0.3 * speed;
    scrollBy(moved);
  };
  const letGo = (e) => {
    if (e.touches.length) return;
    for (const piece of followed) {
      piece.removeEventListener("touchmove", move);
      piece.removeEventListener("touchend", letGo);
      piece.removeEventListener("touchcancel", letGo);
    }
    followed.clear();
    pinch = null;
    clearTimeout(press);
    if (picked) {
      // No tap follows: it would let go of what was just picked.
      if (e.cancelable) e.preventDefault();
      picked = null;
      touchY = null;
      return;
    }
    // A short tap on a web address offers to open or copy it, and goes no further.
    const found = !strayed && performance.now() - touched < 400 ? linkAt(downX, downY) : "";
    if (found && linkKeys.length) {
      if (e.cancelable) e.preventDefault();
      offer(found);
      touchY = null;
      return;
    }
    if (touchY === null) return;
    touchY = null;
    // A finger that rested before it left does not throw the page.
    if (e.timeStamp - last > 80 || Math.abs(speed) < 0.25 || term.buffer.active.type === "alternate") return;
    let then = performance.now();
    const step = (now) => {
      const time = Math.min(50, now - then);
      then = now;
      scrollBy(speed * time);
      speed *= Math.pow(0.996, time);
      if (Math.abs(speed) > 0.03) coast = requestAnimationFrame(step);
    };
    coast = requestAnimationFrame(step);
  };
  const followed = new Set();
  screen.addEventListener("touchstart", (e) => {
    cancelAnimationFrame(coast);
    touchY = e.touches.length === 1 ? e.touches[0].clientY : null;
    pinch = e.touches.length === 2 ? { apart: apart(e), size: term.options.fontSize } : null;
    carry = speed = 0;
    last = e.timeStamp;
    touched = performance.now();
    clearTimeout(press);
    picked = null;
    if (mine) { mine = null; term.clearSelection(); }
    strayed = e.touches.length !== 1;
    offer("");
    [downX, downY] = [e.touches[0].clientX, e.touches[0].clientY];
    if (io.copy && e.touches.length === 1) press = setTimeout(() => pickWord(downX, downY), 400);
    const piece = e.target;
    if (followed.has(piece)) return;
    followed.add(piece);
    piece.addEventListener("touchmove", move, { passive: false });
    piece.addEventListener("touchend", letGo, { passive: false });
    piece.addEventListener("touchcancel", letGo, { passive: false });
  }, { capture: true, passive: true });

  term.onResize(({ cols, rows }) => io.size(cols, rows));
  const refit = () => {
    if (!screen.clientWidth || !screen.clientHeight) return;
    try { fit.fit(); } catch {}
  };
  new ResizeObserver(refit).observe(screen);
  window.addEventListener("resize", refit);
  refit();
  // A letter may only have its size once the font is there and the first picture is drawn:
  // until then nothing fits, and the box itself does not change to say so.
  for (const ms of [0, 60, 250, 700, 1500, 3000]) setTimeout(refit, ms);
  document.fonts?.ready?.then(refit);

  return {
    get cols() { return term.cols; },
    get rows() { return term.rows; },
    write: (bytes) => term.write(bytes),
    reset: () => term.reset(),
    // A Windows console draws its whole screen again whenever the size changes. The terminal
    // must then leave its history where it is, or that drawing lands on top of it.
    windows: (on) => { term.options.windowsPty = on ? { backend: "conpty", buildNumber: 22621 } : {}; },
    focus: () => term.focus(),
    say: (text) => term.write(`\r\n\x1b[2m${text}\x1b[0m\r\n`),
    close: () => { term.dispose(); box.remove(); },
  };
}
