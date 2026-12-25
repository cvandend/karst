//! Files between the phone and this computer, over a data channel of their own.
//!
//! Text messages are requests and answers, binary messages are file data: four bytes that say
//! which transfer, then the bytes. Everything on disk is done with the rights of whoever is
//! signed in, never with those of the service, and nothing at all while the computer is locked:
//! a paired phone must not get past the sign-in screen this way.

use bytes::{BufMut, BytesMut};
use karst::log;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use crate::files_os::{drives, hidden, is_link, AsUser};

/// The most file data in one message; the phone's side takes no more than 16 KB at a time.
const CHUNK: usize = 16_000;
/// A listing is cut into messages of about this size.
const PAGE: usize = 12_000;
const MOST_LISTED: usize = 5_000;
const MOST_FOUND: usize = 300;
const SEARCH_TIME: Duration = Duration::from_secs(8);

type Code = &'static str;
type Channel = Arc<dyn DataChannel>;

fn code(e: &std::io::Error) -> Code {
    match e.kind() {
        std::io::ErrorKind::NotFound => "gone",
        std::io::ErrorKind::PermissionDenied => "denied",
        _ => match e.raw_os_error() {
            Some(3) | Some(53) | Some(67) => "gone",
            Some(39) | Some(112) => "full",
            _ => "failed",
        },
    }
}

struct Item {
    n: String,
    p: Option<String>,
    d: bool,
    s: u64,
    m: i64,
}

impl Item {
    fn of(name: String, path: Option<&Path>, meta: &fs::Metadata) -> Item {
        let m = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        Item { n: name, p: path.map(text), d: meta.is_dir(), s: if meta.is_dir() { 0 } else { meta.len() }, m }
    }

    fn json(&self) -> Value {
        let mut v = json!({ "n": self.n, "s": self.s, "m": self.m });
        if let Some(p) = &self.p {
            v["p"] = json!(p);
        }
        if self.d {
            v["d"] = json!(true);
        }
        v
    }
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

struct Listing {
    name: String,
    up: Option<String>,
    items: Vec<Item>,
    cut: bool,
}

/// The places somebody looks first, then the drives.
fn start(user: &AsUser) -> Listing {
    let mut items = Vec::new();
    for path in user.places() {
        let Ok(meta) = fs::metadata(&path) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| text(&path));
        items.push(Item::of(name, Some(&path), &meta));
    }
    for (n, root) in drives() {
        items.push(Item { n, p: Some(root), d: true, s: 0, m: 0 });
    }
    Listing { name: String::new(), up: None, items, cut: false }
}

fn title(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| text(dir).trim_end_matches(['\\', '/']).to_string())
}

fn folder(dir: &Path) -> Result<Listing, Code> {
    if !dir.is_absolute() {
        return Err("gone");
    }
    let mut items = Vec::new();
    let mut cut = false;
    for entry in fs::read_dir(dir).map_err(|e| code(&e))?.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if hidden(&meta, &entry.file_name()) {
            continue;
        }
        if items.len() == MOST_LISTED {
            cut = true;
            break;
        }
        // The phone puts folder and name together the Windows way; elsewhere it gets the whole path.
        let whole = entry.path();
        items.push(Item::of(entry.file_name().to_string_lossy().into_owned(), if cfg!(windows) { None } else { Some(&whole) }, &meta));
    }
    Ok(Listing { name: title(dir), up: Some(dir.parent().map(text).unwrap_or_default()), items, cut })
}

/// Looks through a folder and everything below it for names that contain the text.
fn search(user: &AsUser, p: &str, q: &str) -> Result<Listing, Code> {
    let q = q.to_lowercase();
    let mut todo: VecDeque<PathBuf> = VecDeque::new();
    let (name, up) = if p.is_empty() {
        todo.extend(user.places());
        (String::new(), None)
    } else {
        let dir = PathBuf::from(p);
        if !dir.is_absolute() {
            return Err("gone");
        }
        fs::read_dir(&dir).map_err(|e| code(&e))?;
        let out = (title(&dir), Some(dir.parent().map(text).unwrap_or_default()));
        todo.push_back(dir);
        out
    };
    let until = Instant::now() + SEARCH_TIME;
    let mut items = Vec::new();
    let mut cut = false;
    'all: while let Some(dir) = todo.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if items.len() == MOST_FOUND || Instant::now() > until {
                cut = true;
                break 'all;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if hidden(&meta, &entry.file_name()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if name.to_lowercase().contains(&q) {
                items.push(Item::of(name, Some(&path), &meta));
            }
            // A link to a folder is not followed: it may lead back to where the search came from.
            if meta.is_dir() && !is_link(&meta) {
                todo.push_back(path);
            }
        }
    }
    Ok(Listing { name, up, items, cut })
}

