use super::*;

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
    // nosemgrep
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
    // nosemgrep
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
// nosemgrep
pub type QueryProcess = unsafe extern "system" fn(
    windows_sys::Win32::Foundation::HANDLE,
    u32,
    *mut std::ffi::c_void,
    u32,
    *mut u32,
) -> i32;

#[cfg(windows)]
fn normalize_win_path(value: &str) -> String {
    value
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

#[cfg(windows)]
fn path_within_normalized(path: &str, normalized_dir: &str) -> bool {
    let path = normalize_win_path(path);
    path == normalized_dir
        || path
            .strip_prefix(normalized_dir)
            .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(all(windows, test))]
pub fn path_within(path: &str, dir: &str) -> bool {
    path_within_normalized(path, &normalize_win_path(dir))
}

#[cfg(all(windows, target_pointer_width = "64"))]
pub fn windows_process_cwd(pid: u32, query: QueryProcess) -> Option<String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    let handle =
        // nosemgrep
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // nosemgrep
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let raw = handle.as_raw_handle();
    let mut basic = [0usize; 6];
    let mut returned = 0;
    // nosemgrep
    if unsafe { query(raw, 0, basic.as_mut_ptr().cast(), 48, &mut returned) } < 0 {
        return None;
    }
    // nosemgrep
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

    let core_norm = normalize_win_path(core);
    if windows_process_cwd(pid, query).is_some_and(|cwd| path_within_normalized(&cwd, &core_norm)) {
        return true;
    }
    let snapshot =
        // nosemgrep
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    // nosemgrep
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // nosemgrep
    let mut module: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    module.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    // nosemgrep
    let mut present = unsafe { Module32FirstW(snapshot.as_raw_handle(), &mut module) };
    while present != 0 {
        let length = module
            .szExePath
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(module.szExePath.len());
        if String::from_utf16(&module.szExePath[..length])
            .is_ok_and(|path| path_within_normalized(&path, &core_norm))
        {
            return true;
        }
        // nosemgrep
        present = unsafe { Module32NextW(snapshot.as_raw_handle(), &mut module) };
    }
    false
}
