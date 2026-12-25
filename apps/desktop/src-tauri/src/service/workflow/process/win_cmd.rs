use super::*;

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
