//! What the host (karstd) and the command line (karst) share: stored state and keys.

use anyhow::{anyhow, bail, Context, Result};
pub use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
pub use base64::Engine;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod update;

pub const APP: &str = "karst";
pub const PAIRING_MINUTES: u64 = 15;

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => {{
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        println!("{:02}:{:02}:{:02}Z {}", s / 3600 % 24, s / 60 % 60, s % 60, format!($($a)*));
    }};
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ── Stored state ──────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Device {
    pub name: String,
    pub pubkey: String,
    pub added: u64,
    /// The key of the device that vouched for this one; empty when it was paired at this computer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

/// A device's handle for lists and buttons: not its key, which need not be shown around.
pub fn device_tag(device: &Device) -> String {
    hex::encode(&Sha256::digest(device.pubkey.as_bytes())[..8])
}

/// A paired device as the lists show it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceLine {
    pub tag: String,
    pub name: String,
    /// The day it was paired, as 2026-12-29 (UTC).
    pub day: String,
    /// The name of the device that passed this computer on to it; empty when it was paired here.
    pub by: String,
    /// The names of the devices that go when this one is removed: those it passed this
    /// computer on to, and those they passed it on to in turn.
    #[serde(default)]
    pub with: Vec<String>,
}

pub fn device_lines(state: &State) -> Vec<DeviceLine> {
    state
        .devices
        .iter()
        .map(|d| DeviceLine {
            tag: device_tag(d),
            name: d.name.clone(),
            day: day(d.added),
            by: state.devices.iter().find(|x| !d.by.is_empty() && x.pubkey == d.by).map(|x| x.name.clone()).unwrap_or_default(),
            with: {
                // The same walk as forget(), on a copy.
                let mut copy = state.clone();
                let at = copy.devices.iter().position(|x| x.pubkey == d.pubkey).unwrap_or(0);
                forget(&mut copy, at).into_iter().skip(1).map(|x| x.name).collect()
            },
        })
        .collect()
}

/// The day of a time in seconds since 1970, as 2026-12-29 (UTC).
pub fn day(secs: u64) -> String {
    // Days to a date, after Howard Hinnant's civil_from_days.
    let z = (secs / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Takes a device off the list, and with it every device that it vouched for.
pub fn forget(state: &mut State, index: usize) -> Vec<Device> {
    let mut gone = vec![state.devices.remove(index)];
    let mut at = 0;
    while at < gone.len() {
        let key = gone[at].pubkey.clone();
        let (out, keep): (Vec<Device>, Vec<Device>) = std::mem::take(&mut state.devices).into_iter().partition(|d| d.by == key);
        state.devices = keep;
        gone.extend(out);
        at += 1;
    }
    gone
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Pending {
    pub secret: String,
    pub expires: u64,
    #[serde(default)]
    pub tries: u32,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct State {
    pub key: String,
    pub name: String,
    /// The address of the Karst Relay this computer waits at. Everyone runs their own.
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub devices: Vec<Device>,
    #[serde(default)]
    pub pending: Vec<Pending>,
    /// What on this computer's network the paired devices may reach through it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<Service>,
}

/// One service on this computer's network: a name for the list, and where it is.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Service {
    /// What the devices call it by. It stays the same when the name or the address changes.
    pub id: String,
    pub name: String,
    /// http://host[:port][/path] or https://…
    pub url: String,
    /// A terminal's folder to start in. Empty: the person's own folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dir: String,
}

/// What a terminal service starts: where, and what. Both may be left out.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalSpec {
    /// The folder the terminal starts in. Empty: the person's own folder.
    pub dir: String,
    /// The command it runs. Empty: the person's shell.
    pub cmd: String,
}

/// A terminal on this computer itself: `terminal:` for the shell, `terminal:COMMAND` for a
/// command. The folder it starts in is the service's own `dir`.
pub fn service_terminal(url: &str) -> Option<TerminalSpec> {
    let (scheme, rest) = url.trim().split_once(':')?;
    if !scheme.eq_ignore_ascii_case("terminal") || rest.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(TerminalSpec { dir: String::new(), cmd: rest.trim().to_string() })
}

/// True for an address Karst can serve.
pub fn service_known(url: &str) -> bool {
    service_terminal(url).is_some() || service_target(url).is_some()
}

/// How many services a computer may offer.
pub const MOST_SERVICES: usize = 50;

/// The computer and port a service's address means, or nothing when it is not an address
/// Karst can serve: http and https for pages, ssh and tcp (with its port) for a plain
/// connection. No password in it; ssh may name the user, which only the device's SSH client uses.
pub fn service_target(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => Some(80),
        "https" => Some(443),
        "ssh" => Some(22),
        "tcp" => None,
        _ => return None,
    };
    let page = scheme.starts_with("http");
    let authority = rest.split(['/', '?', '#']).next()?;
    // Only a page's address goes on after the computer and the port.
    if !page && !matches!(&rest[authority.len()..], "" | "/") {
        return None;
    }
    let authority = match authority.split_once('@') {
        Some((user, at)) if scheme == "ssh" && !user.is_empty() && user.len() <= 64 && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_') => at,
        Some(_) => return None,
        None => authority,
    };
    if authority.is_empty() || authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        // An IPv6 address stands in brackets, and nothing but a port may follow them.
        let (host, after) = inner.split_once(']')?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        match after {
            "" => (host, None),
            _ => (host, Some(after.strip_prefix(':')?)),
        }
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        let fine = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_';
        if host.is_empty() || host.len() > 253 || !host.chars().all(fine) {
            return None;
        }
        (host, port)
    };
    let port = match port {
        Some(text) => text.parse::<u16>().ok().filter(|p| *p != 0)?,
        None => default?,
    };
    Some((host.to_ascii_lowercase(), port))
}

