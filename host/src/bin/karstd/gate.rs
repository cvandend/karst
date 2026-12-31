//! Karst without a screen (Linux, the Home Assistant add-on): its settings come from a file,
//! and a small page pairs devices.
//!
//!   KARST_OPTIONS    a JSON file: {"relay": "wss://…#key", "name": "…", "services": [{"name": "…", "url": "…", "dir": "…"}]}
//!   KARST_PAGE       where the page listens, such as 172.30.32.1:47823; without it there is no page
//!   KARST_PAGE_FROM  the only address the page answers (Home Assistant's ingress is 172.30.32.2)
//!
//! Whoever reaches the page can pair a device, so it must only listen where that is wanted.

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the options file says replaces what was stored. What it leaves out stays.
pub fn apply_options() {
    let Some(path) = std::env::var_os("KARST_OPTIONS") else { return };
    let options: Value = match std::fs::read_to_string(&path).map_err(anyhow::Error::from).and_then(|text| Ok(serde_json::from_str(&text)?)) {
        Ok(options) => options,
        Err(e) => {
            log!("options: {} cannot be read: {e}", path.to_string_lossy());
            return;
        }
    };
    apply(&options);
    *APPLIED.lock().unwrap() = Some(options);
}

/// The options that were applied last, where options are in use at all.
static APPLIED: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

/// The options as they are now. Home Assistant only writes the file when the add-on starts;
/// what was saved since is asked of its Supervisor. Elsewhere it is the file.
fn current() -> Option<Value> {
    if let Some(token) = std::env::var("SUPERVISOR_TOKEN").ok().filter(|t| !t.is_empty()) {
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(3))).build().into();
        let text = agent.get("http://supervisor/addons/self/options/config").header("Authorization", &format!("Bearer {token}")).call().ok()?.body_mut().with_config().limit(1 << 20).read_to_string().ok()?;
        let answer: Value = serde_json::from_str(&text).ok()?;
        return answer["data"].is_object().then(|| answer["data"].clone());
    }
    serde_json::from_str(&std::fs::read_to_string(std::env::var_os("KARST_OPTIONS")?).ok()?).ok()
}

/// Options saved while Karst runs take effect without a restart: they are looked at again
/// when a device connects, which is the only moment they matter. Nothing runs in between.
pub async fn refresh_options() {
    let _ = tokio::task::spawn_blocking(refresh_options_now).await;
}

/// The same, for a caller that may wait.
pub fn refresh_options_now() {
    let mut applied = APPLIED.lock().unwrap();
    if applied.is_none() {
        return;
    }
    let Some(now) = current() else { return };
    if applied.as_ref() != Some(&now) {
        log!("options: changed");
        apply(&now);
        *applied = Some(now);
    }
}

