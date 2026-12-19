//! 真实进程探测：Node / npm / pnpm 版本与兼容判断（带超时、隐藏控制台、stderr 捕获）。

use super::{MIN_PNPM_MAJOR, ProbeOutcome, ToolchainProbe};
use crate::config;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const STDERR_LIMIT: usize = 4096;

pub struct SystemProbe;

fn truncate(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= STDERR_LIMIT {
        return trimmed.to_string();
    }
    let mut end = STDERR_LIMIT;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &trimmed[..end])
}

fn timeout_error() -> String {
    format!("PROBE_TIMEOUT: probe timed out after {} seconds", PROBE_TIMEOUT.as_secs())
}

fn drain(mut reader: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = reader.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    receiver
}

fn collect(
    receiver: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    deadline: Instant,
) -> Option<Vec<u8>> {
    let receiver = receiver?;
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

fn run_bounded(mut command: Command) -> Result<std::process::Output, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("PROBE_SPAWN_FAILED: {error}"))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(timeout_error());
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("PROBE_WAIT_FAILED: {error}"));
            }
        }
    };
    let stdout = collect(stdout, deadline).ok_or_else(timeout_error)?;
    let stderr = collect(stderr, deadline).ok_or_else(timeout_error)?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn command_env(command: &mut Command) {
    command
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("DSH_NODE")
        .env_remove("DSH_TOOLCHAIN_NODE")
        .env_remove("DSH_NPM_SHIM_CHAIN")
        .env_remove("DSH_PNPM_SHIM_CHAIN");
}

fn parse_version(output: &std::process::Output) -> Result<String, (String, Option<String>)> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = truncate(&String::from_utf8_lossy(&output.stderr));
    let stderr_opt = (!stderr.is_empty()).then_some(stderr.clone());
    if !output.status.success() {
        return Err((
            format!(
                "exited with status {}",
                output.status.code().unwrap_or(-1)
            ),
            stderr_opt,
        ));
    }
    let version = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('v').to_string())
        .unwrap_or_default();
    if semver::Version::parse(&version).is_err() {
        return Err((
            format!("unrecognized version output: {stdout:?}"),
            stderr_opt,
        ));
    }
    Ok(version)
}

impl ToolchainProbe for SystemProbe {
    fn node(&self, path: &Path) -> ProbeOutcome {
        self.node_with_electron(path, false)
    }

    fn bundled_node(&self, path: &Path) -> ProbeOutcome {
        self.node_with_electron(path, true)
    }

    fn npm(&self, node: Option<&Path>, cli: &Path) -> ProbeOutcome {
        self.probe_npm(node, cli)
    }

    fn pnpm(&self, node: Option<&Path>, entry: &Path, native: bool) -> ProbeOutcome {
        self.probe_pnpm(node, entry, native)
    }
}

