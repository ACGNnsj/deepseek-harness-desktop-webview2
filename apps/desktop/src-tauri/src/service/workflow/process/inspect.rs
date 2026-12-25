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
// nosemgrep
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
