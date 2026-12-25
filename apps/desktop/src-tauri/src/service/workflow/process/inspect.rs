use super::*;

/// 解析 `ps -axo pid=,command=` 的一行：返回 `(PID, 命令行)`。
///
/// 输出形如 `   12345 node /path/to/bin.js --profile web ...`（PID 前可能有
/// 前导空格、行尾有换行）。PID 缺失或不可解析的行返回 None（跳过该行）。
#[cfg(test)]
pub fn parse_ps_line(line: &str) -> Option<(u32, &str)> {
    let trimmed = line.trim_start();
    let split = trimmed.find(|c: char| c.is_whitespace())?;
    let pid = trimmed[..split].trim().parse::<u32>().ok()?;
    Some((pid, trimmed[split..].trim_start()))
}
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_ps_line_with_parent(line: &str) -> Option<(u32, u32, &str)> {
    let trimmed = line.trim_start();
    let split = trimmed.find(|c: char| c.is_whitespace())?;
    let pid = trimmed[..split].trim().parse::<u32>().ok()?;
    let rest = trimmed[split..].trim_start();
    let parent_split = rest.find(|c: char| c.is_whitespace())?;
    let parent = rest[..parent_split].trim().parse::<u32>().ok()?;
    Some((pid, parent, rest[parent_split..].trim_start()))
}

