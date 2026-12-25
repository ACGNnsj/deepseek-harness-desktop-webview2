//! 内置插件启动自愈：随安装包分发的内置插件（条目位于
//! `plugins.built-in`，产物目录 `resources/node_modules/<name>` 由构建期
//! `scripts/build-plugins.ts` 的 `pnpm deploy` 打包）在服务启动前核对
//! 「是否已安装 + 安装路径是否仍指向当前捆绑目录」：未安装 / 路径不正确 / 用户
//! 卸载后残留缺失 → 一律走常规安装流程强制重装，保证桌面外壳依赖的桥接层
//! （如 dsh-tauri）随包可用。
//!
//! debug 构建会自动发现仓库根 `packages/*` 中非私有且含 `dsh` 对象的包，把安装
//! 目标指到本地插件源码（热更新迭代，见 [`super::preset::bundled_plugin_dir`]）。
//!
//! 为什么放在启动而非安装流程：安装是用户主动行为，内置插件是应用自身的完整性
//! 要求——用户怎么卸载、何时卸载都不影响下次启动自动恢复，无需任何用户操作。
//!
//! 模块划分：协调/飞行（本文件）、profile 清单/入口文件操作（[`manifest`]）与
//! pnpm 失败后的离线自建链接兜底（[`materialize`]）。

use crate::app_services::{PluginServices, ensure_services};
use crate::service::workflow::instances::ProfileCtx;
use crate::AppHandle;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use super::cancel::terminate_owned_install;
use super::install::{install_internal, trust_policy_rejection};
use super::installed::{ProfilePackageJson, installed_name, profile_dir};
use super::preset::{PreinstallPluginInfo, bundled_dep_spec, bundled_plugin_dir, load_presets};
use super::process::{PREINSTALL_LOG_EVENT, PreinstallLogPayload, ProcessOwner, new_process_owner};
use crate::config;

use manifest::internal_plugin_entry_is_ready;
use manifest::{
    collect_dangling_local_link_deps, dedupe_profile_bundles, dep_matches_spec,
    internal_plugin_entry_problem, remove_duplicate_bundle_entries_from_patch,
    remove_internal_plugins_from_manifest, remove_stale_plugin_entry, write_profile_manifest,
};
use materialize::{OfflineLink, materialize_links};

mod manifest;
mod materialize;

/// 核对并强制安装缺失/路径不正确/被卸载的内置插件，在服务进程启动前调用。
///
/// 最佳努力：任何失败只记告警（调用方不阻断启动）；捆绑目录缺失（开发环境未跑
/// build:plugins）时跳过，交由常规引导流程处理；批量待装列表为空则不触发任何安装。
/// 唯一例外是继承了 RedirectionGuard 强制执行（448）：此时返回专用错误码终止启动，
/// 既不删已有链接也不做无效重试，交回启动编排的逃逸重拉处理。
/// 内置插件阶段事件载荷：除开始/结束外定期发送 heartbeat，令前端只在安装确实
/// 无进展时触发 inactivity deadline，同时仍受绝对上限约束。
#[derive(serde::Serialize, Clone)]
struct InternalPluginsPhase {
    phase: &'static str,
    detail: InternalPluginPhaseDetail,
    completed: usize,
    total: usize,
    /// 当前正在核对/安装的条目（安装名）。启动卡死时前端据此指名卡在哪个插件，
    /// 因此只在 checking / installing 且确有当前条目时携带（issue #1503）。
    #[serde(skip_serializing_if = "Option::is_none")]
    entry: Option<String>,
}

#[derive(serde::Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum InternalPluginPhaseDetail {
    Waiting,
    Checking,
    Installing,
    Heartbeat,
    Done,
    Timeout,
    Cancelled,
}

/// 串行化内置插件核对/安装：auto_start（Rust 侧 start→launch）与前端 boot 流程
/// （新增的 boot 期 ensure 命令）可能并发触发，而安装会启动 `dsh plugin add`
/// 子进程——两个 pnpm 抢同一档案目录会互相打断。若另一路正在执行，这里等它
/// 完成后再核对（幂等：上次已装好则本轮全部 no-op）。
fn emit_phase(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    phase: &'static str,
    detail: InternalPluginPhaseDetail,
    completed: usize,
    total: usize,
    entry: Option<&str>,
) {
    ctx.emit(
        app_handle,
        "internal-plugins-phase",
        InternalPluginsPhase {
            phase,
            detail,
            completed,
            total,
            entry: entry.map(str::to_string),
        },
    );
}


mod coordinator;
mod install;
mod links;
#[cfg(test)]
mod tests;

pub use coordinator::*;
pub use install::*;
pub use links::*;

