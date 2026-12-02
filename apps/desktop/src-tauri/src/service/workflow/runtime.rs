use crate::AppHandle;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::Manager;

use super::heap::{self, RuntimeHeapCap};

/// 运行时上限探测结果：进程内只探测一次，失败也缓存。
///
/// 失败多半是环境性的（NODE_OPTIONS 预加载、运行时缺失、探测超时），重复探测只会让
/// 每次启动/设置查询再等一轮，甚至承担 30 秒超时；下次启动应用时再试。
static HEAP_CAP: OnceLock<Option<RuntimeHeapCap>> = OnceLock::new();
static HEAP_CAP_PROBE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(windows)]
const NODE_BIN_NAME: &str = "node.exe";
#[cfg(not(windows))]
const NODE_BIN_NAME: &str = "node";

fn candidate_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join(NODE_BIN_NAME);
    if direct.is_file() {
        return Some(direct);
    }
    let bin = dir.join("bin").join(NODE_BIN_NAME);
    if bin.is_file() {
        return Some(bin);
    }
    None
}

fn find_system_node() -> Option<PathBuf> {
    if let Some(env_node) = std::env::var_os("DSH_NODE") {
        let path = PathBuf::from(env_node);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = candidate_in_dir(&dir) {
                return Some(found);
            }
        }
    }
    #[cfg(windows)]
    {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
                for sub in ["nodejs", "Programs\nodejs"] {
                    if let Some(found) = candidate_in_dir(&base.join(sub)) {
                        return Some(found);
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        for dir in ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] {
            if let Some(found) = candidate_in_dir(Path::new(dir)) {
                return Some(found);
            }
        }
    }
    None
}

pub(crate) fn node_executable<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
) -> Result<PathBuf, String> {
    let base_dir = crate::config::get_base_dir(app_handle);
    if let Some(found) = candidate_in_dir(&base_dir.join("node")) {
        return Ok(found);
    }
    if let Ok(resource_dir) = app_handle.path().resource_dir() {
        for sub in ["runtime", "node"] {
            if let Some(found) = candidate_in_dir(&resource_dir.join(sub)) {
                return Ok(found);
            }
        }
    }
    find_system_node().ok_or_else(|| "NODE_EXECUTABLE_MISSING: node runtime was not found".to_string())
}


/// 随包运行时真实能兑现的堆上限（MB）。
///
/// 用 `Electron::heap_size_limit` 以设置允许的最大请求探测一次：Electron 的 V8 带
/// pointer compression cage，超过 4 GB 的请求会被静默钳住，只有运行时自己知道
/// 真实上限。探测失败时返回 None，调用方回退到原有范围而不是凭空猜测。
pub(crate) async fn runtime_heap_cap(binary: &Path) -> Option<RuntimeHeapCap> {
    if let Some(cap) = HEAP_CAP.get() {
        return *cap;
    }
    let _probe = HEAP_CAP_PROBE.lock().await;
    if let Some(cap) = HEAP_CAP.get() {
        return *cap;
    }
    let cap = probe_runtime_heap_cap(binary).await;
    let _ = HEAP_CAP.set(cap);
    cap
}

async fn probe_runtime_heap_cap(binary: &Path) -> Option<RuntimeHeapCap> {
    // percentage 压过命令行 size，探测值不再代表这个运行时的能力，交给原有逻辑。
    if heap::node_options_has_percentage_flags_env() {
        log::warn!(
            "Runtime heap probe skipped: NODE_OPTIONS carries a heap percentage flag"
        );
        return None;
    }
    // 预加载模块可能让 Node 事件循环常驻或往 stdout 写东西；API 无法只隔离探测子进程
    // 的环境，跳过比让每次启动/设置查询都等 30 秒超时更可控。
    if heap::node_options_has_preload_flags_env() {
        log::warn!(
            "Runtime heap probe skipped: NODE_OPTIONS preloads a module that could outlive the probe"
        );
        return None;
    }
    let requested_mib = heap::RUNTIME_HEAP_PROBE_MB;
    match measure_heap_limit(binary, requested_mib).await {
        Ok(limit_bytes) => {
            let limit_mib = limit_bytes / (1024 * 1024);
            if limit_mib < u64::from(crate::config::HARNESS_HEAP_MIN_MB) {
                log::warn!(
                    "Runtime heap probe answered below the minimum setting: {limit_mib} MiB"
                );
                return None;
            }
            let clamped = limit_bytes < requested_mib.saturating_mul(1024 * 1024);
            let cap = RuntimeHeapCap::from_probe(limit_mib, clamped);
            log::info!(
                "Runtime heap probe: {requested_mib} MiB requested, {limit_mib} MiB enforced (max request {} MB)",
                cap.max_request_mb
            );
            Some(cap)
        }
        Err(error) => {
            log::warn!("Runtime heap probe failed: {error}");
            None
        }
    }
}

async fn measure_heap_limit(binary: &Path, requested_mib: u64) -> Result<u64, String> {
    const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
    const PROBE: &str =
        "process.stdout.write(String(require('node:v8').getHeapStatistics().heap_size_limit))";
    let output = tokio::time::timeout(
        PROBE_TIMEOUT,
        tokio::process::Command::new(binary)
            .arg(format!("--max-old-space-size={requested_mib}"))
            .args(["-e", PROBE])
            .env("ELECTRON_RUN_AS_NODE", "1")
            .output(),
    )
    .await
    .map_err(|_| format!("the runtime did not report its heap limit within {PROBE_TIMEOUT:?}")))?
    .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "the runtime exited with {} ({})",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .filter(|limit| *limit > 0)
        .ok_or_else(|| format!("the runtime reported no heap limit ({:?})", String::from_utf8_lossy(&output.stdout).trim()))
}

#[allow(dead_code)]
pub(crate) fn node_command<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
) -> Result<std::process::Command, String> {
    let node = node_executable(app_handle)?;
    let mut cmd = std::process::Command::new(node);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

#[cfg(test)]
pub(crate) fn test_runtime_executable() -> Option<PathBuf> {
    find_system_node()
}