#[cfg(test)]
mod service_tests {
    use super::service_target;

    /// The warning before a device is removed names everything that goes with it.
    #[test]
    fn removed_with() {
        use super::{device_lines, forget, Device, State};
        let d = |name: &str, key: &str, by: &str| Device { name: name.into(), pubkey: key.into(), added: 0, by: by.into() };
        let state = State { devices: vec![d("phone", "a", ""), d("tablet", "b", "a"), d("phone", "c", "a"), d("browser", "e", "c"), d("other", "f", "")], ..Default::default() };
        let lines = device_lines(&state);
        assert_eq!(lines[0].with, ["tablet", "phone", "browser"]);
        assert_eq!(lines[2].with, ["browser"]);
        assert!(lines[1].with.is_empty() && lines[4].with.is_empty());
        let mut copy = state.clone();
        assert_eq!(forget(&mut copy, 0).len(), 1 + lines[0].with.len());
    }

    #[test]
    fn days() {
        assert_eq!(super::day(0), "1970-01-01");
        assert_eq!(super::day(951_782_400), "2000-02-29");
        assert_eq!(super::day(1_798_502_400), "2026-12-29");
        assert_eq!(super::day(1_798_588_799), "2026-12-29");
        assert_eq!(super::day(1_798_761_600), "2027-01-01");
    }

    #[test]
    fn terminals() {
        let t = |u| super::service_terminal(u).map(|s| (s.dir, s.cmd));
        assert_eq!(t("terminal:"), Some(("".into(), "".into())));
        assert_eq!(t(" Terminal: claude --resume "), Some(("".into(), "claude --resume".into())));
        let none: [super::Service; 0] = [];
        assert_eq!(super::service_new(&none, "Claude", "terminal:claude", " D:\\Work ").unwrap().dir, "D:\\Work");
        assert!(super::service_new(&none, "NAS", "http://nas", "D:\\Work").is_err());
        assert_eq!(super::service_new(&none, "NAS", "http://nas", "").unwrap().dir, "");
        assert_eq!(super::service_new(&none, "Shell", " Terminal ", "").unwrap().url, "terminal:");
        assert_eq!(t("terminal"), None);
        assert_eq!(t("http://nas"), None);
        assert!(super::service_known("terminal:") && super::service_known("http://nas") && !super::service_known("ftp://nas"));
    }