/// One listing as the messages that carry it.
fn list(id: u64, p: &str, q: Option<&str>) -> Vec<String> {
    // For trying out what the phone shows while a Mac asks its question about a folder.
    if let Some(s) = std::env::var("KARST_TEST_SLOW_FILES").ok().and_then(|s| s.parse().ok()) {
        std::thread::sleep(Duration::from_secs(s));
    }
    let found = AsUser::new().and_then(|user| match q {
        Some(q) if !q.trim().is_empty() => search(&user, p, q.trim()),
        _ if p.is_empty() => Ok(start(&user)),
        _ => folder(Path::new(p)),
    });
    let listing = match found {
        Ok(l) => l,
        Err(c) => return vec![json!({ "t": "err", "id": id, "code": c }).to_string()],
    };
    let mut pages: Vec<Vec<Value>> = vec![Vec::new()];
    let mut size = 0;
    for item in &listing.items {
        let v = item.json();
        let len = v.to_string().len();
        if size + len > PAGE && size > 0 {
            pages.push(Vec::new());
            size = 0;
        }
        size += len;
        pages.last_mut().unwrap().push(v);
    }
    let last = pages.len() - 1;
    pages
        .into_iter()
        .enumerate()
        .map(|(i, items)| {
            let mut v = json!({ "t": "ls", "id": id, "p": p, "name": listing.name, "items": items });
            if let Some(up) = &listing.up {
                v["up"] = json!(up);
            }
            if i < last {
                v["more"] = json!(true);
            } else if listing.cut {
                v["cut"] = json!(true);
            }
            v.to_string()
        })
        .collect()
}

async fn say(channel: &Channel, v: Value) {
    let _ = channel.send_text(&v.to_string()).await;
}

async fn fail(channel: &Channel, id: u64, c: Code) {
    say(channel, json!({ "t": "err", "id": id, "code": c })).await;
}

/// Sends one file to the phone. Sending waits whenever the phone cannot keep up.
async fn get(channel: &Channel, id: u64, p: String) -> Result<(), Code> {
    let path = PathBuf::from(&p);
    let (file, size) = tokio::task::spawn_blocking(move || {
        let _user = AsUser::new()?;
        if !path.is_absolute() {
            return Err("gone");
        }
        let file = fs::File::open(&path).map_err(|e| code(&e))?;
        let meta = file.metadata().map_err(|e| code(&e))?;
        if meta.is_dir() {
            return Err("failed");
        }
        Ok((file, meta.len()))
    })
    .await
    .map_err(|_| "failed")??;
    say(channel, json!({ "t": "get", "id": id, "size": size })).await;
    let mut file = tokio::fs::File::from_std(file);
    let mut left = size;
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        let want = CHUNK.min(left as usize);
        let n = file.read(&mut buf[..want]).await.map_err(|e| code(&e))?;
        if n == 0 {
            // The file became shorter while it was being sent.
            return Err("failed");
        }
        let mut msg = BytesMut::with_capacity(4 + n);
        msg.put_u32(id as u32);
        msg.put_slice(&buf[..n]);
        channel.send(msg).await.map_err(|_| "failed")?;
        left -= n as u64;
    }
    say(channel, json!({ "t": "done", "id": id })).await;
    log!("files: sent {p} ({size} bytes)");
    Ok(())
}

/// A file that is coming in. It is written beside its final place under another name, and
/// only gets its own name once all of it has arrived.
struct Put {
    file: Option<tokio::fs::File>,
    part: PathBuf,
    target: PathBuf,
    size: u64,
    got: u64,
}

impl Drop for Put {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            let _ = fs::remove_file(&self.part);
        }
    }
}

/// A name that Windows accepts and that cannot leave its folder.
fn clean(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    out = out.trim().trim_end_matches('.').to_string();
    let stem = out.split('.').next().unwrap_or("").to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if out.is_empty() || reserved {
        out = format!("_{out}");
    }
    out.chars().take(200).collect()
}

