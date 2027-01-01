//! Windows 专用：以隐藏控制台的方式启动子进程。
//!
//! 打包版应用由 `desktop::hidden_console` 给自己分配一条隐藏控制台。这里按镜像
//! 子系统分流，避免整棵进程树弹出可见窗口（issue #1724）：
//!
//! - 控制台子系统镜像（cmd / pwsh / git）用 `CREATE_NEW_CONSOLE` + `SW_HIDE` 拿一条
//!   自己的隐藏控制台；
//! - GUI 子系统镜像（Electron 运行时，宿主与 pnpm 等 node 进程都是它）**拿不到**
//!   `CREATE_NEW_CONSOLE` 创建的控制台，只能继承父进程那条——对它们传该标记等于
//!   让进程彻底没有控制台，其控制台子系统后代随后各自新建可见窗口。
//!
//! 模块声明处已按 `#[cfg(windows)]` 门控，仅在 Windows 构建中编译。

#![allow(unused_imports)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitStatus, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, SetHandleInformation, ERROR_BROKEN_PIPE, GENERIC_READ, GENERIC_WRITE, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NEW_CONSOLE, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

mod cmdline;
mod job;
#[cfg(test)]
mod tests;

use cmdline::{build_command_line, build_env_block, creates_own_console};
#[cfg(test)]
#[allow(unused_imports)]
use cmdline::{IMAGE_SUBSYSTEM_WINDOWS_CUI, PE_SUBSYSTEM_OFFSET, quote_arg};
use job::{assign_and_resume, create_output_pipe};
#[cfg(test)]
use job::terminate_and_wait;
pub(crate) use job::{ProcessCleanupFailed, ProcessJob, probe_in_job};

/// 以隐藏控制台方式启动 `program`，返回其 stdout / stderr 管道读取端。
///
/// `envs` 中的键值会覆盖当前进程环境变量后传给子进程。
/// `remove_env` 列出的环境变量从继承来的环境块里剔除（大小写不敏感），
/// 覆盖式 `envs` 表达不了「移除」。
#[cfg_attr(not(test), allow(dead_code))]
pub fn spawn_with_hidden_console(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    envs: &HashMap<String, String>,
    remove_env: &[&str],
) -> io::Result<(File, File)> {
    let (stdout, stderr, handle) =
        spawn_with_hidden_console_tracked(program, args, current_dir, envs, remove_env)?;
    unsafe {
        CloseHandle(handle);
    }
    Ok((stdout, stderr))
}

/// 启动由桌面端持有的 Harness 进程，同时返回 PID 与进程句柄。
///
/// PID 用于只结束本应用创建的进程树；句柄由调用方等待并关闭，避免进程退出后
/// PID 被系统复用时误伤其他程序。
pub fn spawn_with_hidden_console_owned(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    envs: &HashMap<String, String>,
    remove_env: &[&str],
) -> io::Result<(File, File, u32, HANDLE)> {
    static LIFETIME_JOB: OnceLock<io::Result<ProcessJob>> = OnceLock::new();
    let job = LIFETIME_JOB
        .get_or_init(ProcessJob::new)
        .as_ref()
        .map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
    spawn_with_hidden_console_inner(
        program,
        args,
        current_dir,
        envs,
        Some(job),
        None,
        remove_env,
    )
}

pub(crate) fn spawn_with_hidden_console_in_job(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    envs: &HashMap<String, String>,
    job: &ProcessJob,
    remove_env: &[&str],
) -> io::Result<(File, File, u32, HANDLE)> {
    spawn_with_hidden_console_inner(
        program,
        args,
        current_dir,
        envs,
        Some(job),
        None,
        remove_env,
    )
}

/// 同 [`spawn_with_hidden_console`]，但额外返回进程句柄，供调用方等待进程
/// 结束并读取退出码（预装插件安装等需要判断成败的场景）。
pub fn spawn_with_hidden_console_tracked(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    envs: &HashMap<String, String>,
    remove_env: &[&str],
) -> io::Result<(File, File, HANDLE)> {
    let (stdout, stderr, _, handle) =
        spawn_with_hidden_console_owned(program, args, current_dir, envs, remove_env)?;
    Ok((stdout, stderr, handle))
}

pub(super) fn spawn_with_hidden_console_inner(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    envs: &HashMap<String, String>,
    job: Option<&ProcessJob>,
    nested_job: Option<&ProcessJob>,
    remove_env: &[&str],
) -> io::Result<(File, File, u32, HANDLE)> {
    unsafe {
        let pipe_attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let (stdout_read, stdout_write) = create_output_pipe(&pipe_attrs)?;
        let (stderr_read, stderr_write) = create_output_pipe(&pipe_attrs)?;

        let nul: Vec<u16> = "NUL\0".encode_utf16().collect();
        let stdin_handle = CreateFileW(
            nul.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &pipe_attrs,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if stdin_handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let stdin_handle = OwnedHandle::from_raw_handle(stdin_handle);
        let mut command_line = build_command_line(program, args);
        let env_block = build_env_block(envs, remove_env);
        let mut application_name = program.as_os_str().encode_wide().collect::<Vec<u16>>();
        application_name.push(0);
        let current_dir_wide = current_dir.map(|dir| {
            dir.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>()
        });
        let mut attribute_bytes = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attribute_bytes);
        if attribute_bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut attribute_storage =
            vec![0usize; attribute_bytes.div_ceil(std::mem::size_of::<usize>())];
        if InitializeProcThreadAttributeList(
            attribute_storage.as_mut_ptr().cast(),
            1,
            0,
            &mut attribute_bytes,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        struct AttributeList(Vec<usize>);
        impl Drop for AttributeList {
            fn drop(&mut self) {
                unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
            }
        }
        let mut attributes = AttributeList(attribute_storage);
        let inherited_handles = [
            stdin_handle.as_raw_handle(),
            stdout_write.as_raw_handle(),
            stderr_write.as_raw_handle(),
        ];
        if UpdateProcThreadAttribute(
            attributes.0.as_mut_ptr().cast(),
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            inherited_handles.as_ptr().cast(),
            std::mem::size_of_val(&inherited_handles),
            std::ptr::null_mut(),
            std::ptr::null(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let startup_info = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES,
                wShowWindow: SW_HIDE as u16,
                hStdInput: stdin_handle.as_raw_handle(),
                hStdOutput: stdout_write.as_raw_handle(),
                hStdError: stderr_write.as_raw_handle(),
                ..Default::default()
            },
            lpAttributeList: attributes.0.as_mut_ptr().cast(),
        };
        let mut process_info = PROCESS_INFORMATION::default();
        if CreateProcessW(
            application_name.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT
                | if creates_own_console(program) {
                    CREATE_NEW_CONSOLE
                } else {
                    0
                }
                | if job.is_some() { CREATE_SUSPENDED } else { 0 },
            env_block.as_ptr() as *const core::ffi::c_void,
            current_dir_wide
                .as_ref()
                .map(|wide| wide.as_ptr())
                .unwrap_or(std::ptr::null()),
            &startup_info.StartupInfo,
            &mut process_info,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let process = OwnedHandle::from_raw_handle(process_info.hProcess);
        let thread = OwnedHandle::from_raw_handle(process_info.hThread);
        drop((stdout_write, stderr_write, stdin_handle));
        if let Some(job) = job {
            assign_and_resume(
                job,
                nested_job,
                process.as_raw_handle(),
                thread.as_raw_handle(),
            )?;
        }
        Ok((
            File::from(stdout_read),
            File::from(stderr_read),
            process_info.dwProcessId,
            process.into_raw_handle(),
        ))
    }
}