    #[test]
    fn addresses() {
        let t = |u| service_target(u);
        assert_eq!(t("http://192.168.1.50:8123"), Some(("192.168.1.50".into(), 8123)));
        assert_eq!(t("http://homeassistant.local:8123/lovelace"), Some(("homeassistant.local".into(), 8123)));
        assert_eq!(t("https://NAS.lan"), Some(("nas.lan".into(), 443)));
        assert_eq!(t("http://nas"), Some(("nas".into(), 80)));
        assert_eq!(t(" http://localhost:8080/?a=1 "), Some(("localhost".into(), 8080)));
        assert_eq!(t("http://[fe80::1]:81/x"), Some(("fe80::1".into(), 81)));
        assert_eq!(t("https://[::1]"), Some(("::1".into(), 443)));
        assert_eq!(t("ssh://nas.lan"), Some(("nas.lan".into(), 22)));
        assert_eq!(t("ssh://pi@192.168.1.96:2222/"), Some(("192.168.1.96".into(), 2222)));
        assert_eq!(t("SSH://[fe80::1]"), Some(("fe80::1".into(), 22)));
        assert_eq!(t("tcp://192.168.1.100:3389"), Some(("192.168.1.100".into(), 3389)));
        for bad in ["tcp://nas", "tcp://nas:0", "ssh://", "ssh://@nas", "ssh://a:b@nas", "ssh://a b@nas", "ssh://nas/path", "tcp://nas:22/x", "tcp://u@nas:22", "http://u@nas", "ssh://nas?x", "ssh://u@"] {
            assert_eq!(t(bad), None, "{bad}");
        }
        for bad in ["", "nas:80", "ftp://nas", "http://", "http://user:pw@nas", "http://nas:0", "http://nas:99999", "http://nas:x", "http://a b", "http://[::1", "http://[nothex]:80", "http:///path", "file:///c:/x"] {
            assert_eq!(t(bad), None, "{bad}");
        }
    }
}

pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("KARST_DATA") {
        return PathBuf::from(d);
    }
    // On a Mac everything of Karst belongs to the person who is signed in.
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Library/Application Support/Karst");
    }
    let exe = std::env::current_exe().unwrap_or_default();
    // An installed Karst keeps its key and its list of phones where only an administrator
    // and the system can get at them.
    if let (Ok(programs), Ok(data)) = (std::env::var("ProgramFiles"), std::env::var("ProgramData")) {
        if exe.starts_with(&programs) {
            return PathBuf::from(data).join("Karst");
        }
    }
    exe.parent().map(|p| p.join("data")).unwrap_or_else(|| PathBuf::from("data"))
}

pub fn state_path() -> PathBuf {
    data_dir().join("state.json")
}

pub fn load_state() -> Result<State> {
    let path = state_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => return serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display())),
        // Only a missing file means a first start. A file that is there but cannot be read
        // must never be replaced by a new key: every paired phone would be lost.
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("{} cannot be read", path.display()));
        }
        Err(_) => {}
    }
    let key = SigningKey::random(&mut rand::rngs::OsRng);
    let state = State {
        key: hex::encode(key.to_bytes()),
        name: computer_name(),
        server: std::env::var("KARST_SERVER").map(|s| tidy_relay(&s)).unwrap_or_default(),
        ..Default::default()
    };
    save_state(&state)?;
    Ok(state)
}