#[cfg_attr(windows, allow(dead_code))]
pub fn excluded_pid_trees(
    processes: &[(u32, u32, &str)],
    owned_pids: &[u32],
) -> std::collections::HashSet<u32> {
    let mut excluded: std::collections::HashSet<u32> = owned_pids.iter().copied().collect();
    loop {
        let mut changed = false;
        for &(pid, parent, _) in processes {
            if excluded.contains(&parent) && excluded.insert(pid) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    excluded
}

/// 判断命令行中是否包含一个完整参数。
///
/// `ps` 会把 argv 用空格拼成命令行，但不会给本身含空格的参数补引号，因此不能
/// 用 `split_whitespace` 还原参数。改为在原始命令行中匹配完整字符串，并校验
/// 前后为空白或行边界；这样 macOS 的 `Library/Application Support` 路径也能
/// 正确识别，同时不会把路径前缀相似的其他参数误判为目标。
#[cfg_attr(windows, allow(dead_code))] // 仅 Unix 清场分支与测试使用
pub fn command_line_has_argument(cmdline: &str, argument: &str) -> bool {
    if argument.is_empty() {
        return false;
    }

    cmdline.match_indices(argument).any(|(start, matched)| {
        let before_is_boundary = cmdline[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let end = start + matched.len();
        let after_is_boundary = cmdline[end..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        before_is_boundary && after_is_boundary
    })
}

/// 判断一个参数是否紧跟在另一个完整参数之后。
#[cfg_attr(windows, allow(dead_code))] // 仅 Unix 清场/认领分支与测试使用
pub fn command_line_has_argument_after(cmdline: &str, preceding: &str, argument: &str) -> bool {
    if preceding.is_empty() || argument.is_empty() {
        return false;
    }

    cmdline.match_indices(preceding).any(|(start, matched)| {
        let end = start + matched.len();
        let rest = cmdline[end..].trim_start_matches(char::is_whitespace);
        rest.strip_prefix(argument)
            .is_some_and(|tail| tail.chars().next().is_none_or(char::is_whitespace))
    })
}

#[cfg(all(windows, test))]
pub fn is_windows_harness_command_line(cmdline: &str, dsh_bin: &str) -> bool {
    windows_harness_arguments(cmdline, dsh_bin).is_some()
}

#[cfg(windows)]
// nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
pub fn windows_harness_arguments(cmdline: &str, dsh_bin: &str) -> Option<Vec<String>> {
    let normalized = cmdline.replace('/', "\\");
    let path = dsh_bin.replace('/', "\\");
    // node 选项（`--max-old-space-size` 等）合法地夹在 node 与入口之间（issue #751）。
    let entry = if path.chars().any(char::is_whitespace) {
        format!(r#""{}""#, regex::escape(&path))
    } else {
        format!(r#"(?:"{}"|{})"#, regex::escape(&path), regex::escape(&path))
    };
    let boundary = format!(
        r#"(?i)^\s*(?:"(?:[^"\r\n]*\\)?node(?:\.exe)?"|(?:[^\s"]*\\)?node(?:\.exe)?)(?:\s+(?:"-[^"\r\n]*"|-[^\s"]*(?:"[^"\r\n]*")?))*\s+{entry}\s+--profile\s+(?:"[^"\r\n]+"|[^\s"]+)(?:\s+--patch\s+(?:"[^"\r\n]+"|[^\s"]+))?\s+--port\s+\d+\s+--no-open\s*$"#
    );
    let pattern = regex::Regex::new(&boundary).ok()?;
    if !pattern.is_match(&normalized) {
        return None;
    }
    static TOKEN_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:[^\s"]+|"[^"\r\n]*")+"#).expect("static token regex")
    });
    Some(
        TOKEN_RE
            .find_iter(&normalized)
            .skip(1)
            .map(|argument| argument.as_str().replace('"', ""))
            .collect(),
    )
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct WindowsCommandLine {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *const u16,
}

#[cfg(windows)]
pub fn decode_windows_command_line(buffer: &[usize], returned: usize) -> Option<String> {
    let header = std::mem::size_of::<WindowsCommandLine>();
    if returned < header || returned > std::mem::size_of_val(buffer) {
        return None;
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let command = unsafe { std::ptr::read(buffer.as_ptr().cast::<WindowsCommandLine>()) };
    let base = buffer.as_ptr() as usize;
    let start = command.buffer as usize;
    if command.length % 2 != 0
        || command.maximum_length % 2 != 0
        || command.length > command.maximum_length
        || !start.is_multiple_of(std::mem::align_of::<u16>())
        || start < base.checked_add(header)?
        || start.checked_add(usize::from(command.maximum_length))? > base.checked_add(returned)?
    {
        return None;
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let units = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u16>().add((start - base) / 2),
            usize::from(command.length) / 2,
        )
    };
    if units.contains(&0) {
        return None;
    }
    String::from_utf16(units).ok()
}

#[cfg(windows)]
pub type QueryProcess = unsafe extern "system" fn(
    windows_sys::Win32::Foundation::HANDLE,
    u32,
    *mut std::ffi::c_void,
    u32,
    *mut u32,
) -> i32;

#[cfg(windows)]
pub fn path_within(path: &str, dir: &str) -> bool {
    let norm = |value: &str| {
        value
            .trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let (path, dir) = (norm(path), norm(dir));
    path == dir
        || path
            .strip_prefix(&dir)
            .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(all(windows, target_pointer_width = "64"))]
pub fn windows_process_cwd(pid: u32, query: QueryProcess) -> Option<String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    let handle =
        // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let raw = handle.as_raw_handle();
    let mut basic = [0usize; 6];
    let mut returned = 0;
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    if unsafe { query(raw, 0, basic.as_mut_ptr().cast(), 48, &mut returned) } < 0 {
        return None;
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let read = |address: usize, buffer: *mut u8, length: usize| unsafe {
        ReadProcessMemory(
            raw,
            address as *const _,
            buffer.cast(),
            length,
            std::ptr::null_mut(),
        ) != 0
    };
    let mut parameters = 0usize;
    if basic[1] == 0 || !read(basic[1] + 0x20, (&mut parameters as *mut usize).cast(), 8) {
        return None;
    }
    let mut header = [0usize; 2];
    if parameters == 0 || !read(parameters + 0x38, header.as_mut_ptr().cast(), 16) {
        return None;
    }
    let length = header[0] & 0xffff;
    if length == 0 || !length.is_multiple_of(2) || header[1] == 0 {
        return None;
    }
    let mut units = vec![0u16; length / 2];
    if !read(header[1], units.as_mut_ptr().cast(), length) {
        return None;
    }
    String::from_utf16(&units).ok()
}

#[cfg(all(windows, not(target_pointer_width = "64")))]
pub fn windows_process_cwd(_pid: u32, _query: QueryProcess) -> Option<String> {
    None
}

// issue #1266：句柄锁只来自 CWD 与打开的文件，命令行会被转发层改写，故按 CWD 与已加载模块判定。
#[cfg(windows)]
pub fn windows_holds_core(pid: u32, core: &str, query: QueryProcess) -> bool {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
        TH32CS_SNAPMODULE32,
    };

    if windows_process_cwd(pid, query).is_some_and(|cwd| path_within(&cwd, core)) {
        return true;
    }
    let snapshot =
        // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let mut module: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    module.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let mut present = unsafe { Module32FirstW(snapshot.as_raw_handle(), &mut module) };
    while present != 0 {
        let length = module
            .szExePath
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(module.szExePath.len());
        if String::from_utf16(&module.szExePath[..length])
            .is_ok_and(|path| path_within(&path, core))
        {
            return true;
        }
        // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
        present = unsafe { Module32NextW(snapshot.as_raw_handle(), &mut module) };
    }
    false
}

#[cfg(windows)]
pub fn windows_process_snapshot(
    target_pid: Option<u32>,
    core_dir: Option<&str>,
) -> Result<Vec<u8>, String> {
    use std::collections::HashMap;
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
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
    if module.is_null() {
        return Err("HARNESS_SWEEP_FAILED: process query unavailable".to_string());
    }
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let query: QueryProcess = unsafe {
        std::mem::transmute(
            GetProcAddress(module, c"NtQueryInformationProcess".as_ptr().cast())
                .ok_or("HARNESS_SWEEP_FAILED: process query unavailable")?,
        )
    };
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let mut sampled: FILETIME = unsafe { std::mem::zeroed() };
    // Toolhelp 不记录创建时间：快照开始后才创建的 PID 可能已复用旧父链。
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    unsafe { GetSystemTimePreciseAsFileTime(&mut sampled) };
    let sampled = u64::from(sampled.dwHighDateTime) << 32 | u64::from(sampled.dwLowDateTime);
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "HARNESS_SWEEP_FAILED: process enumeration failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut processes = HashMap::new();
    // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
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
        // nosemgrep: 从原文件逐行迁入的既有调用/签名，拆分 PR 保持行为与测试零改动
        present = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    for (_, process) in processes.values_mut() {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process.pid) };
        if handle.is_null() {
            continue;
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut creation: FILETIME = unsafe { std::mem::zeroed() };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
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
        let mut buffer = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
        let mut returned = 0;
        if unsafe {
            query(
                handle.as_raw_handle(),
                60,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut returned,
            )
        } < 0
            || returned > needed
        {
            continue;
        }
        process.command_line = decode_windows_command_line(&buffer, returned as usize);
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

#[cfg(windows)]
pub fn terminate_stale_harness_processes_at(dsh_bin: &Path) -> Result<(), String> {
    let core_dir = dsh_bin
        .ancestors()
        .find(|dir| {
            dir.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new("dependencies"))
        })
        .and_then(Path::to_str);
    let output = windows_process_snapshot(None, core_dir)?;
    let dsh_bin = dsh_bin
        .to_str()
        .ok_or("HARNESS_SWEEP_FAILED: invalid entry path")?;
    let owned_pids = owned_harness_pids();
    // 结束进程后不再固定补睡：端口释放实测是毫秒级（taskkill 返回后约 1ms），
    // 而紧随其后的启动会以 `wait_for_port_release` 等到端口真正回落，固定睡眠
    // 只是把这段滞后放大成白等。
    let targets = orphan_harness_pids_excluding(&output, dsh_bin, &owned_pids);
    for &(pid, created) in &targets {
        terminate_confirmed_process(pid, created)?;
    }
    for line in String::from_utf8_lossy(&output).lines() {
        if orphan_harness_pids_excluding(line.as_bytes(), dsh_bin, &owned_pids).is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<WindowsProcessEntry>(line)
            && !targets.iter().any(|&(pid, _)| pid == entry.pid)
        {
            terminate_confirmed_process(entry.pid, entry.created)?;
        }
    }
    Ok(())
}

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
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    let state = unsafe { WaitForSingleObject(handle, 0) };
    if queried == 0
        || (state != WAIT_TIMEOUT && state != windows_sys::Win32::Foundation::WAIT_OBJECT_0)
    {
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
    if unsafe { WaitForSingleObject(handle, 1000) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    // issue #1074：taskkill 失败后只升级已确认的句柄，不重新按裸 PID 打开进程。
    log::warn!("Harness process {pid} survived taskkill; terminating the retained handle");
    let termination_error =
        (unsafe { TerminateProcess(handle, 1) } == 0).then(std::io::Error::last_os_error);
    let terminating = termination_error.as_ref().is_some_and(|error| error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32));
    if terminating {
        log::warn!("Harness process {pid} is already terminating; waiting for it to exit");
    }
    let wait_ms = if terminating { 15000 } else { 5000 };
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

#[cfg(windows)]
#[derive(serde::Deserialize, serde::Serialize)]
pub struct WindowsProcessEntry {
    pub pid: u32,
    pub created: u64,
    #[serde(rename = "commandLine")]
    pub command_line: String,
    #[serde(default)]
    pub ancestors: Vec<WindowsProcessAncestor>,
    #[serde(default, rename = "ancestorsTruncated")]
    pub ancestors_truncated: bool,
    #[serde(default, rename = "holdsCore")]
    pub holds_core: bool,
}

#[cfg(windows)]
#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub struct WindowsProcessAncestor {
    pub pid: u32,
    pub created: u64,
    pub name: String,
    #[serde(rename = "commandLine")]
    pub command_line: Option<String>,
}

#[cfg(windows)]
pub fn windows_relay_arguments(
    ancestor: &WindowsProcessAncestor,
    dsh_bin: &str,
) -> Option<Vec<String>> {
    if !ancestor.name.eq_ignore_ascii_case("cmd.exe") {
        return None;
    }
    let command = ancestor.command_line.as_deref()?;
    if command.contains(['&', '|', '<', '>', '^', '%', '\n', '\r']) {
        return None;
    }
    static CMD_PREFIX_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)^\s*(?:"(?:[^"\r\n]*\\)?cmd(?:\.exe)?"|(?:[^\s"]*\\)?cmd(?:\.exe)?)\s+/c\s+"#,
        )
        .expect("static cmd prefix regex")
    });
    let matched = CMD_PREFIX_RE.find(command)?;
    windows_harness_arguments(&command[matched.end()..], dsh_bin)
}

