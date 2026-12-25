use super::*;

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
pub enum OrphanDecision {
    Terminate,
    AlreadyExited,
    Mismatch,
}

#[cfg(windows)]
pub fn confirm_orphan_decision(running: bool, expected: u64, observed: u64) -> OrphanDecision {
    if expected == 0 || expected != observed {
        OrphanDecision::Mismatch
    } else if running {
        OrphanDecision::Terminate
    } else {
        OrphanDecision::AlreadyExited
    }
}

#[cfg(windows)]
pub fn terminate_confirmed_process(pid: u32, created: u64) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, WaitForSingleObject,
    };

    // nosemgrep
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(87) {
            return Ok(false);
        }
        return Err(format!(
            "HARNESS_CLEANUP_FAILED: cannot open confirmed orphan {pid}: {error}"
        ));
    }
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    let queried =
        // nosemgrep
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    // nosemgrep
    let state = unsafe { WaitForSingleObject(handle, 0) };
    if queried == 0
        || (state != WAIT_TIMEOUT && state != windows_sys::Win32::Foundation::WAIT_OBJECT_0)
    {
        // nosemgrep
        unsafe { CloseHandle(handle) };
        return Err(format!(
            "HARNESS_CLEANUP_FAILED: cannot verify process {pid}"
        ));
    }
    let observed = u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime);
    let decision = confirm_orphan_decision(state == WAIT_TIMEOUT, created, observed);
    let result = match decision {
        OrphanDecision::Terminate => {
            log::warn!("Terminating confirmed orphan Harness process {pid}");
            terminate_windows_process(pid, handle, kill_pid_tree).map(|()| true)
        }
        OrphanDecision::AlreadyExited => {
            log::warn!("Confirmed orphan Harness process {pid} already exited or is exiting");
            Ok(true)
        }
        OrphanDecision::Mismatch => {
            log::warn!(
                "Skipping orphan Harness process {pid}: creation time mismatch (expected {created}, observed {observed})"
            );
            Ok(false)
        }
    };
    // nosemgrep
    unsafe { CloseHandle(handle) };
    result
}

#[cfg(windows)]
pub fn terminate_windows_process(
    pid: u32,
    handle: windows_sys::Win32::Foundation::HANDLE,
    kill_tree: impl FnOnce(u32),
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
    // nosemgrep
    match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_OBJECT_0 => return Ok(()),
        WAIT_TIMEOUT => {}
        _ => {
            return Err(format!(
                "HARNESS_CLEANUP_FAILED: cannot query process {pid}"
            ));
        }
    }
    kill_tree(pid);
    // nosemgrep
    if unsafe { WaitForSingleObject(handle, 1000) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    // issue #1074：taskkill 失败后只升级已确认的句柄，不重新按裸 PID 打开进程。
    log::warn!("Harness process {pid} survived taskkill; terminating the retained handle");
    let termination_error =
        // nosemgrep
        (unsafe { TerminateProcess(handle, 1) } == 0).then(std::io::Error::last_os_error);
    let terminating = termination_error.as_ref().is_some_and(|error| error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32));
    if terminating {
        log::warn!("Harness process {pid} is already terminating; waiting for it to exit");
    }
    let wait_ms = if terminating { 15000 } else { 5000 };
    // nosemgrep
    if unsafe { WaitForSingleObject(handle, wait_ms) } != WAIT_OBJECT_0 {
        if let Some(error) = termination_error {
            return Err(format!(
                "HARNESS_CLEANUP_FAILED: cannot terminate process {pid}: {error}"
            ));
        }
        return Err(format!(
            "HARNESS_CLEANUP_FAILED: process {pid} did not exit"
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn reclaim_orphan_port(
    ctx: &ProfileCtx,
    dsh_bin: &Path,
    port: u16,
) -> Result<bool, String> {
    use super::super::sweep::port_owner_pid;
    use super::super::utils::is_port_in_use;
    if !is_port_in_use(port) {
        return Ok(true);
    }
    let Some(pid) = port_owner_pid(port) else {
        log::warn!("PORT_OWNER: port={port} pid=unknown ownership=unknown");
        return Ok(false);
    };
    if super::super::instances::all_contexts()
        .iter()
        .any(|other| owned_process_pid(other) == Some(pid))
    {
        return Ok(false);
    }
    let output = match windows_process_snapshot(Some(pid), None) {
        Ok(output) => output,
        Err(error) => {
            log::warn!("PORT_OWNER: port={port} pid={pid} ownership=unknown: {error}");
            return Ok(false);
        }
    };
    let entry = dsh_bin
        .to_str()
        .ok_or("HARNESS_SWEEP_FAILED: invalid entry path")?;
    let targets = orphan_harness_pids(&output, entry, owned_process_pid(ctx));
    log::warn!(
        "PORT_OWNER: port={port} pid={pid} ownership={} process={}",
        if targets.is_empty() {
            "protected-or-unknown"
        } else {
            "confirmed-orphan"
        },
        String::from_utf8_lossy(&output).trim()
    );
    if targets.is_empty() {
        return Ok(!is_port_in_use(port));
    }
    let listener = String::from_utf8_lossy(&output)
        .lines()
        .find_map(|line| serde_json::from_str::<WindowsProcessEntry>(line).ok())
        .ok_or("HARNESS_CLEANUP_FAILED: confirmed listener snapshot missing")?;
    for (root_pid, created) in targets {
        terminate_confirmed_process(root_pid, created)?;
    }
    let terminated = terminate_confirmed_process(listener.pid, listener.created)?;
    if wait_for_port_release(port, PORT_RELEASE_WAIT) {
        return Ok(true);
    }
    if !terminated || port_owner_pid(port) != Some(pid) {
        log::warn!(
            "PORT_OWNER: port={port} ownership changed after orphan check; preserving new listener"
        );
        return Ok(false);
    }
    Err(format!(
        "HARNESS_CLEANUP_FAILED: confirmed orphan listener {pid} did not release port {port}"
    ))
}