/// A relay's address as it is kept: wss://… without a slash at the end. A plain name or an
/// https address is taken to mean the same relay.
pub fn tidy_relay(text: &str) -> String {
    // A relay that asks for a key has it after a #, and it stays there.
    if let Some((address, key)) = text.trim().split_once('#') {
        let address = tidy_relay(address);
        let key = key.trim();
        return if address.is_empty() || key.is_empty() { address } else { format!("{address}#{key}") };
    }
    let text = text.trim().trim_end_matches('/');
    if text.is_empty() {
        return String::new();
    }
    if let Some(rest) = text.strip_prefix("https://") {
        return format!("wss://{rest}");
    }
    if let Some(rest) = text.strip_prefix("http://") {
        return format!("ws://{rest}");
    }
    if text.starts_with("wss://") || text.starts_with("ws://") {
        return text.to_string();
    }
    format!("wss://{text}")
}

/// A relay's address as it is stored, taken apart: where it is, and the key it asks for, if
/// any. The two travel together (in the pairing code too), so a phone that knows the relay
/// also knows its key.
pub fn relay_parts(server: &str) -> (&str, Option<&str>) {
    match server.split_once('#') {
        Some((address, key)) if !key.is_empty() => (address, Some(key)),
        Some((address, _)) => (address, None),
        None => (server, None),
    }
}

/// What this computer is called, for the list on the phone.
fn computer_name() -> String {
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        return name;
    }
    // A Mac knows the name its owner gave it; any other computer its name on the network.
    for (program, args) in [("scutil", &["--get", "ComputerName"][..]), ("hostname", &[][..])] {
        if let Ok(out) = std::process::Command::new(program).args(args).output() {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !name.is_empty() {
                return name.chars().take(40).collect();
            }
        }
    }
    "Computer".into()
}

pub fn save_state(state: &State) -> Result<()> {
    std::fs::create_dir_all(data_dir())?;
    let tmp = state_path().with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(state)?)?;
    keep_owner(&tmp);
    std::fs::rename(&tmp, state_path())?;
    Ok(())
}

/// On a Mac, Karst at the sign-in screen runs as the system but keeps its data in a person's
/// folder. What it writes there stays that person's, or their own Karst could not read it.
pub fn keep_owner(_file: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(folder) = _file.parent().and_then(|d| std::fs::metadata(d).ok()) {
            if std::fs::metadata(_file).is_ok_and(|f| f.uid() != folder.uid()) {
                let _ = std::os::unix::fs::chown(_file, Some(folder.uid()), Some(folder.gid()));
            }
        }
    }
}

/// True for the Karst that serves a Mac's sign-in screen, before anyone has signed in.
pub fn at_sign_in() -> bool {
    cfg!(target_os = "macos") && std::env::var_os("KARST_LOGIN").is_some()
}

pub struct Identity {
    pub key: SigningKey,
    pub public: Vec<u8>,
    pub host_id: String,
}

pub fn identity(state: &State) -> Result<Identity> {
    let key = SigningKey::from_slice(&hex::decode(&state.key)?).map_err(|e| anyhow!("bad key: {e}"))?;
    let public = key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
    let host_id = hex::encode(Sha256::digest(&public))[..32].to_string();
    Ok(Identity { key, public, host_id })
}

pub fn sign(key: &SigningKey, text: &str) -> String {
    let sig: Signature = key.sign(text.as_bytes());
    B64.encode(sig.to_bytes())
}

pub fn verify(public: &[u8], text: &str, sig: &str) -> bool {
    let Ok(key) = VerifyingKey::from_sec1_bytes(public) else { return false };
    let Ok(raw) = B64.decode(sig) else { return false };
    let Ok(sig) = Signature::from_slice(&raw) else { return false };
    key.verify(text.as_bytes(), &sig).is_ok()
}

pub fn mac(secret: &[u8], text: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(secret).expect("any key length works");
    m.update(text.as_bytes());
    m.finalize().into_bytes().to_vec()
}


// ── Pairing codes and the local door of karstd ────────────────────────────────