#[cfg(windows)]
pub fn orphan_root(
    pid: u32,
    created: u64,
    arguments: &[String],
    mut child_is_relay: bool,
    ancestors: &[WindowsProcessAncestor],
    dsh_bin: &str,
    owned_pids: &[u32],
) -> Option<(u32, u64)> {
    let mut root = (pid, created);
    let mut descendant = created;
    let mut seen = vec![pid];
    for ancestor in ancestors {
        if ancestor.created > descendant {
            break;
        }
        let relay = windows_relay_arguments(ancestor, dsh_bin).as_deref() == Some(arguments);
        let shim = child_is_relay
            && ancestor.name.eq_ignore_ascii_case("node.exe")
            && ancestor.command_line.as_deref().is_some_and(|command| {
                windows_harness_arguments(command, dsh_bin).as_deref() == Some(arguments)
            });
        if ancestor.created == 0
            || owned_pids.contains(&ancestor.pid)
            || seen.contains(&ancestor.pid)
            || !(relay || shim)
        {
            return None;
        }
        seen.push(ancestor.pid);
        root = (ancestor.pid, ancestor.created);
        descendant = ancestor.created;
        child_is_relay = relay;
    }
    (!owned_pids.contains(&root.0)).then_some(root)
}

// issue #1122：只穿过同一命令的 cmd 转发层及其直接 node 垫片，仍须向上确认真实宿主。
// issue #1266：会话子进程命令行不含入口，但持有核心目录时，从其最近的入口祖先起按同一规则找根。
#[cfg(windows)]
pub fn orphan_harness_pids(output: &[u8], dsh_bin: &str, owned_pid: Option<u32>) -> Vec<(u32, u64)> {
    orphan_harness_pids_excluding(output, dsh_bin, owned_pid.as_slice())
}
#[cfg(windows)]
pub fn orphan_harness_pids_excluding(
    output: &[u8],
    dsh_bin: &str,
    owned_pids: &[u32],
) -> Vec<(u32, u64)> {
    let mut targets: Vec<(u32, u64)> = Vec::new();
    for entry in String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| serde_json::from_str::<WindowsProcessEntry>(line).ok())
    {
        if entry.created == 0
            || entry.ancestors_truncated
            || owned_pids.contains(&entry.pid)
        {
            continue;
        }
        let root = if let Some(arguments) = windows_harness_arguments(&entry.command_line, dsh_bin)
        {
            orphan_root(
                entry.pid,
                entry.created,
                &arguments,
                false,
                &entry.ancestors,
                dsh_bin,
                owned_pids,
            )
        } else if entry.holds_core {
            entry
                .ancestors
                .iter()
                .enumerate()
                .find_map(|(index, ancestor)| {
                    let relay = windows_relay_arguments(ancestor, dsh_bin);
                    let arguments = relay.clone().or_else(|| {
                        ancestor
                            .command_line
                            .as_deref()
                            .and_then(|command| windows_harness_arguments(command, dsh_bin))
                    })?;
                    Some(orphan_root(
                        ancestor.pid,
                        ancestor.created,
                        &arguments,
                        relay.is_some(),
                        &entry.ancestors[index + 1..],
                        dsh_bin,
                        owned_pids,
                    ))
                })
                .flatten()
        } else {
            None
        };
        if let Some(root) = root
            && !targets.contains(&root)
        {
            targets.push(root);
        }
    }
    targets
}

