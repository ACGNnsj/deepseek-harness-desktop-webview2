use super::*;

#[derive(Debug)]
pub(crate) struct ProcessCleanupFailed(pub(crate) String);

impl std::fmt::Display for ProcessCleanupFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ProcessCleanupFailed {}

pub(crate) struct ProcessJob {
    pub(super) handle: OwnedHandle,
}

impl ProcessJob {
    pub(crate) fn new() -> io::Result<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle })
    }

    #[cfg_attr(not(test), allow(dead_code))] // 仅 early 启动路径与测试使用
    pub(crate) fn terminate(&self) -> io::Result<()> {
        if unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg_attr(not(test), allow(dead_code))] // 探针仅在 early 启动路径与测试中使用
pub(crate) fn probe_in_job(
    program: &Path,
    args: &[OsString],
    lifetime_job: &ProcessJob,
    registration_gate: &Mutex<bool>,
    remove_node_options: bool,
) -> io::Result<Output> {
    let probe_job = ProcessJob::new()?;
    let (mut stdout, mut stderr, _, handle) = {
        let shutdown = registration_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *shutdown {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "probe rejected during shutdown",
            ));
        }
        spawn_with_hidden_console_inner(
            program,
            args,
            None,
            &HashMap::new(),
            Some(lifetime_job),
            Some(&probe_job),
            if remove_node_options {
                &["NODE_OPTIONS"]
            } else {
                &[]
            },
        )?
    };
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut output = [Vec::new(), Vec::new()];
    let result = (|| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            drain_probe_pipe(&mut stdout, &mut output[0])?;
            drain_probe_pipe(&mut stderr, &mut output[1])?;
            match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    break Ok(ExitStatus::from_raw(code));
                }
                WAIT_TIMEOUT => {}
                _ => return Err(io::Error::last_os_error()),
            }
            if *registration_gate
                .lock()
                .unwrap_or_else(|error| error.into_inner())
            {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "probe cancelled during shutdown",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "probe exceeded 8s"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    let terminate = probe_job.terminate();
    let cleanup = (|| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    probe_job.handle.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    &mut accounting as *mut _ as *mut core::ffi::c_void,
                    std::mem::size_of_val(&accounting) as u32,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if accounting.ActiveProcesses == 0 {
                match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
                    WAIT_OBJECT_0 => {
                        while drain_probe_pipe(&mut stdout, &mut output[0])?
                            | drain_probe_pipe(&mut stderr, &mut output[1])?
                        {
                            if Instant::now() >= deadline {
                                return Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "probe pipes did not drain within 5s",
                                ));
                            }
                        }
                        return Ok(());
                    }
                    WAIT_TIMEOUT => {}
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "probe job did not exit within 5s",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    if terminate.is_err() || cleanup.is_err() {
        let fallback = terminate_and_wait(process.as_raw_handle());
        return Err(io::Error::other(ProcessCleanupFailed(format!(
            "probe result: {result:?}; job terminate: {terminate:?}; job cleanup: {cleanup:?}; process cleanup: {fallback:?}"
        ))));
    }
    let [stdout, stderr] = output;
    Ok(Output {
        status: result?,
        stdout,
        stderr,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn drain_probe_pipe(pipe: &mut File, output: &mut Vec<u8>) -> io::Result<bool> {
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            Ok(false)
        } else {
            Err(error)
        };
    }
    let mut buffer = [0; 8192];
    let count = available.min(buffer.len() as u32) as usize;
    if count == 0 {
        return Ok(false);
    }
    let count = pipe.read(&mut buffer[..count])?;
    output.extend_from_slice(&buffer[..count.min((64 * 1024usize).saturating_sub(output.len()))]);
    Ok(count != 0)
}

pub(super) fn create_output_pipe(attrs: &SECURITY_ATTRIBUTES) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = std::ptr::null_mut();
    let mut write = std::ptr::null_mut();
    if unsafe { CreatePipe(&mut read, &mut write, attrs, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let read = unsafe { OwnedHandle::from_raw_handle(read) };
    let write = unsafe { OwnedHandle::from_raw_handle(write) };
    if unsafe { SetHandleInformation(read.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((read, write))
}

pub(super) fn assign_and_resume(
    job: &ProcessJob,
    nested_job: Option<&ProcessJob>,
    process: HANDLE,
    thread: HANDLE,
) -> io::Result<()> {
    let mut operation = None;
    if unsafe { AssignProcessToJobObject(job.handle.as_raw_handle(), process) } == 0 {
        operation = Some("AssignProcessToJobObject");
    } else if let Some(nested_job) = nested_job
        && unsafe { AssignProcessToJobObject(nested_job.handle.as_raw_handle(), process) } == 0
    {
        operation = Some("AssignProcessToJobObject nested");
    }
    let operation = match operation {
        Some(operation) => operation,
        None if unsafe { ResumeThread(thread) } == u32::MAX => "ResumeThread",
        None => return Ok(()),
    };
    let error = io::Error::last_os_error();
    terminate_and_wait(process).map_err(|cleanup| {
        io::Error::other(ProcessCleanupFailed(format!(
            "{operation}: {error}; cleanup: {cleanup}"
        )))
    })?;
    Err(error)
}

pub(super) fn terminate_and_wait(process: HANDLE) -> io::Result<()> {
    let terminated = unsafe { TerminateProcess(process, 1) };
    let terminate_error = (terminated == 0).then(io::Error::last_os_error);
    match unsafe { WaitForSingleObject(process, 5000) } {
        WAIT_OBJECT_0 => terminate_error.map_or(Ok(()), Err),
        wait => {
            let wait_error = if wait == WAIT_TIMEOUT {
                io::Error::new(io::ErrorKind::TimedOut, "process did not exit within 5s")
            } else {
                io::Error::last_os_error()
            };
            Err(match terminate_error {
                Some(error) => io::Error::new(
                    wait_error.kind(),
                    format!("TerminateProcess: {error}; wait: {wait_error}"),
                ),
                None => wait_error,
            })
        }
    }
}
