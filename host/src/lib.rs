//! What the host (karstd) and the command line (karst) share: stored state and keys.

use anyhow::{anyhow, Context, Result};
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
    let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(PIPE).ok()?;
    pipe.write_all(format!("{request}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(pipe).read_line(&mut line).ok()?;
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_string())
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
const HIDDEN_MAC: &str = "02:00:00:00:00:00";

/// The address of a network card where ifconfig does not tell it: from the Mac's network
/// settings, and failing that from its list of hardware.
#[cfg(unix)]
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