/// In a pairing code, after the key and the secret: the relay's address follows.
pub const PAIR_WITH_RELAY: u8 = 2;

/// Makes a one-time pairing code for a new phone and remembers its secret.
pub fn new_pairing_code(minutes: u64) -> Result<String> {
    let mut state = load_state()?;
    let id = identity(&state)?;
    let secret: [u8; 16] = rand::random();
    state.pending.retain(|p| p.expires > now());
    state.pending.push(Pending { secret: B64.encode(secret), expires: now() + minutes * 60, tries: 0 });
    save_state(&state)?;
    if state.server.is_empty() {
        return Err(anyhow!("Karst has no relay yet. Set one first: karst relay wss://your-relay.example"));
    }
    // The code says where this computer can be found, so the phone needs no address typed in.
    let mut code = id.public.clone();
    code.extend_from_slice(&secret);
    code.push(PAIR_WITH_RELAY);
    code.extend_from_slice(state.server.as_bytes());
    Ok(B64.encode(code))
}

/// Where a running karstd listens for the person at this computer: "ping" and "pair".
pub const PIPE: &str = r"\\.\pipe\karst";

/// The pipe's name. A second Karst beside the installed one, for tests, is given its own (KARST_PIPE).
pub fn pipe_name() -> String {
    std::env::var("KARST_PIPE").ok().filter(|n| n.starts_with(r"\\.\pipe\karst")).unwrap_or_else(|| PIPE.to_string())
}

/// The same door where there are no such pipes: a socket beside the list of phones.
pub fn socket_path() -> PathBuf {
    data_dir().join("karstd.sock")
}

/// Asks the running karstd something. None when it is not running.
pub fn ask_karstd(request: &str) -> Option<String> {
    use std::io::{BufRead, BufReader, Write};
    #[cfg(unix)]
    let mut pipe = {
        let stream = std::os::unix::net::UnixStream::connect(socket_path()).ok()?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok()?;
        stream
    };
    #[cfg(windows)]
    let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(pipe_name()).ok()?;
    pipe.write_all(format!("{request}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(pipe).read_line(&mut line).ok()?;
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_string())
}

// ── Services ──────────────────────────────────────────────────────────────────

/// Checks a new service against the ones there are, and gives it its id.
/// `dir` is the folder a terminal starts in; it is empty for everything else.
pub fn service_new(list: &[Service], name: &str, url: &str, dir: &str) -> Result<Service> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect::<String>().trim().to_string();
    // "terminal" alone is the shell too; it is kept with its colon, the way the apps know it.
    let url = if url.trim().eq_ignore_ascii_case("terminal") { "terminal:".to_string() } else { url.trim().to_string() };
    let dir = dir.trim().to_string();
    if name.is_empty() {
        bail!("the service needs a name");
    }
    if url.len() > 500 || !service_known(&url) {
        bail!("the address must look like http://192.168.1.10:8123, https://nas.local, ssh://nas.local or tcp://192.168.1.10:3389, or terminal: for a terminal on this computer (terminal:claude runs a command)");
    }
    if !dir.is_empty() && service_terminal(&url).is_none() {
        bail!("only a terminal has a folder to start in");
    }
    if dir.len() > 300 || dir.chars().any(|c| c.is_control()) {
        bail!("the folder to start in is not understood");
    }
    if list.len() >= MOST_SERVICES {
        bail!("there are {MOST_SERVICES} services already");
    }
    if list.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
        bail!("there is a service called {name} already");
    }
    Ok(Service { id: hex::encode(rand::random::<[u8; 6]>()), name, url, dir })
}

/// Adds something on this computer's network to what the paired devices may reach.
pub fn service_add(name: &str, url: &str, dir: &str) -> Result<Service> {
    let mut state = load_state()?;
    let service = service_new(&state.services, name, url, dir)?;
    state.services.push(service.clone());
    save_state(&state)?;
    Ok(service)
}

