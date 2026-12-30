//! Releases: what a published Karst looks like, and how to tell a real one from a fake.
//!
//! A release is a short list (the manifest) of the programs with their sizes and hashes, signed
//! with the release key. The programs themselves are cut into parts of at most one megabyte and
//! the hash of every part is in the list too. So neither the server that hands a release out
//! nor anyone on the way can change a single byte: a computer only installs what the holder of
//! the release key has signed.

use crate::{sign, verify, B64};
use anyhow::{anyhow, bail, Result};
use base64::Engine;
use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The public half of the release key, as text. An empty file means: no updates.
pub const RELEASE_PUB: &str = include_str!("../release-key.pub");

pub const PART: usize = 1 << 20;
#[cfg(not(target_os = "macos"))]
pub const TARGET: &str = "windows-x64";
#[cfg(target_os = "macos")]
pub const TARGET: &str = MAC;
/// A Mac with Apple's own processor.
pub const MAC: &str = "macos-arm64";

/// The programs of a release for one kind of computer.
pub fn programs_of(target: &str) -> Option<&'static [&'static str]> {
    match target {
        "windows-x64" => Some(&PROGRAMS),
        MAC => Some(&MAC_PROGRAMS),
        MAC_APP => Some(&MAC_FILES),
        _ => None,
    }
}

/// A Karst.app that keeps the signature it was shipped with (Karst.dmg) takes releases of a
/// kind of its own: the two programs, and what else of the signed app changes with them. The
/// app's signature covers its Info.plist and the list of its files, so all five come from one
/// signed app and go in unchanged. A Karst that signs for itself (mac-install.sh) stays with
/// the programs alone.
pub const MAC_APP: &str = "macos-arm64-app";
pub const MAC_FILES: [&str; 5] = ["karstd", "karst", "Info.plist", "CodeResources", "Karst.icns"];
pub const MAC_PROGRAMS: [&str; 2] = ["karstd", "karst"];

/// The kind of release this Karst takes: its computer's, or on a Mac the signed app's when
/// this program runs from an app whose Info.plist says it was shipped signed (KarstSigned,
/// written by mac-package.sh).
pub fn target() -> &'static str {
    static KIND: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    KIND.get_or_init(|| {
        let plist = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.join("Info.plist")));
        let signed = cfg!(target_os = "macos") && plist.and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| t.contains("<key>KarstSigned</key><string>1</string>"));
        if signed { MAC_APP } else { TARGET }
    })
}

/// Where a file of a Mac release belongs inside Karst.app.
pub fn mac_place(name: &str) -> &'static str {
    match name {
        "Info.plist" => "Contents/Info.plist",
        "CodeResources" => "Contents/_CodeSignature/CodeResources",
        "Karst.icns" => "Contents/Resources/Karst.icns",
        "karst" => "Contents/MacOS/karst",
        _ => "Contents/MacOS/karstd",
    }
}
/// The programs of a release. ffmpeg is not one of them: it stays as it was installed.
pub const PROGRAMS: [&str; 4] = ["karstd.exe", "karst.exe", "karst-tray.exe", SUPPORT];
/// Karst Support: karstd under another name, for someone who wants help once.
pub const SUPPORT: &str = "karst-support.exe";

/// Makes Karst Support out of karstd: the same program, marked as one with a window, so that
/// no black console window opens with it. Started under this name it shows the support window.
pub fn make_support(dir: &std::path::Path) -> Result<()> {
    let mut data = std::fs::read(dir.join("karstd.exe")).map_err(|e| anyhow!("karstd.exe: {e}"))?;
    // The place of the program's header is written at 0x3C; its kind sits 92 bytes into it.
    let pe = u32::from_le_bytes(data.get(0x3C..0x40).ok_or_else(|| anyhow!("karstd.exe is too short"))?.try_into()?) as usize;
    if data.get(pe..pe + 4) != Some(&b"PE\0\0"[..]) || data.get(pe + 92..pe + 94) != Some(&[3u8, 0][..]) {
        bail!("karstd.exe does not look as expected");
    }
    data[pe + 92] = 2;
    std::fs::write(dir.join(SUPPORT), data)?;
    Ok(())
}
/// Kept beside the programs: the release they came from.
pub const INSTALLED: &str = "release.json";

