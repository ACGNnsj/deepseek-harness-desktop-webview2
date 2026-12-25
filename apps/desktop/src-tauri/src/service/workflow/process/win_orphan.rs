use super::*;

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
