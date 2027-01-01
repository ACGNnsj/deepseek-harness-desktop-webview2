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
pub fn terminate_stale_harness_processes<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) -> Result<(), String> {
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