#[derive(Serialize, Deserialize, Clone)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub parts: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Manifest {
    /// The version, for people.
    pub v: String,
    /// The number of the release: the moment it was made. A computer only ever goes up.
    pub n: u64,
    pub os: String,
    pub files: Vec<FileEntry>,
}

/// A manifest as it travels: its exact text, and the signature over that text.
#[derive(Serialize, Deserialize)]
pub struct Envelope {
    pub m: String,
    pub sig: String,
}

pub fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn signed_text(m: &str) -> String {
    format!("karst1|release|{m}")
}

/// The web address of the server, from the address the sessions use.
pub fn http_base(server: &str) -> String {
    crate::relay_parts(server).0.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1)
}

pub fn release_pub() -> Option<Vec<u8>> {
    B64.decode(RELEASE_PUB.trim()).ok().filter(|k| k.len() == 65)
}

/// Checks the signature and gives the manifest. Anything that is not a real release is an error.
pub fn open(envelope: &str) -> Result<Manifest> {
    open_for(envelope, target())
}

/// The same, for a release that is meant for another kind of computer than this one.
pub fn open_for(envelope: &str, target: &str) -> Result<Manifest> {
    let key = release_pub().ok_or_else(|| anyhow!("this Karst was built without a release key"))?;
    let e: Envelope = serde_json::from_str(envelope)?;
    if !verify(&key, &signed_text(&e.m), &e.sig) {
        bail!("the release is not signed with the release key");
    }
    let m: Manifest = serde_json::from_str(&e.m)?;
    if m.os != target {
        bail!("the release is for {}", m.os);
    }
    for f in &m.files {
        let clean = !f.name.is_empty() && f.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') && !f.name.starts_with('.');
        if !clean || f.parts.len() != (f.size as usize).div_ceil(PART) {
            bail!("the release lists a file that cannot be right: {}", f.name);
        }
    }
    Ok(m)
}

/// The number of the release in a folder of programs; 0 when nothing says.
pub fn installed(programs: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(programs.join(INSTALLED)) else { return 0 };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return 0 };
    if let Some(n) = v["n"].as_u64() {
        return n;
    }
    v["m"].as_str().and_then(|m| serde_json::from_str::<Manifest>(m).ok()).map(|m| m.n).unwrap_or(0)
}

/// For programs that were installed by hand: they count as newer than every release so far.
pub fn mark_installed_by_hand(programs: &Path) -> Result<()> {
    std::fs::write(programs.join(INSTALLED), serde_json::json!({ "n": crate::now(), "v": env!("CARGO_PKG_VERSION"), "by": "hand" }).to_string())?;
    Ok(())
}

// ── Making a release ──────────────────────────────────────────────────────────

pub fn key_path() -> PathBuf {
    PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()).join(".karst").join("release.key")
}

