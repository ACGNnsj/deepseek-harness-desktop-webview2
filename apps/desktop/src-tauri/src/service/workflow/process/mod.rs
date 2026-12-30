//! Harness 进程生命周期：本应用持有的根进程登记（PID + Windows 句柄成对存储）、
//! 启动守卫、进程树终止与退出状态回落，以及按 dsh 安装路径清扫历史残留的
//! 孤儿服务实例（各平台都按入口路径清扫：Windows 需穿过垫片的 `cmd.exe /C node`
//! 转发层判断持有者，Unix 的匹配与父进程状态无关，转发层自身也会被命中）。

#[cfg(test)]
use crate::AppHandle;
#[cfg(test)]
use crate::app_services::AppServices;
use crate::app_services::{WorkflowServices, ensure_services};
use crate::config;
use std::fs;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Command;
#[cfg(windows)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::instances::ProfileCtx;
use super::status;
use super::sweep::harness_pid_path;
use super::utils::wait_for_port_release;

mod inspect;
mod owned;
mod stop;
#[cfg(windows)]
mod win_cmd;
#[cfg(windows)]
mod win_orphan;
#[cfg(windows)]
mod win_process_snapshot;
#[cfg(windows)]
mod win_snapshot;
#[cfg(windows)]
mod win_stop;
#[cfg(test)]
mod tests;

pub use inspect::*;
pub use owned::*;
pub use stop::*;
#[cfg(windows)]
pub use win_cmd::*;
#[cfg(windows)]
pub use win_orphan::*;
#[cfg(windows)]
pub use win_process_snapshot::*;
#[cfg(windows)]
pub use win_snapshot::*;
#[cfg(windows)]
pub use win_stop::*;
