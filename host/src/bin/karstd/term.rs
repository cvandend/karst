//! Terminals: a shell on this computer, shown on a paired device.
//!
//! A terminal belongs to its service, not to the device that looks at it. It is started when
//! a device first opens the service and stays when that device goes away: the next one to open
//! it gets what was last on the screen and goes on from there. It ends when its program ends,
//! when a device asks for that, or when the service is taken off the list.
//!
//! The shell itself is run by a second karstd, the terminal's host (`karstd term`), which
//! owns the pseudo-terminal. That keeps one thing true everywhere: the shell belongs to the
//! person at the computer. As a Windows service karstd has the rights of the system, so there
//! the host is started with the token of whoever is signed in.
//!
//!   karstd → host   frames: one byte for the kind, four for the length, then that many bytes
//!                     0  keys for the program
//!                     1  the size: columns and rows, two bytes each
//!   host → karstd   what the program writes, as it comes

use super::*;
use bytes::Bytes;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use tokio::sync::broadcast;

/// How much of what a terminal wrote is kept for the next device to see.
const KEPT: usize = 192 * 1024;
/// How many terminals may run at once.
const MOST: usize = 16;

enum In {
    Keys(Vec<u8>),
    Size(u16, u16),
    /// The size once more, so that the program draws its screen again.
    Redraw,
    Kill,
}

struct Kept {
    bytes: VecDeque<u8>,
    done: bool,
}

pub struct Term {
    to_host: Mutex<std::sync::mpsc::Sender<In>>,
    out: broadcast::Sender<Bytes>,
    kept: Mutex<Kept>,
}

static TERMS: std::sync::LazyLock<Mutex<HashMap<String, Arc<Term>>>> = std::sync::LazyLock::new(Default::default);

impl Term {
    fn tell(&self, what: In) {
        let _ = self.to_host.lock().unwrap().send(what);
    }
    pub fn keys(&self, bytes: &[u8]) {
        self.tell(In::Keys(bytes.to_vec()));
    }
    pub fn size(&self, cols: u16, rows: u16) {
        self.tell(In::Size(cols, rows));
    }
    pub fn redraw(&self) {
        self.tell(In::Redraw);
    }
    pub fn kill(&self) {
        self.tell(In::Kill);
    }
}

fn sane(n: u64, least: u16, most: u16, usual: u16) -> u16 {
    if n == 0 {
        usual
    } else {
        (n.min(most as u64) as u16).max(least)
    }
}

/// The size a device asks for, kept within what a terminal can be.
pub fn size_of(v: &Value) -> (u16, u16) {
    (sane(v["cols"].as_u64().unwrap_or(0), 20, 500, 80), sane(v["rows"].as_u64().unwrap_or(0), 5, 200, 24))
}

/// Ends the terminals whose service is no longer on the list.
pub fn keep_only(ids: &[String]) {
    let gone: Vec<Arc<Term>> = {
        let terms = TERMS.lock().unwrap();
        terms.iter().filter(|(id, _)| !ids.contains(id)).map(|(_, t)| t.clone()).collect()
    };
    for term in gone {
        term.kill();
    }
}