/// Makes the release key. The private half goes into the person's own folder and nowhere
/// else; the public half is what the programs are built with.
pub fn keygen() -> Result<String> {
    let path = key_path();
    if path.exists() {
        bail!("there is a release key already: {}", path.display());
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    let key = SigningKey::random(&mut rand::rngs::OsRng);
    std::fs::write(&path, hex::encode(key.to_bytes()))?;
    Ok(B64.encode(key.verifying_key().to_encoded_point(false).as_bytes()))
}

/// The public half of the release key in the person's folder.
pub fn public_half() -> Result<String> {
    let key = std::fs::read_to_string(key_path()).map_err(|_| anyhow!("there is no release key yet: karst release keygen"))?;
    let key = SigningKey::from_slice(&hex::decode(key.trim())?).map_err(|e| anyhow!("bad release key: {e}"))?;
    Ok(B64.encode(key.verifying_key().to_encoded_point(false).as_bytes()))
}

/// Reads the programs in `dir`, and gives the signed manifest and every part by its hash.
pub fn make(dir: &Path, target: &str) -> Result<(String, Vec<(String, Vec<u8>)>)> {
    let programs = programs_of(target).ok_or_else(|| anyhow!("there are no releases for {target}"))?;
    let key = std::fs::read_to_string(key_path()).map_err(|_| anyhow!("there is no release key yet: karst release keygen"))?;
    let key = SigningKey::from_slice(&hex::decode(key.trim())?).map_err(|e| anyhow!("bad release key: {e}"))?;
    let public = key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
    if release_pub().as_deref() != Some(&public[..]) {
        bail!("these programs were not built with this release key: put its public half in host/release-key.pub and build again");
    }
    let mut files = Vec::new();
    let mut parts = Vec::new();
    if target == "windows-x64" {
        make_support(dir)?;
    }
    for &name in programs {
        let data = std::fs::read(dir.join(name)).map_err(|e| anyhow!("{name}: {e}"))?;
        let mut hashes = Vec::new();
        for chunk in data.chunks(PART) {
            hashes.push(sha(chunk));
            parts.push((sha(chunk), chunk.to_vec()));
        }
        files.push(FileEntry { name: name.to_string(), size: data.len() as u64, sha256: sha(&data), parts: hashes });
    }
    let m = serde_json::to_string(&Manifest { v: env!("CARGO_PKG_VERSION").into(), n: crate::now(), os: target.into(), files })?;
    let envelope = serde_json::to_string(&Envelope { sig: sign(&key, &signed_text(&m)), m })?;
    Ok((envelope, parts))
}

// ── Talking to the server ─────────────────────────────────────────────────────

pub fn get_text(url: &str) -> Result<Option<String>> {
    match ureq::get(url).call() {
        Ok(mut r) => Ok(Some(r.body_mut().read_to_string()?)),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn get_part(base: &str, hash: &str) -> Result<Vec<u8>> {
    let data = ureq::get(&format!("{base}/v1/update/part/{hash}")).call()?.body_mut().with_config().limit(PART as u64 + 1).read_to_vec()?;
    if sha(&data) != hash {
        bail!("a part of the release arrived damaged");
    }
    Ok(data)
}

/// The newest release the server has, checked. None when there is none.
pub fn latest(base: &str) -> Result<Option<(String, Manifest)>> {
    // No relay, no releases.
    if base.is_empty() {
        return Ok(None);
    }
    let Some(envelope) = get_text(&format!("{base}/v1/update/{}", target()))? else { return Ok(None) };
    let m = open(&envelope)?;
    Ok(Some((envelope, m)))
}

// ── Where releases come from ──────────────────────────────────────────────────

/// The project's releases on GitHub. A fork that publishes its own names its own place here,
/// or in KARST_RELEASES when building.
pub const RELEASES: &str = match option_env!("KARST_RELEASES") {
    Some(place) => place,
    None => "https://github.com/cvandend/karst/releases",
};

/// KARST_RELEASES at run time is for trying updates out against another place. It is no way
/// in for a stranger: a release still has to carry the release key's signature.
fn releases() -> String {
    std::env::var("KARST_RELEASES").unwrap_or_else(|_| RELEASES.to_string()).trim_end_matches('/').to_string()
}

/// The name of a release's list among the files of a GitHub release.
pub fn list_name(target: &str) -> String {
    format!("karst-{target}.json")
}

/// The name of one program there. Windows and the Mac both have a karstd, so each says whose it is.
pub fn file_name(target: &str, name: &str) -> String {
    format!("{target}-{name}")
}

/// A release can be at the project's page on GitHub, and at the computer's own relay for
/// someone who publishes their own builds there.
pub enum Source {
    Project,
    Relay(String),
}

pub struct Found {
    pub source: Source,
    pub envelope: String,
    pub m: Manifest,
}

/// The newest release for this computer, wherever it is. A list that is not signed with this
/// Karst's release key counts as no release at all: that is how a self-built Karst passes
/// over the project's releases.
pub fn newest(server: &str) -> Result<Option<Found>> {
    let project = get_text(&format!("{}/latest/download/{}", releases(), list_name(target()))).map(|text| {
        text.and_then(|envelope| open(&envelope).ok().map(|m| Found { source: Source::Project, envelope, m }))
    });
    let base = http_base(server);
    let relay = latest(&base).map(|found| found.map(|(envelope, m)| Found { source: Source::Relay(base.clone()), envelope, m }));
    match (project, relay) {
        (Ok(a), Ok(b)) => Ok(match (a, b) {
            (Some(a), Some(b)) => Some(if b.m.n > a.m.n { b } else { a }),
            (a, b) => a.or(b),
        }),
        // One place that cannot be reached does not stand in the way of the other.
        (Ok(Some(a)), Err(_)) => Ok(Some(a)),
        (Err(_), Ok(Some(b))) => Ok(Some(b)),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}

/// Fetches one program of a release and checks it against the signed list.
pub fn get_file(found: &Found, f: &FileEntry) -> Result<Vec<u8>> {
    let data = match &found.source {
        Source::Project => {
            let url = format!("{}/download/v{}/{}", releases(), found.m.v, file_name(&found.m.os, &f.name));
            ureq::get(&url).call()?.body_mut().with_config().limit(f.size + 1).read_to_vec()?
        }
        Source::Relay(base) => {
            let mut data = Vec::with_capacity(f.size as usize);
            for hash in &f.parts {
                data.extend_from_slice(&get_part(base, hash)?);
            }
            data
        }
    };
    if data.len() as u64 != f.size || sha(&data) != f.sha256 {
        bail!("{} of the release arrived damaged", f.name);
    }
    Ok(data)
}

/// Writes a release as the files of a GitHub release: the signed list, and each program.
pub fn write_files(dir: &Path, target: &str, out: &Path) -> Result<Manifest> {
    let (envelope, _) = make(dir, target)?;
    let m = open_for(&envelope, target)?;
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(list_name(target)), &envelope)?;
    for f in &m.files {
        std::fs::copy(dir.join(&f.name), out.join(file_name(target, &f.name))).map_err(|e| anyhow!("{}: {e}", f.name))?;
    }
    Ok(m)
}

/// Reads such files back, as what a relay takes: the signed list and every part by its hash.
pub fn read_files(out: &Path, target: &str) -> Result<(String, Vec<(String, Vec<u8>)>)> {
    let envelope = std::fs::read_to_string(out.join(list_name(target))).map_err(|e| anyhow!("{}: {e}", list_name(target)))?;
    let m = open_for(&envelope, target)?;
    let mut parts = Vec::new();
    for f in &m.files {
        let data = std::fs::read(out.join(file_name(target, &f.name))).map_err(|e| anyhow!("{}: {e}", f.name))?;
        if sha(&data) != f.sha256 {
            bail!("{} is not the file the list was made for", f.name);
        }
        for chunk in data.chunks(PART) {
            parts.push((sha(chunk), chunk.to_vec()));
        }
    }
    Ok((envelope, parts))
}

/// For someone who asks at the computer whether there is a newer Karst: whether there is one,
/// and a sentence to show. `dir` is where this Karst keeps what it has installed.
pub fn check(dir: &Path) -> (bool, String) {
    let server = crate::load_state().map(|s| s.server).unwrap_or_default();
    let skipped: Vec<u64> = std::fs::read_to_string(dir.join("update-skip.txt")).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect();
    match newest(&server).map(|found| found.map(|f| f.m)) {
        Ok(Some(m)) if m.n > installed(dir) && !skipped.contains(&m.n) => {
            (true, format!("Karst v{} is available. It will install itself in a minute or two, as soon as no phone is connected.", m.v))
        }
        Ok(_) => (false, format!("You have the latest Karst (v{}).", env!("CARGO_PKG_VERSION"))),
        Err(_) => (false, "Karst couldn't check for updates right now. Please try again later.".to_string()),
    }
}

/// Puts a release on the server. The server checks the signature and every part itself.
pub fn publish(base: &str, target: &str, envelope: &str, parts: &[(String, Vec<u8>)]) -> Result<()> {
    let say = |e: ureq::Error| anyhow!("the server did not take it: {e}");
    ureq::put(&format!("{base}/v1/update/{target}")).send(envelope.as_bytes()).map_err(say)?;
    for (hash, data) in parts {
        ureq::put(&format!("{base}/v1/update/part/{hash}")).send(&data[..]).map_err(say)?;
    }
    ureq::post(&format!("{base}/v1/update/{target}/live")).send_empty().map_err(say)?;
    Ok(())
}
