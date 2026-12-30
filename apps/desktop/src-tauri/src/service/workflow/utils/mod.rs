#[cfg(test)]
use crate::app_services::AppServices;
use crate::app_services::{WorkflowServices};
use std::ffi::OsString;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use crate::utils::{MAX_PROCESS_LINE_BYTES, decode_process_line, read_bounded_line};
pub(super) const DSH_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub(super) const DSH_MAX_BACKUPS: usize = 3;
#[cfg_attr(windows, allow(dead_code))]
pub(super) const HARNESS_LOG_RELAY_SCRIPT: &str = include_str!("../harness_log_relay.cjs");
fn dsh_log_lock(services: &WorkflowServices) -> &Mutex<()> {
    &services.dsh_log_lock
}
fn lock_service_log_tail(services: &WorkflowServices) -> std::sync::RwLockReadGuard<'_, ()> {
    services
        .service_log_clear_gate
        .read()
        .unwrap_or_else(|error| error.into_inner())
}
fn service_log_clear_epoch(services: &WorkflowServices, log_path: &Path) -> u64 {
    services
        .service_log_clear_epochs
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(log_path)
        .copied()
        .unwrap_or(0)
}
/// 按日志路径递增代次，只让实际被截断的流的尾随器重置到文件起点。
pub(crate) fn with_exclusive_service_log_clear<T>(
    services: &WorkflowServices,
    log_paths: &[&Path],
    clear: impl FnOnce(&mut [bool]) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = services
        .service_log_clear_gate
        .write()
        .unwrap_or_else(|error| error.into_inner());
    let mut cleared = vec![false; log_paths.len()];
    let result = clear(&mut cleared);
    if cleared.iter().any(|changed| *changed) {
        let mut epochs = services
            .service_log_clear_epochs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (log_path, changed) in log_paths.iter().zip(cleared) {
            if changed {
                let epoch = epochs.entry((*log_path).to_path_buf()).or_insert(0);
                *epoch = epoch.wrapping_add(1);
            }
        }
    }
    result
}
pub async fn is_dsh_running(ctx: &super::instances::ProfileCtx, port: u16) -> bool {
    super::auth::launch_url(ctx, port).is_ok()
}
/// 有界等待端口回落为空闲；端口本来就空闲时立即返回。
///
/// 结束进程后端口释放有滞后，但实测是毫秒级，固定睡眠只会把这段滞后放大成白等。
pub fn wait_for_port_release(port: u16, budget: Duration) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if !is_port_in_use(port) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
/// 检查指定端口是否被占用。
///
/// 以实际绑定结果判断，能够识别“已绑定但尚未 listen”的占用状态。Windows 上
/// 具体地址与通配地址的绑定互不冲突（`0.0.0.0:3080` 与 `127.0.0.1:3080` 可
/// 同时绑定成功），只探一个地址会在另一种绑定下误判为空闲：harness 绑
/// `0.0.0.0`（局域网访问开关，issue #1021）时桌面端永远判定“未监听”，启动
/// 必然超时失败。两个地址都绑得上才算空闲。
pub fn is_port_in_use(port: u16) -> bool {
    [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED]
        .iter()
        .any(|ip| TcpListener::bind(SocketAddr::new(IpAddr::V4(*ip), port)).is_err())
}
/// 系统工具所在的固定目录，按优先级排列。
const SYSTEM_TOOL_DIRS: [&str; 3] = ["/bin", "/usr/bin", "/usr/sbin"];
/// 解析系统工具的启动路径：先按绝对路径命中，目录里都没有才回落 `PATH` 查找。
///
/// 从 Finder/Launchpad 启动的 GUI 进程继承 launchd 的 `PATH`，它可能不含 `/bin`、
/// `/usr/bin`（issue #1709），此时按裸名 `Command::new("ps")` 直接 ENOENT。清扫与
/// 端口探测用到的工具在系统目录下固定存在，绝对路径命中即可绕开被污染的 `PATH`；
/// 目录里没有时（如 NixOS）仍按 `PATH` 查找，与旧行为一致。
#[cfg_attr(windows, allow(dead_code))]
pub(super) fn resolve_system_tool(name: &str) -> OsString {
    resolve_system_tool_in(&SYSTEM_TOOL_DIRS.map(Path::new), name)
}
fn resolve_system_tool_in(dirs: &[&Path], name: &str) -> OsString {
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .map_or_else(
            || OsString::from(name),
            |candidate| candidate.into_os_string(),
        )
}

#[cfg(test)]
thread_local! {
    static OUTPUT_READER_FAILURE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

mod tail;
#[path = "log.rs"]
mod log_stream;
#[cfg(test)]
mod tests;

pub use tail::*;
pub use log_stream::*;