/// Changes the name, the address or the folder of a service. It keeps its id, so the devices
/// know it as the same one.
pub fn service_change(id: &str, name: &str, url: &str, dir: &str) -> Result<Service> {
    let mut state = load_state()?;
    let at = state.services.iter().position(|s| s.id == id).ok_or_else(|| anyhow!("that service is no longer there"))?;
    // Checked like a new one, against the others.
    let others: Vec<Service> = state.services.iter().filter(|s| s.id != id).cloned().collect();
    let changed = Service { id: id.to_string(), ..service_new(&others, name, url, dir)? };
    state.services[at] = changed.clone();
    save_state(&state)?;
    Ok(changed)
}

/// Moves a service one place up (-1) or down (1) in the list, which is the order the devices
/// show them in. At the end of the list nothing happens.
pub fn service_move(id: &str, by: i64) -> Result<Service> {
    let mut state = load_state()?;
    let at = state.services.iter().position(|s| s.id == id).ok_or_else(|| anyhow!("that service is no longer there"))?;
    let to = at as i64 + by.signum();
    if to >= 0 && (to as usize) < state.services.len() {
        state.services.swap(at, to as usize);
        save_state(&state)?;
    }
    Ok(state.services[if to >= 0 && (to as usize) < state.services.len() { to as usize } else { at }].clone())
}

/// Takes the service with this number, counted from one as `karst services` lists them, off the list.
pub fn service_remove(n: usize) -> Result<Service> {
    let mut state = load_state()?;
    if n == 0 || n > state.services.len() {
        bail!("there is no service {n}");
    }
    let gone = state.services.remove(n - 1);
    save_state(&state)?;
    Ok(gone)
}

// ── Waking a sleeping computer ────────────────────────────────────────────────

/// Reads a network card's address, written as c8:80:6d:46:c6:3a or with dashes.
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = text.trim().split(|c| c == ':' || c == '-').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        mac[i] = u8::from_str_radix(p, 16).ok().filter(|_| p.len() == 2)?;
    }
    Some(mac)
}

/// Wakes a sleeping computer on this network: its network card listens, even asleep, for a
/// packet that holds its own address sixteen times. The packet goes to everyone on the
/// network, a few times over, because nobody answers and one may get lost.
pub fn wake(mac: [u8; 6]) -> Result<()> {
    let mut packet = vec![0xFFu8; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&mac);
    }
    // Sent from the address this computer uses on its network, so that it leaves by that
    // card and not by one of a virtual machine or a VPN.
    let own = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("1.1.1.1:80").and_then(|_| s.local_addr())).map(|a| a.ip());
    let socket = match own {
        Ok(ip) => std::net::UdpSocket::bind((ip, 0))?,
        Err(_) => std::net::UdpSocket::bind("0.0.0.0:0")?,
    };
    socket.set_broadcast(true)?;
    let mut to = vec!["255.255.255.255".to_string()];
    if let Ok(std::net::IpAddr::V4(ip)) = own {
        // Most home networks: the last number is the one that differs.
        let o = ip.octets();
        to.push(format!("{}.{}.{}.255", o[0], o[1], o[2]));
    }
    let mut sent = false;
    for round in 0..3 {
        for address in &to {
            for port in [9u16, 7] {
                sent |= socket.send_to(&packet, (address.as_str(), port)).is_ok();
            }
        }
        if round < 2 {
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
    if !sent {
        return Err(anyhow!("the wake-up packet could not be sent"));
    }
    Ok(())
}

/// Which network this computer is on, as a short name that says nothing by itself: made from
/// the hardware address of the router it reaches the internet through. Two computers with the
/// same name sit behind the same router, so one can wake the other. Empty when it is not known.
pub fn network_id() -> String {
    // For tests: pretend to be on some other network.
    if let Ok(name) = std::env::var("KARST_NET") {
        return name;
    }
    match router_mac() {
        Some(mac) => hex::encode(&Sha256::digest([b"karst1|net|".as_slice(), &mac].concat())[..8]),
        None => String::new(),
    }
}

#[cfg(windows)]
fn router_mac() -> Option<[u8; 6]> {
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    unsafe {
        let mut route: MIB_IPFORWARDROW = std::mem::zeroed();
        if GetBestRoute(u32::from_ne_bytes([1, 1, 1, 1]), 0, &mut route) != 0 || route.dwForwardNextHop == 0 {
            return None;
        }
        let (mut mac, mut len) = ([0u8; 8], 8u32);
        if SendARP(route.dwForwardNextHop, 0, mac.as_mut_ptr() as *mut _, &mut len) != 0 || len != 6 {
            return None;
        }
        Some([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]])
    }
}