impl SystemProbe {
    fn node_with_electron(&self, path: &Path, allow_electron: bool) -> ProbeOutcome {
        if !path.is_file() {
            return ProbeOutcome::failed("file not found", None);
        }
        let mut command = Command::new(path);
        command.args([
            "-p",
            "JSON.stringify([process.versions.node,process.versions.electron===undefined?0:1])",
        ]);
        command_env(&mut command);
        let output = match run_bounded(command) {
            Ok(output) => output,
            Err(error) => return ProbeOutcome::failed(error, None),
        };
        let stderr = truncate(&String::from_utf8_lossy(&output.stderr));
        let stderr_opt = (!stderr.is_empty()).then_some(stderr);
        if !output.status.success() {
            return ProbeOutcome::failed(
                format!(
                    "exited with status {}",
                    output.status.code().unwrap_or(-1)
                ),
                stderr_opt,
            );
        }
        let parsed: Result<(String, u8), _> = serde_json::from_slice(&output.stdout);
        let (version, electron) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                return ProbeOutcome::failed(format!("invalid node probe output: {error}"), stderr_opt);
            }
        };
        if electron == 1 && !allow_electron {
            return ProbeOutcome {
                version: Some(version),
                compatible: false,
                reason: Some("electron runtime is not a user Node.js".to_string()),
                stderr: stderr_opt,
                electron: true,
            };
        }
        if !config::node_version_compatible(&version) {
            return ProbeOutcome {
                version: Some(version.clone()),
                compatible: false,
                reason: Some(format!("unsupported Node.js version {version}")),
                stderr: stderr_opt,
                electron: false,
            };
        }
        ProbeOutcome {
            version: Some(version),
            compatible: true,
            reason: None,
            stderr: stderr_opt,
            electron: electron == 1,
        }
    }

    fn probe_npm(&self, node: Option<&Path>, cli: &Path) -> ProbeOutcome {
        let Some(node) = node else {
            return ProbeOutcome::failed("node runtime unavailable", None);
        };
        if !cli.is_file() {
            return ProbeOutcome::failed(
                format!("npm cli entry not found: {}", cli.display()),
                None,
            );
        }
        let mut command = Command::new(node);
        command.arg(cli).arg("--version");
        command_env(&mut command);
        let output = match run_bounded(command) {
            Ok(output) => output,
            Err(error) => return ProbeOutcome::failed(error, None),
        };
        match parse_version(&output) {
            Ok(version) => ProbeOutcome {
                version: Some(version),
                compatible: true,
                reason: None,
                stderr: (!String::from_utf8_lossy(&output.stderr).trim().is_empty())
                    .then(|| truncate(&String::from_utf8_lossy(&output.stderr))),
                electron: false,
            },
            Err((reason, stderr)) => ProbeOutcome::failed(
                format!("{} --version failed: {reason}", cli.display()),
                stderr,
            ),
        }
    }

    fn probe_pnpm(&self, node: Option<&Path>, entry: &Path, native: bool) -> ProbeOutcome {
        if !entry.is_file() {
            return ProbeOutcome::failed(
                format!("pnpm entry not found: {}", entry.display()),
                None,
            );
        }
        let mut command = if native {
            Command::new(entry)
        } else {
            let Some(node) = node else {
                return ProbeOutcome::failed("node runtime unavailable", None);
            };
            let mut command = Command::new(node);
            command.arg(entry);
            command
        };
        command.arg("--version");
        command_env(&mut command);
        let output = match run_bounded(command) {
            Ok(output) => output,
            Err(error) => return ProbeOutcome::failed(error, None),
        };
        match parse_version(&output) {
            Ok(version) => {
                let major = semver::Version::parse(&version)
                    .map(|parsed| parsed.major)
                    .unwrap_or(0);
                if major < u64::from(MIN_PNPM_MAJOR) {
                    return ProbeOutcome {
                        version: Some(version.clone()),
                        compatible: false,
                        reason: Some(format!(
                            "pnpm {version} is below the required major {MIN_PNPM_MAJOR}"
                        )),
                        stderr: None,
                        electron: false,
                    };
                }
                ProbeOutcome::ok(version)
            }
            Err((reason, stderr)) => ProbeOutcome::failed(
                format!("{} --version failed: {reason}", entry.display()),
                stderr,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SystemProbe;
    use crate::service::toolchain::ToolchainProbe;

    #[test]
    fn bundled_probe_accepts_electron_node_mode_while_user_probe_rejects_it() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let runtime = {
            let path = dir.path().join("fake-electron.cmd");
            std::fs::write(&path, "@echo off\r\necho [\"24.1.0\",1]\r\n").unwrap();
            path
        };
        #[cfg(not(windows))]
        let runtime = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("fake-electron");
            std::fs::write(&path, "#!/bin/sh\necho '[\"24.1.0\",1]'\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let probe = SystemProbe;
        let bundled = probe.bundled_node(&runtime);
        assert!(bundled.compatible, "{bundled:?}");
        assert!(bundled.electron, "{bundled:?}");
        assert!(bundled.version.is_some());

        let user = probe.node(&runtime);
        assert!(!user.compatible, "{user:?}");
        assert!(user.electron, "{user:?}");
    }
}
