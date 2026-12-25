//! Running as a Windows service.
//!
//! A service lives in a session of its own, without a screen. So the service itself does very
//! little: it starts a second karstd, the worker, inside the session that owns the screen and
//! keyboard, with the rights of the system. That is what lets the worker show and type on the
//! sign-in screen and on permission prompts. When the worker ends, or another session takes
//! the screen over (sign out, switch user), the service starts a new one.
//!
//!   karstd service            what the service manager runs
//!   karstd worker             what the service starts in the console session
//!   karstd on-desktop CMD...  runs CMD on the desktop that is showing right now

use anyhow::{bail, Result};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::StationsAndDesktops::*;
use windows_sys::Win32::System::Threading::*;

pub const NAME: &str = "Karst";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Puts an argument between quotes when it needs them.
fn quote(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '\t', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

// ── The desktop that is showing ───────────────────────────────────────────────

/// The name of the desktop that has the screen and keyboard now: "Default" in normal use,
/// "Winlogon" for the sign-in screen, the lock screen and permission prompts.
pub fn input_desktop() -> Option<String> {
    unsafe {
        let desk = OpenInputDesktop(0, 0, 0x0001 /* DESKTOP_READOBJECTS */);
        if desk.is_null() {
            return None;
        }
        let mut buf = [0u16; 128];
        let mut need = 0;
        let ok = GetUserObjectInformationW(desk, UOI_NAME, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32, &mut need);
        CloseDesktop(desk);
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// A job that takes its processes along when its handle closes, so that nothing started
/// from here stays behind.
unsafe fn kill_on_close_job() -> HANDLE {
    let job = CreateJobObjectW(null(), null());
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const c_void,
        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    );
    job
}

/// Makes everything this process starts end together with it, however it ends. Without this
/// a karstd that is stopped the hard way leaves its ffmpeg running.
pub fn die_together() {
    unsafe {
        let job = kill_on_close_job();
        // The handle is never closed: Windows closes it when the process is gone.
        AssignProcessToJobObject(job, GetCurrentProcess());
    }
}

/// `karstd on-desktop CMD ARGS...`: runs a program on the desktop that is showing now and
/// waits for it. A program can only capture the desktop it was started on, and Windows gives
/// a new program its parent's desktop unless told otherwise.
pub fn on_desktop(args: &[String]) -> ! {
    let code = unsafe {
        let desktop = wide(&format!("winsta0\\{}", input_desktop().unwrap_or_else(|| "Default".into())));
        let mut line = wide(&args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_ptr() as *mut u16;
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = null_mut();
        si.hStdOutput = null_mut();
        si.hStdError = GetStdHandle(STD_ERROR_HANDLE);
        let mut pi: PROCESS_INFORMATION = zeroed();
        let job = kill_on_close_job();
        if CreateProcessW(null(), line.as_mut_ptr(), null(), null(), 1, CREATE_NO_WINDOW | CREATE_SUSPENDED, null(), null(), &si, &mut pi) == 0 {
            eprintln!("{} could not be started: {}", args.first().map(String::as_str).unwrap_or(""), std::io::Error::last_os_error());
            std::process::exit(127);
        }
        AssignProcessToJobObject(job, pi.hProcess);
        ResumeThread(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(pi.hProcess, &mut code);
        code
    };
    std::process::exit(code as i32)
}

// ── The service ───────────────────────────────────────────────────────────────

static STATUS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static STOP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

fn report(state: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 5000,
    };
    unsafe { SetServiceStatus(STATUS.load(Ordering::Relaxed), &status) };
}

unsafe extern "system" fn control(code: u32, _kind: u32, _data: *mut c_void, _ctx: *mut c_void) -> u32 {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        report(SERVICE_STOP_PENDING);
        SetEvent(STOP.load(Ordering::Relaxed));
    }
    NO_ERROR
}

struct Worker {
    process: HANDLE,
    job: HANDLE,
    session: u32,
}

impl Worker {
    fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }
    fn stop(self) {
        unsafe {
            TerminateJobObject(self.job, 0);
            CloseHandle(self.job);
            CloseHandle(self.process);
        }
    }
}

/// The log of the worker. The file is opened so that the worker can inherit it.
fn open_log() -> Result<std::fs::File> {
    // The log has its own folder, which everyone on this computer may read; the key has not.
    let dir = karst::data_dir().join("logs");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("karstd.log");
    if std::fs::metadata(&path).map(|m| m.len() > 2 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("karstd.old.log"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    unsafe { SetHandleInformation(file.as_raw_handle() as HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    Ok(file)
}

/// Starts `karstd worker` in the given session, as the system.
unsafe fn start_worker(session: u32) -> Result<Worker> {
    let log = open_log()?;
    let mut own: HANDLE = null_mut();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) == 0 {
        bail!("own token: {}", std::io::Error::last_os_error());
    }
    let mut token: HANDLE = null_mut();
    let ok = DuplicateTokenEx(own, 0x0200_0000 /* MAXIMUM_ALLOWED */, null(), SecurityIdentification, TokenPrimary, &mut token);
    CloseHandle(own);
    if ok == 0 {
        bail!("copy of the token: {}", std::io::Error::last_os_error());
    }
    if SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const c_void, 4) == 0 {
        let err = std::io::Error::last_os_error();
        CloseHandle(token);
        bail!("session of the token: {err}");
    }
    let exe = std::env::current_exe()?;
    let mut line = wide(&format!("{} worker", quote(&exe.to_string_lossy())));
    let desktop = wide("winsta0\\Default");
    let mut si: STARTUPINFOW = zeroed();
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.lpDesktop = desktop.as_ptr() as *mut u16;
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = log.as_raw_handle() as HANDLE;
    si.hStdError = log.as_raw_handle() as HANDLE;
    let mut pi: PROCESS_INFORMATION = zeroed();
    let job = kill_on_close_job();
    let ok = CreateProcessAsUserW(token, null(), line.as_mut_ptr(), null(), null(), 1, CREATE_NO_WINDOW | CREATE_SUSPENDED, null(), null(), &si, &mut pi);
    let err = std::io::Error::last_os_error();
    CloseHandle(token);
    if ok == 0 {
        CloseHandle(job);
        bail!("worker: {err}");
    }
    AssignProcessToJobObject(job, pi.hProcess);
    ResumeThread(pi.hThread);
    CloseHandle(pi.hThread);
    Ok(Worker { process: pi.hProcess, job, session })
}

fn note(text: &str) {
    use std::io::Write;
    if let Ok(mut log) = open_log() {
        let s = karst::now();
        let _ = writeln!(log, "{:02}:{:02}:{:02}Z service: {text}", s / 3600 % 24, s / 60 % 60, s % 60);
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(NAME);
    STATUS.store(RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), null_mut()), Ordering::Relaxed);
    let stop = CreateEventW(null(), 1, 0, null());
    STOP.store(stop, Ordering::Relaxed);
    report(SERVICE_RUNNING);
    note("started");

    let sas_name = wide(crate::guard::SAS_EVENT);
    let sas = CreateEventW(null(), 0, 0, sas_name.as_ptr());
    // Updates: see update.rs. A release that was just put in place is on trial until the
    // worker has come online with it.
    use crate::update;
    let busy = update::make_event(update::BUSY, true);
    let online = update::make_event(update::ONLINE, true);
    let look_now = update::make_event(update::NOW, false);
    let mut on_trial = update::on_trial(note);
    let started = std::time::Instant::now();
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    update::watch(ready.clone(), look_now, note);
    let mut worker: Option<Worker> = None;
    let mut failed = false;
    loop {
        // 0xFFFFFFFF while Windows is between two sessions.
        let session = WTSGetActiveConsoleSessionId();
        if let Some(w) = worker.take_if(|w| !w.running() || (session != u32::MAX && w.session != session)) {
            w.stop();
        }
        if on_trial {
            if update::is_set(online) {
                update::works(note);
                on_trial = false;
            } else if started.elapsed().as_secs() > 180 {
                if let Some(w) = worker.take() {
                    w.stop();
                }
                update::roll_back(note, "it did not come online");
            }
        } else if ready.load(Ordering::Relaxed) && !update::is_set(busy) {
            if let Some(w) = worker.take() {
                w.stop();
            }
            match update::install() {
                Ok(m) => {
                    note(&format!("release {} is in place, starting again", m.v));
                    // Ending without a word makes Windows start the service again, and that
                    // is then the new program.
                    std::process::exit(1);
                }
                Err(e) => {
                    note(&format!("the release could not be put in place: {e:#}"));
                    ready.store(false, Ordering::Relaxed);
                }
            }
        }
        if worker.is_none() && session != u32::MAX {
            // What a worker that ended badly left raised does not count for the next one.
            ResetEvent(busy);
            ResetEvent(online);
            match start_worker(session) {
                Ok(w) => {
                    note(&format!("worker started in session {session}"));
                    worker = Some(w);
                    failed = false;
                }
                Err(e) => {
                    if !failed {
                        note(&format!("the worker could not be started: {e:#}"));
                    }
                    failed = true;
                }
            }
        }
        let begun = std::time::Instant::now();
        let mut stopping = false;
        while begun.elapsed().as_millis() < 2000 {
            let handles = [stop, sas];
            let count = if sas.is_null() { 1 } else { 2 };
            match WaitForMultipleObjects(count, handles.as_ptr(), 0, 500) {
                WAIT_TIMEOUT => {}
                // The worker asked for Ctrl+Alt+Del.
                r if r == WAIT_OBJECT_0 + 1 => crate::guard::send_sas(),
                _ => {
                    stopping = true;
                    break;
                }
            }
        }
        if stopping {
            break;
        }
    }
    if let Some(w) = worker {
        w.stop();
    }
    note("stopped");
    report(SERVICE_STOPPED);
}

/// `karstd service`: hands this process to the service manager. Fails when started by hand.
pub fn run() -> Result<()> {
    let mut name = wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        bail!("this is for the Windows service manager: use `karst service install` ({})", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Who may talk to karstd on this computer: the system, administrators, whoever started it,
/// and the person signed in at the screen. Not other accounts and not the network.
pub fn pipe_security() -> SECURITY_ATTRIBUTES {
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    static DESCRIPTOR: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let descriptor = *DESCRIPTOR.get_or_init(|| unsafe {
        let text = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;IU)(D;;GA;;;NU)");
        let mut sd = null_mut();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), 1, &mut sd, null_mut());
        sd as usize
    });
    SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor as *mut c_void, bInheritHandle: 0 }
}
