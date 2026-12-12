//! The Windows half of the restart: which instance runs from the `run/` copy, how
//! to ask its window to close, and how to start the successor so it outlives
//! this helper.
//!
//! A dozen kernel32/user32 calls rather than a dependency per feature: the
//! helper is fired by a dying process, so everything it needs must already be
//! in the binary it was started from.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, FALSE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Console::GetConsoleProcessList;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};

/// How many processes share this console. `1` means this helper owns it alone,
/// which is what starting it by double-click in Explorer produces; `0` means
/// there is no console at all (spawned detached, as the app's agent does), and a
/// number above 1 means something else attached to ours.
pub fn owns_console() -> bool {
    let mut pids = [0u32; 4];
    // SAFETY: a valid buffer and its real length.
    let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
    n == 1
}

/// `SYNCHRONIZE` for a process handle. windows-sys 0.59 only publishes it as a
/// file-access right, so it is spelled out here the way `core::proc` spells out
/// `CREATE_NO_WINDOW` - a documented constant, not a guess.
const SYNCHRONIZE: u32 = 0x0010_0000;

/// Compare paths the way the OS does: case-insensitive, either separator.
/// Canonicalising both sides is what makes `C:\...` and `c:\...\target\..\run`
/// the same file, which matters because the request path comes from the agent.
fn same_path(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| match std::fs::canonicalize(p) {
        Ok(c) => c.to_string_lossy().to_lowercase(),
        Err(_) => p.to_string_lossy().to_lowercase().replace('/', "\\"),
    };
    key(a) == key(b)
}

fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 4096];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == FALSE {
            return None;
        }
        String::from_utf16(&buf[..len as usize])
            .ok()
            .map(PathBuf::from)
    }
}

/// Every process whose image is exactly `exe`. Matching the full path is the
/// point: an instance of some other build with the same file name is the user's,
/// and closing it would be the worst thing this helper could do.
pub fn instances(exe: &Path) -> Vec<u32> {
    let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot, &mut entry) != FALSE {
            loop {
                let pid = entry.th32ProcessID;
                let text = String::from_utf16_lossy(&entry.szExeFile);
                let named = text.trim_end_matches('\0').to_lowercase();
                // Name first: it is in the snapshot already, and only the few
                // processes that share the name cost a handle each.
                if pid > 4
                    && Some(named.as_str()) == name.as_deref()
                    && image_path(pid).is_some_and(|p| same_path(&p, exe))
                {
                    found.push(pid);
                }
                if Process32NextW(snapshot, &mut entry) == FALSE {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
    }
    found.sort_unstable();
    found
}

/// `WM_CLOSE` to every visible top-level window of one process - what
/// `CloseMainWindow` did in the PowerShell version, and what the app's own
/// `CloseRequested` handler expects: the WAL checkpoints, lifecycle logs its
/// exit, and the successor opens the same database cleanly.
unsafe extern "system" fn post_close(window: HWND, target: LPARAM) -> BOOL {
    // SAFETY: `EnumWindows` calls this only with a window handle that is live for
    // the duration of the enumeration, and with the LPARAM the caller passed —
    // which is the pid we are looking for, never a pointer to dereference.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, &mut pid);
        if pid == target as u32 && IsWindowVisible(window) != FALSE {
            PostMessageW(window, WM_CLOSE, 0, 0);
        }
        1
    }
}

/// Ask, wait, then stop. `Ok(true)` means the window ignored the request and
/// had to be stopped hard; `Ok(false)` covers both a graceful exit and a pid
/// that was not running any more.
pub fn close_window(pid: u32, soft: Duration, hard: Duration) -> Result<bool, String> {
    let handle = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        return Ok(false);
    }
    let forced = unsafe {
        EnumWindows(Some(post_close), pid as LPARAM);
        let graceful = WaitForSingleObject(handle, soft.as_millis() as u32) != WAIT_TIMEOUT;
        if graceful {
            false
        } else {
            let stopped = TerminateProcess(handle, 1) != FALSE;
            WaitForSingleObject(handle, hard.as_millis() as u32);
            if !stopped {
                CloseHandle(handle);
                return Err(format!("pid {pid} could not be closed or stopped"));
            }
            true
        }
    };
    unsafe { CloseHandle(handle) };
    Ok(forced)
}

/// Still running? `WAIT_TIMEOUT` on a zero-length wait means "not signalled",
/// i.e. the process is alive.
pub fn alive(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let state = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        state == WAIT_TIMEOUT
    }
}

/// Start the successor so nothing can take it down with us: no console (it owns
/// its own window), a new process group, and out of this job when the job
/// allows it. Breakaway is tried first and dropped silently when the job forbids
/// it - refusing to start over a flag would be a worse outcome than inheriting
/// a job that this app does not create anyway.
pub fn start_detached(exe: &Path) -> Result<u32, String> {
    use std::os::windows::process::CommandExt;
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // A fresh Command per attempt: the flags are what changes between them, and
    // building it twice is clearer than mutating one and hoping `spawn` takes a
    // snapshot of it.
    let build = || {
        let mut cmd = std::process::Command::new(exe);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        cmd
    };
    let mut last = String::from("no creation flags attempted");
    for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
        match build().creation_flags(flags).spawn() {
            Ok(child) => return Ok(child.id()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}