/// The service's terminal, started when there is none: what it wrote so far and what it
/// writes from now on. An empty piece on that line means the terminal has ended.
pub fn attach(id: &str, name: &str, spec: &TerminalSpec, cols: u16, rows: u16) -> Result<(Arc<Term>, Vec<u8>, broadcast::Receiver<Bytes>), &'static str> {
    let mut terms = TERMS.lock().unwrap();
    if let Some(term) = terms.get(id) {
        let kept = term.kept.lock().unwrap();
        if !kept.done {
            let seen: Vec<u8> = kept.bytes.iter().copied().collect();
            let out = term.out.subscribe();
            drop(kept);
            term.size(cols, rows);
            return Ok((term.clone(), seen, out));
        }
    }
    if terms.len() >= MOST {
        return Err("busy");
    }
    let (to_host, from_karstd) = std::sync::mpsc::channel::<In>();
    let (mut stdin, mut stdout) = start_host(spec, cols, rows)?;
    let (out, first) = broadcast::channel::<Bytes>(512);
    let term = Arc::new(Term { to_host: Mutex::new(to_host), out, kept: Mutex::new(Kept { bytes: VecDeque::new(), done: false }) });
    log!("services: {name}: terminal started");

    // What the program writes: kept, and passed on to whoever is looking.
    {
        let (term, id, name) = (term.clone(), id.to_string(), name.to_string());
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 8192];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut kept = term.kept.lock().unwrap();
                        kept.bytes.extend(&buf[..n]);
                        let over = kept.bytes.len().saturating_sub(KEPT);
                        kept.bytes.drain(..over);
                        let _ = term.out.send(Bytes::copy_from_slice(&buf[..n]));
                    }
                }
            }
            term.kept.lock().unwrap().done = true;
            let _ = term.out.send(Bytes::new());
            let mut terms = TERMS.lock().unwrap();
            if terms.get(&id).is_some_and(|t| Arc::ptr_eq(t, &term)) {
                terms.remove(&id);
            }
            log!("services: {name}: terminal ended");
        });
    }
    // What the devices type and how large they show it. Closing the line to the host ends it.
    std::thread::spawn(move || {
        let (mut cols, mut rows) = (cols, rows);
        let mut frame = |kind: u8, body: &[u8]| -> bool {
            let mut all = Vec::with_capacity(5 + body.len());
            all.push(kind);
            all.extend((body.len() as u32).to_le_bytes());
            all.extend(body);
            stdin.write_all(&all).and_then(|_| stdin.flush()).is_ok()
        };
        let size = |c: u16, r: u16| [c.to_le_bytes(), r.to_le_bytes()].concat();
        while let Ok(what) = from_karstd.recv() {
            let ok = match what {
                In::Keys(bytes) => frame(0, &bytes),
                In::Size(c, r) => {
                    let changed = (c, r) != (cols, rows);
                    (cols, rows) = (c, r);
                    !changed || frame(1, &size(c, r))
                }
                In::Redraw => {
                    let ok = frame(1, &size(cols, rows.saturating_sub(1).max(2)));
                    std::thread::sleep(Duration::from_millis(60));
                    ok && frame(1, &size(cols, rows))
                }
                In::Kill => false,
            };
            if !ok {
                break;
            }
        }
    });

    terms.insert(id.to_string(), term.clone());
    Ok((term, Vec::new(), first))
}

type Lines = (Box<dyn Write + Send>, Box<dyn Read + Send>);

fn host_line(spec: &TerminalSpec, cols: u16, rows: u16) -> Vec<String> {
    // The folder and the command travel in a form that no command line can break.
    vec!["term".into(), cols.to_string(), rows.to_string(), format!("-{}", hex::encode(&spec.dir)), format!("-{}", hex::encode(&spec.cmd))]
}

fn start_host(spec: &TerminalSpec, cols: u16, rows: u16) -> Result<Lines, &'static str> {
    let exe = std::env::current_exe().map_err(|_| "unreachable")?;
    let args = host_line(spec, cols, rows);
    #[cfg(windows)]
    if input::following() {
        return unsafe { as_user::start(&exe, &args) };
    }
    let mut command = std::process::Command::new(exe);
    command.args(&args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */);
    }
    let mut child = command.spawn().map_err(|e| {
        log!("services: the terminal could not be started: {e}");
        "unreachable"
    })?;
    let (stdin, stdout) = (child.stdin.take().ok_or("unreachable")?, child.stdout.take().ok_or("unreachable")?);
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok((Box::new(stdin), Box::new(stdout)))
}

/// Starting the terminal's host as the person who is signed in, from a service.
#[cfg(windows)]
mod as_user {
    use super::Lines;
    use std::fs::File;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::FromRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    use windows_sys::Win32::System::Threading::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub unsafe fn start(exe: &std::path::Path, args: &[String]) -> Result<Lines, &'static str> {
        let mut token: HANDLE = null_mut();
        if WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token) == 0 {
            // Nobody is signed in: there is nobody whose shell this could be.
            return Err("nobody");
        }
        let inherit = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: null_mut(), bInheritHandle: 1 };
        let (mut in_read, mut in_write, mut out_read, mut out_write): (HANDLE, HANDLE, HANDLE, HANDLE) = (null_mut(), null_mut(), null_mut(), null_mut());
        if CreatePipe(&mut in_read, &mut in_write, &inherit, 0) == 0 || CreatePipe(&mut out_read, &mut out_write, &inherit, 0) == 0 {
            CloseHandle(token);
            return Err("unreachable");
        }
        // This end of each pipe stays here.
        SetHandleInformation(in_write, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(out_read, HANDLE_FLAG_INHERIT, 0);
        let mut env: *mut core::ffi::c_void = null_mut();
        CreateEnvironmentBlock(&mut env, token, 0);
        let mut line = wide(&format!("\"{}\" {}", exe.display(), args.join(" ")));
        let mut desktop = wide("winsta0\\default");
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = in_read;
        si.hStdOutput = out_write;
        si.hStdError = null_mut();
        let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessAsUserW(token, null(), line.as_mut_ptr(), null(), null(), 1, CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, env, null(), &si, &mut pi);
        let why = GetLastError();
        if !env.is_null() {
            DestroyEnvironmentBlock(env);
        }
        CloseHandle(token);
        CloseHandle(in_read);
        CloseHandle(out_write);
        if ok == 0 {
            CloseHandle(in_write);
            CloseHandle(out_read);
            karst::log!("services: the terminal could not be started for the signed-in user (error {why})");
            return Err("unreachable");
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok((Box::new(File::from_raw_handle(in_write as _)), Box::new(File::from_raw_handle(out_read as _))))
    }
}