fn apply(options: &Value) {
    let mut state = match load_state() {
        Ok(state) => state,
        Err(e) => {
            log!("options: {e:#}");
            return;
        }
    };
    let relay = tidy_relay(options["relay"].as_str().unwrap_or(""));
    if !relay.is_empty() {
        state.server = relay;
    }
    let name: String = options["name"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_string();
    if !name.is_empty() {
        state.name = name;
    }
    if let Some(wanted) = options["services"].as_array() {
        let before = std::mem::take(&mut state.services);
        for entry in wanted {
            let (name, url) = (entry["name"].as_str().unwrap_or(""), entry["url"].as_str().unwrap_or(""));
            let dir = entry["dir"].as_str().unwrap_or("");
            match service_new(&state.services, name, url, dir) {
                Ok(mut service) => {
                    // A service that was there keeps its id, and with it its place in the apps.
                    // Failing that, one of the same name: its address was edited.
                    let same = before.iter().find(|o| o.name == service.name && o.url == service.url && o.dir == service.dir);
                    if let Some(old) = same.or_else(|| before.iter().find(|o| o.name == service.name)) {
                        service.id = old.id.clone();
                    }
                    state.services.push(service);
                }
                Err(e) => log!("options: service \"{name}\" left out: {e}"),
            }
        }
        log!("options: {} service(s)", state.services.len());
    }
    if let Err(e) = save_state(&state) {
        log!("options: {e:#}");
    }
}

// ── The page ──────────────────────────────────────────────────────────────────

pub async fn page() {
    let Ok(address) = std::env::var("KARST_PAGE") else { return };
    let only = match std::env::var("KARST_PAGE_FROM") {
        Ok(text) => match text.trim().parse::<std::net::IpAddr>() {
            Ok(ip) => Some(ip),
            Err(_) => {
                log!("page: KARST_PAGE_FROM is no address, so there is no page");
                return;
            }
        },
        Err(_) => None,
    };
    let mut told = false;
    let listener = loop {
        match tokio::net::TcpListener::bind(&address).await {
            Ok(listener) => break listener,
            Err(e) => {
                if !told {
                    log!("page: cannot listen at {address} yet: {e}");
                    told = true;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    log!("page: at {address}");
    loop {
        let Ok((stream, from)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        if only.is_some_and(|ip| ip != from.ip()) {
            continue;
        }
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(10), answer(stream)).await;
        });
    }
}

struct Request {
    method: String,
    path: String,
    same_site: bool,
    body: String,
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    let end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if data.len() > 16 * 1024 {
            return None;
        }
        match stream.read(&mut buf).await {
            Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
            _ => return None,
        }
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?);
    let path = target.split('?').next().unwrap_or("").to_string();
    let (mut length, mut same_site) = (0usize, true);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().ok()?,
            // A browser says where a request came from. Another site's page must not press the buttons here.
            "sec-fetch-site" => same_site = value.trim() == "same-origin",
            _ => {}
        }
    }
    if length > 4096 {
        return None;
    }
    let mut body = data[end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut buf).await {
            Ok(n) if n > 0 => body.extend_from_slice(&buf[..n]),
            _ => return None,
        }
    }
    body.truncate(length);
    Some(Request { method, path, same_site, body: String::from_utf8_lossy(&body).into_owned() })
}