/// Linux: the way out of this network (the card and the router's address), as the kernel tells it.
#[cfg(target_os = "linux")]
fn default_route() -> Option<(String, std::net::Ipv4Addr)> {
    // Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT
    let text = std::fs::read_to_string("/proc/net/route").ok()?;
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let w: Vec<&str> = line.split_whitespace().collect();
            if w.len() < 8 || w[1] != "00000000" || w[7] != "00000000" {
                return None;
            }
            let gateway = u32::from_str_radix(w[2], 16).ok().filter(|g| *g != 0)?;
            Some((w[6].parse::<u32>().unwrap_or(0), w[0].to_string(), std::net::Ipv4Addr::from(gateway.to_ne_bytes())))
        })
        .min_by_key(|route| route.0)
        .map(|(_, card, gateway)| (card, gateway))
}

#[cfg(target_os = "linux")]
fn router_mac() -> Option<[u8; 6]> {
    let (card, gateway) = default_route()?;
    // IP address, HW type, Flags, HW address, Mask, Device
    let text = std::fs::read_to_string("/proc/net/arp").ok()?;
    text.lines().skip(1).find_map(|line| {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() < 6 || w[0] != gateway.to_string() || w[5] != card || w[3] == "00:00:00:00:00:00" {
            return None;
        }
        parse_mac(w[3])
    })
}

#[cfg(target_os = "linux")]
pub fn own_macs() -> Vec<String> {
    let Some((card, _)) = default_route() else { return Vec::new() };
    std::fs::read_to_string(format!("/sys/class/net/{card}/address"))
        .ok()
        .map(|m| m.trim().to_lowercase())
        .filter(|m| parse_mac(m).is_some())
        .into_iter()
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn router_mac() -> Option<[u8; 6]> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    // macOS keeps the router's hardware address in its own network state. Asking the network
    // for it (arp) is not allowed to a program there until the person says so.
    let ask = |what: &str| -> Option<String> {
        let mut child = Command::new("/usr/sbin/scutil").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        child.stdin.take()?.write_all(format!("show {what}\n").as_bytes()).ok()?;
        Some(String::from_utf8_lossy(&child.wait_with_output().ok()?.stdout).into_owned())
    };
    let value = |text: &str, key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key).and_then(|r| r.trim().strip_prefix(':')).map(|v| v.trim().to_string()));
    let service = value(&ask("State:/Network/Global/IPv4")?, "PrimaryService")?;
    let text = value(&ask(&format!("State:/Network/Service/{service}/IPv4"))?, "ARPResolvedHardwareAddress")?;
    let parts: Vec<u8> = text.split(':').filter_map(|p| u8::from_str_radix(p, 16).ok()).collect();
    parts.try_into().ok()
}