/// The name itself, or the name with a number when it is taken.
fn free(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut path = dir.join(name);
    let mut n = 2;
    while path.exists() || part_of(&path).exists() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

fn part_of(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(".karstpart");
    target.with_file_name(name)
}

fn open_put(dir: &str, name: &str, size: u64) -> Result<Put, Code> {
    let user = AsUser::new()?;
    let dir = if dir.is_empty() { user.downloads().ok_or("gone")? } else { PathBuf::from(dir) };
    if !dir.is_absolute() {
        return Err("gone");
    }
    if !fs::metadata(&dir).map_err(|e| code(&e))?.is_dir() {
        return Err("gone");
    }
    let target = free(&dir, &clean(name));
    let part = part_of(&target);
    let file = fs::OpenOptions::new().write(true).create_new(true).open(&part).map_err(|e| code(&e))?;
    Ok(Put { file: Some(tokio::fs::File::from_std(file)), part, target, size, got: 0 })
}

/// Gives a file that has fully arrived its own name.
async fn finish(mut put: Put) -> Result<String, Code> {
    let Some(mut file) = put.file.take() else { return Err("failed") };
    let written = file.flush().await.and(file.sync_all().await);
    drop(file);
    let (part, target) = (put.part.clone(), put.target.clone());
    let moved = tokio::task::spawn_blocking(move || {
        let _user = AsUser::new()?;
        // Somebody may have made a file of that name in the meantime.
        let target = if target.exists() { free(target.parent().unwrap_or(Path::new("")), &title(&target)) } else { target };
        fs::rename(&part, &target).map_err(|e| code(&e))?;
        Ok::<_, Code>(target)
    })
    .await
    .map_err(|_| "failed")
    .and_then(|r| r);
    match (written, moved) {
        (Ok(()), Ok(target)) => Ok(text(&target)),
        (w, m) => {
            let _ = fs::remove_file(&put.part);
            Err(w.as_ref().err().map(code).or(m.err()).unwrap_or("failed"))
        }
    }
}

/// Stops the sending of a file when it is no longer wanted.
struct Running(tokio::task::JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Serves the phone's requests for as long as the session lasts. Ending this task ends every
/// transfer with it, and a file that was half way in is removed.
pub async fn serve(channel: Channel) {
    let mut gets: HashMap<u64, Running> = HashMap::new();
    let mut puts: HashMap<u64, Put> = HashMap::new();
    while let Some(event) = channel.poll().await {
        let msg = match event {
            DataChannelEvent::OnMessage(msg) => msg,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        if !msg.is_string {
            if msg.data.len() < 4 {
                continue;
            }
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]) as u64;
            let Some(put) = puts.get_mut(&id) else { continue };
            let data = &msg.data[4..];
            put.got += data.len() as u64;
            let wrote = match put.file.as_mut() {
                Some(file) if put.got <= put.size => file.write_all(data).await.map_err(|e| code(&e)),
                _ => Err("failed"),
            };
            if let Err(c) = wrote {
                puts.remove(&id);
                fail(&channel, id, c).await;
            }
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        let Some(id) = v["id"].as_u64() else { continue };
        gets.retain(|_, r| !r.0.is_finished());
        match v["t"].as_str().unwrap_or("") {
            "ls" => {
                let channel = channel.clone();
                let p = v["p"].as_str().unwrap_or("").to_string();
                let q = v["q"].as_str().map(str::to_string);
                tokio::spawn(async move {
                    let pages = tokio::task::spawn_blocking(move || list(id, &p, q.as_deref())).await.unwrap_or_default();
                    for page in pages {
                        let _ = channel.send_text(&page).await;
                    }
                });
            }
            "get" => {
                let channel = channel.clone();
                let p = v["p"].as_str().unwrap_or("").to_string();
                let task = tokio::spawn(async move {
                    if let Err(c) = get(&channel, id, p).await {
                        fail(&channel, id, c).await;
                    }
                });
                gets.insert(id, Running(task));
            }
            "put" => {
                let dir = v["dir"].as_str().unwrap_or("").to_string();
                let name = v["name"].as_str().unwrap_or("").to_string();
                let size = v["size"].as_u64().unwrap_or(0);
                match tokio::task::spawn_blocking(move || open_put(&dir, &name, size)).await.unwrap_or(Err("failed")) {
                    Ok(put) => {
                        say(&channel, json!({ "t": "put", "id": id, "name": title(&put.target) })).await;
                        puts.insert(id, put);
                    }
                    Err(c) => fail(&channel, id, c).await,
                }
            }
            "end" => {
                let Some(put) = puts.remove(&id) else { continue };
                if put.got != put.size {
                    fail(&channel, id, "failed").await;
                    continue;
                }
                let size = put.size;
                match finish(put).await {
                    Ok(p) => {
                        log!("files: received {p} ({size} bytes)");
                        say(&channel, json!({ "t": "done", "id": id, "p": p })).await;
                    }
                    Err(c) => fail(&channel, id, c).await,
                }
            }
            "stop" => {
                gets.remove(&id);
                puts.remove(&id);
            }
            _ => {}
        }
    }
}