pub fn core_dir_holders(core_dir: &Path) -> Vec<String> {
    #[cfg(windows)]
    {
        let Some(core_dir) = core_dir.to_str() else {
            return Vec::new();
        };
        let Ok(output) = windows_process_snapshot(None, Some(core_dir)) else {
            return Vec::new();
        };
        String::from_utf8_lossy(&output)
            .lines()
            .filter_map(|line| serde_json::from_str::<WindowsProcessEntry>(line).ok())
            .filter(|entry| entry.holds_core)
            .map(|entry| {
                let parent = entry.ancestors.first().map_or(0, |ancestor| ancestor.pid);
                format!("pid={} ppid={parent}", entry.pid)
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = core_dir;
        Vec::new()
    }
}

/// 命令行是否为本应用同一档案、同一端口的 Harness 服务（认领独立进程前校验）。
#[cfg_attr(windows, allow(dead_code))] // 仅 Unix 认领分支与测试使用
pub fn is_adoptable_harness_command_line(
    cmdline: &str,
    dsh_bin: &str,
    profile: &str,
    port: u16,
) -> bool {
    is_harness_command_line(cmdline, dsh_bin)
        && command_line_has_argument_after(cmdline, "--profile", profile)
        && command_line_has_argument_after(cmdline, "--port", &port.to_string())
}

/// 判断命令行是否为「从本应用 dsh 安装目录启动的 Harness 服务」。
///
/// 除入口路径外同时核对桌面端服务启动参数，避免清扫时误伤用户并行执行的
/// `dsh plugin` 等短命令。
#[cfg_attr(windows, allow(dead_code))] // 仅 Unix 清场分支与测试使用
pub fn is_harness_command_line(cmdline: &str, dsh_bin: &str) -> bool {
    command_line_has_argument(cmdline, dsh_bin)
        && !command_line_has_argument_after(cmdline, dsh_bin, "plugin")
        && command_line_has_argument(cmdline, "--profile")
        && command_line_has_argument(cmdline, "--port")
}

/// 结束所有从本应用 dsh 安装目录启动的 Harness 服务进程（含历史崩溃残留的孤儿实例）。
///
/// 只停本应用当前持有的进程不够：`.harness.pid` 标记只记录最近一次会话的 PID，
/// 应用多次崩溃/强杀（任务管理器结束等）会遗留多个孤儿 dsh 进程、端口一路漂移
/// （3080→3081→…），`sweep_orphan_harness` 每次只能回收最近一个，更早的孤儿
/// 会持续占用 `dependencies/dsh` 目录的文件句柄（node 以该目录为 cwd 且模块
/// DLL 加载在内存），更新切换目录时触发 os error 32（INSTALL_BACKUP_FAILED）。
///
/// Windows 只结束同入口、同参数且穿过 cmd/node 转发链后已无真实宿主的服务。
/// Unix 保持原有 release 路径匹配行为：枚举 `ps` 按入口路径与启动参数匹配命令行，
/// 与父进程是否存活无关——垫片/shell 包装层的命令行同样带着入口路径与服务参数，
/// 因此转发层与其下方的真身会被分别命中，不存在 Windows 的转发层漏杀问题
/// （debug 构建跳过该分支，只按 `.harness.pid` 标记回收）。
pub fn terminate_stale_harness_processes(app_handle: &crate::AppHandle) -> Result<(), String> {
    #[cfg(not(windows))]
    let owned_pids = owned_harness_pids();
    #[cfg(windows)]
    {
        terminate_stale_harness_processes_at(&config::get_dsh_binary_path(app_handle))?;
    }
    #[cfg(not(windows))]
    {
        if cfg!(debug_assertions) {
            return Ok(());
        }
        // Unix 同样需要按路径清扫：打开中的文件允许重命名确实不阻塞更新切换，
        // 但崩溃/强杀残留的孤儿 dsh 实例会持续监听端口，下一次启动只能一路
        // 漂移端口（3080→3081→…）并被持久化，表现为「更新后端口递增」
        // （issue #91）。用 `ps -ww -axo pid=,ppid=,command=` 枚举完整命令行（`-ww`
        // 防止 macOS 按终端宽度截断长路径），按参数边界匹配本应用 dsh 入口与
        // 服务参数，不会误杀用户其它 node/dsh 命令，因此可安全地全部结束。
        let dsh_bin = config::get_dsh_binary_path(app_handle);
        let Some(dsh_bin_str) = dsh_bin.to_str() else {
            return Err("HARNESS_SWEEP_FAILED: invalid entry path".to_string());
        };
        let output = Command::new(super::super::utils::resolve_system_tool("ps"))
            .args(["-ww", "-axo", "pid=,ppid=,command="])
            .output()
            .map_err(|error| {
                format!("HARNESS_SWEEP_FAILED: cannot enumerate service processes: {error}")
            })?;
        let text = String::from_utf8_lossy(&output.stdout);
        let processes: Vec<(u32, u32, &str)> = text
            .lines()
            .filter_map(parse_ps_line_with_parent)
            .collect();
        let excluded = excluded_pid_trees(&processes, &owned_pids);
        for (pid, _, cmdline) in processes {
            if excluded.contains(&pid) || !is_harness_command_line(cmdline, dsh_bin_str) {
                continue;
            }
            log::warn!("Terminating stale Harness service process {pid} (from dsh install dir)");
            kill_pid_tree(pid);
        }
    }
    Ok(())
}