/// The address of the network card this computer reaches its network with, as text. A phone
/// keeps it, to have this computer woken later by another one on the same network.
#[cfg(windows)]
pub fn own_macs() -> Vec<String> {
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let Ok(std::net::IpAddr::V4(own)) = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("1.1.1.1:80").and_then(|_| s.local_addr())).map(|a| a.ip()) else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        let mut size = 64 * 1024u32;
        let mut buf = vec![0u64; size as usize / 8];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        if GetAdaptersAddresses(AF_INET as u32, GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER, std::ptr::null(), first, &mut size) != 0 {
            return out;
        }
        let mut adapter = first as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            let a = &*adapter;
            let mut address = a.FirstUnicastAddress;
            while !address.is_null() {
                let socket = (*address).Address.lpSockaddr as *const SOCKADDR_IN;
                if !socket.is_null() && (*socket).sin_family == AF_INET && (*socket).sin_addr.S_un.S_addr.to_ne_bytes() == own.octets() && a.PhysicalAddressLength == 6 {
                    out.push(a.PhysicalAddress[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"));
                }
                address = (*address).Next;
            }
            adapter = a.Next;
        }
    }
    out
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn own_macs() -> Vec<String> {
    // Asked for with every session, and it costs a few programs to find out.
    static KNOWN: std::sync::Mutex<Option<(String, Vec<String>)>> = std::sync::Mutex::new(None);
    let Ok(own) = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("1.1.1.1:80").and_then(|_| s.local_addr())).map(|a| a.ip().to_string()) else { return Vec::new() };
    if let Some((ip, macs)) = KNOWN.lock().unwrap().as_ref() {
        if *ip == own && !macs.is_empty() {
            return macs.clone();
        }
    }
    let Ok(out) = std::process::Command::new("/sbin/ifconfig").output() else { return Vec::new() };
    // ifconfig tells of one network card after the other; the one with our address is ours.
    let (mut card, mut ether, mut found) = (String::new(), None::<String>, Vec::new());
    let mut ours = false;
    for line in String::from_utf8_lossy(&out.stdout).lines().chain([""]) {
        if !line.starts_with(char::is_whitespace) {
            if ours {
                // macOS hides the real address from a program in the background and gives
                // 02:00:00:00:00:00, which wakes nothing. Other places still tell it.
                match ether.take().filter(|m| m != HIDDEN_MAC) {
                    Some(mac) => found.push(mac),
                    None => found.extend(real_mac(&card)),
                }
            }
            (ether, ours) = (None, false);
            card = line.split(':').next().unwrap_or("").to_string();
        }
        let mut words = line.split_whitespace();
        match (words.next(), words.next()) {
            (Some("ether"), Some(mac)) if parse_mac(mac).is_some() => ether = Some(mac.to_lowercase()),
            (Some("inet"), Some(ip)) if ip == own => ours = true,
            _ => {}
        }
    }
    *KNOWN.lock().unwrap() = Some((own, found.clone()));
    found
}

#[cfg(all(unix, not(target_os = "linux")))]
const HIDDEN_MAC: &str = "02:00:00:00:00:00";

/// The address of a network card where ifconfig does not tell it: from the Mac's network
/// settings, and failing that from its list of hardware.
#[cfg(all(unix, not(target_os = "linux")))]
fn real_mac(card: &str) -> Option<String> {
    let usable = |m: &str| parse_mac(m).is_some() && m != HIDDEN_MAC;
    if let Ok(out) = std::process::Command::new("/usr/sbin/networksetup").args(["-getmacaddress", card]).output() {
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        if let Some(mac) = text.split_whitespace().find(|w| w.len() == 17 && usable(w)) {
            return Some(mac.to_string());
        }
    }
    // The hardware list names the card's address before the card itself.
    let out = std::process::Command::new("/usr/sbin/ioreg").args(["-l", "-w0", "-c", "IOEthernetInterface"]).output().ok()?;
    let mut last = None::<String>;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(hex) = line.split("\"IOMACAddress\" = <").nth(1).and_then(|r| r.split('>').next()).filter(|h| h.len() == 12) {
            last = Some(hex.as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).to_lowercase()).collect::<Vec<_>>().join(":"));
        } else if line.contains(&format!("\"BSD Name\" = \"{card}\"")) {
            return last.filter(|m| usable(m));
        }
    }
    None
}