// ── The terminal's host ───────────────────────────────────────────────────────

fn unhex(arg: Option<&String>) -> String {
    arg.and_then(|a| a.strip_prefix('-')).and_then(|h| hex::decode(h).ok()).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default()
}

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(Into::into)
}

/// True when a program of this name is somewhere on the PATH.
#[cfg(windows)]
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|dir| dir.join(name).is_file()))
}

/// `karstd term COLS ROWS -FOLDER -COMMAND`: runs the shell in a pseudo-terminal and passes
/// its bytes between there and karstd, until either of the two ends.
pub fn host_main(args: &[String]) -> ! {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    let size = |cols: u16, rows: u16| PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
    let cols = args.first().and_then(|a| a.parse().ok()).unwrap_or(80);
    let rows = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(24);
    let (dir, cmd) = (unhex(args.get(2)), unhex(args.get(3)));

    #[cfg(windows)]
    let mut command = if cmd.is_empty() {
        let mut c = CommandBuilder::new(if on_path("pwsh.exe") { "pwsh.exe" } else { "powershell.exe" });
        c.arg("-NoLogo");
        c
    } else {
        let mut c = CommandBuilder::new("cmd.exe");
        c.args(["/c", &cmd]);
        c
    };
    #[cfg(not(windows))]
    let mut command = {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        let mut c = CommandBuilder::new(&shell);
        if cmd.is_empty() {
            c.arg("-l");
        } else {
            // As the person's own terminal would run it: with what their shell sets up.
            c.args(["-l", "-i", "-c", &cmd]);
        }
        c
    };
    let folder = match dir.as_str() {
        "" => home(),
        d if d == "~" => home(),
        d if d.starts_with("~/") || d.starts_with("~\\") => home().map(|h| h.join(&d[2..])),
        // "C:" alone is not the top of the drive on Windows but wherever this program happens
        // to be on it, which for a service is System32.
        d if cfg!(windows) && d.len() == 2 && d.ends_with(':') => Some(format!("{d}\\").into()),
        d => Some(d.into()),
    };
    if let Some(folder) = folder.filter(|f| f.is_dir()).or_else(home) {
        command.cwd(folder);
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");

    let run = || -> anyhow::Result<()> {
        let pair = native_pty_system().openpty(size(cols, rows))?;
        let mut child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let mut killer = child.clone_killer();
        let mut from_program = pair.master.try_clone_reader()?;
        let mut to_program = pair.master.take_writer()?;
        std::thread::spawn(move || {
            let mut out = std::io::stdout().lock();
            let mut buf = vec![0u8; 8192];
            loop {
                match from_program.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                            break;
                        }
                    }
                }
            }
            std::process::exit(0);
        });
        std::thread::spawn(move || {
            let _ = child.wait();
            // What the program wrote last is still on its way.
            std::thread::sleep(Duration::from_millis(300));
            std::process::exit(0);
        });
        let mut from_karstd = std::io::stdin().lock();
        loop {
            let mut head = [0u8; 5];
            if from_karstd.read_exact(&mut head).is_err() {
                break;
            }
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
            if len > 1 << 20 {
                break;
            }
            let mut body = vec![0u8; len];
            if from_karstd.read_exact(&mut body).is_err() {
                break;
            }
            match head[0] {
                0 => {
                    if to_program.write_all(&body).and_then(|_| to_program.flush()).is_err() {
                        break;
                    }
                }
                1 if body.len() == 4 => {
                    let (c, r) = (u16::from_le_bytes([body[0], body[1]]), u16::from_le_bytes([body[2], body[3]]));
                    let _ = pair.master.resize(size(c.clamp(20, 500), r.clamp(2, 200)));
                }
                _ => {}
            }
        }
        let _ = killer.kill();
        Ok(())
    };
    if let Err(e) = run() {
        // Seen on the device, in the place of the shell.
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(format!("The terminal could not be started: {e}\r\n").as_bytes());
        let _ = out.flush();
        std::process::exit(1);
    }
    std::process::exit(0);
}
