use super::*;

#[cfg(windows)]
pub fn windows_process_snapshot(
    target_pid: Option<u32>,
    core_dir: Option<&str>,
) -> Result<Vec<u8>, String> {
    use std::collections::{HashMap, HashSet};
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let module_name: Vec<_> = "ntdll.dll".encode_utf16().chain(Some(0)).collect();
    // nosemgrep
    let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
    if module.is_null() {
        return Err("HARNESS_SWEEP_FAILED: process query unavailable".to_string());
    }
    // nosemgrep
    let query: QueryProcess = unsafe {
        std::mem::transmute(
            GetProcAddress(module, c"NtQueryInformationProcess".as_ptr().cast())
                .ok_or("HARNESS_SWEEP_FAILED: process query unavailable")?,
        )
    };
    // nosemgrep
    let mut sampled: FILETIME = unsafe { std::mem::zeroed() };
    // Toolhelp 不记录创建时间：快照开始后才创建的 PID 可能已复用旧父链。
    // nosemgrep
    unsafe { GetSystemTimePreciseAsFileTime(&mut sampled) };
    let sampled = u64::from(sampled.dwHighDateTime) << 32 | u64::from(sampled.dwLowDateTime);
    // nosemgrep
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "HARNESS_SWEEP_FAILED: process enumeration failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // nosemgrep
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // nosemgrep
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut processes = HashMap::new();
    // nosemgrep
    let mut present = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    loop {
        if present == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Err(format!(
                    "HARNESS_SWEEP_FAILED: process enumeration failed: {error}"
                ));
            }
            break;
        }
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        processes.insert(
            entry.th32ProcessID,
            (
                entry.th32ParentProcessID,
                WindowsProcessAncestor {
                    pid: entry.th32ProcessID,
                    created: 0,
                    name: String::from_utf16(&entry.szExeFile[..length]).unwrap_or_default(),
                    command_line: None,
                },
            ),
        );
        // nosemgrep
        present = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    // 单 PID 探查只需打开目标进程及其最多 8 层祖先，跳过其余数百个无关进程。
    let query_pids: Option<HashSet<u32>> = target_pid.map(|target| {
        let mut needed = HashSet::with_capacity(9);
        let mut current = target;
        for _ in 0..9 {
            let Some((parent, _)) = processes.get(&current) else {
                break;
            };
            if !needed.insert(current) {
                break;
            }
            current = *parent;
        }
        needed
    });
    let mut cmd_buffer: Vec<usize> = Vec::new();
    for (&pid, (_, process)) in &mut processes {
        if query_pids.as_ref().is_some_and(|set| !set.contains(&pid)) {
            continue;
        }
        // nosemgrep
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process.pid) };
        if handle.is_null() {
            continue;
        }
        // nosemgrep
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        // nosemgrep
        let mut creation: FILETIME = unsafe { std::mem::zeroed() };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        // nosemgrep
        if unsafe {
            GetProcessTimes(
                handle.as_raw_handle(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            continue;
        }
        let created = u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime);
        if created == 0 || created > sampled {
            continue;
        }
        process.created = created;
        let mut needed = 0;
        // nosemgrep
        let status = unsafe {
            query(
                handle.as_raw_handle(),
                60,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if ![0xc0000004u32 as i32, 0xc0000023u32 as i32].contains(&status)
            || (needed as usize) < std::mem::size_of::<WindowsCommandLine>()
            || (needed as usize) > std::mem::size_of::<WindowsCommandLine>() + usize::from(u16::MAX)
        {
            continue;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        if cmd_buffer.len() < words {
            cmd_buffer.resize(words, 0);
        }
        let mut returned = 0;
        // nosemgrep
        if unsafe {
            query(
                handle.as_raw_handle(),
                60,
                cmd_buffer.as_mut_ptr().cast(),
                needed,
                &mut returned,
            )
        } < 0
            || returned > needed
        {
            continue;
        }
        process.command_line = decode_windows_command_line(&cmd_buffer[..words], returned as usize);
    }
    let mut output = Vec::new();
    for (&pid, (parent, process)) in &processes {
        if target_pid.is_some_and(|target| target != pid) {
            continue;
        }
        let Some(command_line) = &process.command_line else {
            continue;
        };
        let mut next = *parent;
        let mut ancestors = Vec::new();
        for _ in 0..8 {
            let Some((parent, ancestor)) = processes.get(&next) else {
                break;
            };
            ancestors.push(ancestor.clone());
            next = *parent;
        }
        let holds_core = target_pid.is_none()
            && pid != std::process::id()
            && core_dir.is_some_and(|core| windows_holds_core(pid, core, query));
        let in_harness_tree = command_line.contains("--no-open")
            || ancestors.iter().any(|ancestor| {
                ancestor
                    .command_line
                    .as_deref()
                    .is_some_and(|command| command.contains("--no-open"))
            });
        if target_pid.is_none() && !in_harness_tree && !holds_core {
            continue;
        }
        let entry = WindowsProcessEntry {
            pid,
            created: process.created,
            command_line: command_line.clone(),
            ancestors,
            ancestors_truncated: processes.contains_key(&next),
            holds_core,
        };
        serde_json::to_writer(&mut output, &entry).map_err(|error| {
            format!("HARNESS_SWEEP_FAILED: process snapshot serialization failed: {error}")
        })?;
        output.push(b'\n');
    }
    Ok(output)
}