async fn answer(mut stream: tokio::net::TcpStream) {
    let Some(request) = read_request(&mut stream).await else { return };
    let (status, extra, body) = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => ("200 OK", String::new(), whole(None)),
        ("POST", _) if !request.same_site => ("403 Forbidden", String::new(), String::new()),
        ("POST", "/pair") => ("200 OK", String::new(), whole(Some(new_pairing_code(PAIRING_MINUTES).map_err(|e| format!("{e}"))))),
        ("POST", "/remove") => {
            let key = request.body.split('&').find_map(|pair| pair.strip_prefix("key=")).unwrap_or("").to_string();
            if let Err(e) = remove(&key) {
                log!("page: a device could not be removed: {e:#}");
            }
            // Back to the list, wherever this page is shown.
            ("303 See Other", "Location: ./\r\n".to_string(), String::new())
        }
        _ => ("404 Not Found", String::new(), String::new()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn tag(device: &Device) -> String {
    device_tag(device)
}

fn remove(key: &str) -> Result<()> {
    let mut state = load_state()?;
    let Some(at) = state.devices.iter().position(|d| tag(d) == key) else { return Ok(()) };
    let gone = forget(&mut state, at);
    save_state(&state)?;
    let names: Vec<&str> = gone.iter().map(|d| d.name.as_str()).collect();
    log!("page: removed {}", names.join(", "));
    unpaired();
    Ok(())
}

fn safe(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// The pairing code as a picture for the app's camera.
fn qr(code: &str) -> String {
    let Ok(qr) = qrcode::QrCode::new(format!("karst:{code}").as_bytes()) else { return String::new() };
    let (width, edge) = (qr.width(), 4);
    let mut path = String::new();
    for (i, colour) in qr.to_colors().iter().enumerate() {
        if *colour == qrcode::Color::Dark {
            path.push_str(&format!("M{} {}h1v1h-1z", i % width + edge, i / width + edge));
        }
    }
    let size = width + 2 * edge;
    format!(r##"<svg class="qr" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" shape-rendering="crispEdges"><rect width="{size}" height="{size}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##)
}

const STYLE: &str = r#"
:root { color-scheme: dark; --stone: #15191e; --up: #212830; --line: #303944; --soft: #9aa7b5; --ink: #e8edf2; --accent: #e08a5e; --on-accent: #2a1408; --warn: #ffb4a1; }
@media (prefers-color-scheme: light) { :root { color-scheme: light; --stone: #f3efe6; --up: #fffdf8; --line: #e6dfd0; --soft: #6b6455; --ink: #25221b; --accent: #964e2e; --on-accent: #fff5ee; --warn: #b3261e; } }
body { margin: 0; padding: 24px 16px 48px; background: var(--stone); color: var(--ink); font: 15px/1.45 system-ui, sans-serif; }
main { max-width: 460px; margin: 0 auto; }
h1 { margin: 0; font-size: 22px; }
h2 { margin: 28px 0 8px; font-size: 13px; font-weight: 600; letter-spacing: .06em; text-transform: uppercase; color: var(--soft); }
p { margin: 6px 0; }
.dim { color: var(--soft); }
.warn { color: var(--warn); }
.card { background: var(--up); border: 1px solid var(--line); border-radius: 10px; }
.row { display: flex; align-items: center; gap: 12px; padding: 10px 14px; border-top: 1px solid var(--line); }
.row:first-child { border-top: 0; }
.row .what { flex: 1; min-width: 0; overflow-wrap: anywhere; }
.row .dim { font-size: 13px; }
button, summary { font: inherit; color: var(--ink); background: var(--line); border: 0; border-radius: 8px; padding: 7px 14px; cursor: pointer; }
button.primary { background: var(--accent); color: var(--on-accent); font-weight: 600; }
summary { list-style: none; display: inline-block; }
summary::-webkit-details-marker { display: none; }
details[open] summary { display: none; }
form { margin: 0; }
.qr { display: block; width: 240px; max-width: 100%; margin: 14px auto; border-radius: 8px; }
input { box-sizing: border-box; width: 100%; font: 12px ui-monospace, monospace; color: var(--ink); background: var(--stone); border: 1px solid var(--line); border-radius: 8px; padding: 8px; }
.pad { padding: 14px; }
.again { margin-top: 12px; }
"#;

/// The whole page. `code` is a pairing code that was just asked for, or why there is none.
fn whole(code: Option<std::result::Result<String, String>>) -> String {
    let state = load_state().unwrap_or_default();
    let status = if state.server.is_empty() {
        r#"<span class="warn">No relay set.</span>"#
    } else if ONLINE.load(Ordering::Relaxed) {
        "Online"
    } else {
        r#"<span class="warn">Offline</span>"#
    };
    let pairing = match code {
        Some(Ok(code)) => format!(
            r#"<div class="card pad">{}<p>Scan with Karst app. Valid {PAIRING_MINUTES} minutes, single use.</p><input readonly value="{}" aria-label="Pairing code"><form method="post" action="pair" class="again"><button>New code</button></form></div>"#,
            qr(&code),
            safe(&code)
        ),
        Some(Err(why)) => format!(r#"<div class="card pad"><p class="warn">{}</p></div>"#, safe(&why)),
        None => r#"<form method="post" action="pair"><button class="primary">Pair device</button></form>"#.to_string(),
    };
    let devices = if state.devices.is_empty() {
        r#"<p class="dim">None.</p>"#.to_string()
    } else {
        let rows: String = state
            .devices
            .iter()
            .map(|d| {
                let by = state.devices.iter().find(|x| !d.by.is_empty() && x.pubkey == d.by).map(|x| format!(r#"<div class="dim">Added by {}</div>"#, safe(&x.name))).unwrap_or_default();
                format!(
                    r#"<div class="row"><div class="what">{}{by}</div><details><summary>Remove</summary><form method="post" action="remove"><input type="hidden" name="key" value="{}"><button class="primary">Confirm</button></form></details></div>"#,
                    safe(&d.name),
                    tag(d)
                )
            })
            .collect();
        format!(r#"<div class="card">{rows}</div>"#)
    };
    let services = if state.services.is_empty() {
        r#"<p class="dim">None. Add in configuration, then restart.</p>"#.to_string()
    } else {
        let rows: String = state.services.iter().map(|s| format!(r#"<div class="row"><div class="what">{}<div class="dim">{}</div></div></div>"#, safe(&s.name), safe(&s.url))).collect();
        format!(r#"<div class="card">{rows}</div><p class="dim">Edit in configuration, then restart.</p>"#)
    };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Karst</title><style>{STYLE}</style></head><body><main><h1>Karst</h1><p class="dim">{} · v{} · {status}</p><h2>Pairing</h2>{pairing}<h2>Paired devices</h2>{devices}<h2>Services</h2>{services}</main></body></html>"#,
        safe(&state.name),
        env!("CARGO_PKG_VERSION")
    )
}
