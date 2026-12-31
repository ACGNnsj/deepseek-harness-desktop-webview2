use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;

use crate::config;
use crate::AppHandle;

use super::ownership::{self, OwnershipStatus};
use super::path::{
    get_bin_dir, get_shim_path, path_registered, register_path, unowned_path_diffs,
    unregister_path,
};
use super::shim::{remove_shims, user_dsh_preserved, write_shims};

static CLI_SYNC_LOCK: Mutex<()> = Mutex::new(());

fn shim_names(written: &[String]) -> String {
    if written.is_empty() {
        "none".to_string()
    } else {
        written.join(", ")
    }
}

/// 证明调用方已持有 [`CLI_SYNC_LOCK`] 的零开销令牌。
///
/// 所有需要与 CLI shim / PATH 同步串行化的设置事务和资源操作均作为
/// `CliSyncScope` 的方法暴露，在编译期杜绝漏锁调用与锁内重入死锁。
pub struct CliSyncScope {
    _private: (),
}

impl CliSyncScope {
    /// 按当前 store 设置同步命令行集成与工具链接管资源。
    pub(crate) fn sync_from_settings(&self, app_handle: &AppHandle) -> Result<(), String> {
        let setting = config::get_store_dat_setting(app_handle);
        if setting.cli_link_enabled {
            ensure_locked(app_handle)?;
        } else {
            remove_locked(app_handle)?;
        }
        Ok(())
    }

    /// 在已持锁上下文内执行设置事务；当 `sync_cli` 为 `true` 时，
    /// 先暂存变更字段再按新设置同步 shim / PATH，失败时自动先回滚设置再恢复资源。
    pub(crate) fn commit_setting<F>(
        &self,
        app_handle: &AppHandle,
        sync_cli: bool,
        mutate: F,
    ) -> Result<config::Setting, String>
    where
        F: FnOnce(&mut config::Setting),
    {
        let (setting, ()) = config::commit_setting_transaction(
            app_handle,
            config::RollbackErrorPolicy::LogOnly,
            mutate,
            |_| {
                if sync_cli {
                    self.sync_from_settings(app_handle)
                } else {
                    Ok(())
                }
            },
            |_| {
                if sync_cli {
                    self.sync_from_settings(app_handle)
                } else {
                    Ok(())
                }
            },
        )?;
        Ok(setting)
    }

    /// 完整撤销本机命令集成：删除 DSH 创建且未被他方修改的 shim 与 PATH 条目，
    /// 并落盘关闭接管，重启后不恢复；用户命令与无法确认归属的资源保持不变。
    pub(crate) fn revoke(&self, app_handle: &AppHandle) -> Result<CliLinkStatus, String> {
        let (_, status) = config::commit_setting_transaction(
            app_handle,
            config::RollbackErrorPolicy::AppendToError,
            |attempted| {
                attempted.cli_link_enabled = false;
                attempted.tool_takeover = config::ToolTakeoverSetting {
                    node: false,
                    npm: false,
                    pnpm: false,
                };
                attempted.toolchain_mode = config::TOOLCHAIN_MODE_AUTO.to_string();
                attempted.toolchain_overrides.clear();
                attempted.toolchain_selected = config::ToolchainOverrideSetting::default();
            },
            |_| {
                remove_locked(app_handle)?;
                let bin_dir = get_bin_dir(app_handle);
                ownership::update_ownership(&bin_dir, |file| {
                    file.revoked = true;
                    file.last_applied_at = Some(ownership::now_rfc3339());
                })?;
                Ok(get_status(app_handle))
            },
            |_| self.sync_from_settings(app_handle),
        )?;
        Ok(status)
    }
}

/// 串行化命令行集成与工具链接管的「读设置 -> 暂存 -> 应用资源 -> 广播」流程，
/// 避免旧的状态刷新在关闭集成后重新写回 shim / PATH。
pub fn with_cli_sync<T>(f: impl FnOnce(&CliSyncScope) -> T) -> T {
    let _guard = CLI_SYNC_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let scope = CliSyncScope { _private: () };
    f(&scope)
}

/// 命令行集成状态（设置页展示）
#[derive(Debug, Clone, Serialize, specta::Type)]
pub struct CliLinkStatus {
    /// 用户开关（Setting.cli_link_enabled）
    pub enabled: bool,
    /// 主 shim 文件是否存在
    pub shim_exists: bool,
    /// bin 目录是否已在用户 PATH 中注册
    pub path_registered: bool,
    /// 检测到用户自行安装的同名 `dsh`（未被覆盖，已保留）
    pub user_dsh_preserved: bool,
    /// bin 目录绝对路径
    pub bin_dir: String,
    /// 主 shim 文件绝对路径
    pub shim_path: String,
}

/// 当前命令行集成状态
pub fn get_status<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> CliLinkStatus {
    let setting = config::get_store_dat_setting(app_handle);
    let shim_path = get_shim_path(app_handle);
    let bin_dir = get_bin_dir(app_handle);
    CliLinkStatus {
        enabled: setting.cli_link_enabled,
        shim_exists: shim_path.is_file(),
        path_registered: path_registered(app_handle),
        // 安装集成时若在 shim 路径检测到用户自装的同名 dsh，则已被保留、未被覆盖
        user_dsh_preserved: user_dsh_preserved(&bin_dir),
        bin_dir: bin_dir.to_string_lossy().into_owned(),
        shim_path: shim_path.to_string_lossy().into_owned(),
    }
}

/// 启用并确保命令行集成完整（幂等，可随时重跑自愈）
///
/// 只做 shim 生成与 PATH 注册，不要求 node/dsh/pnpm 已安装——运行时缺失时
/// shim 会给出友好报错，因此安装前后调用都是安全的。
fn ensure_locked(app_handle: &AppHandle) -> Result<CliLinkStatus, String> {
    // 保证 DSH_HOME 目录存在（shim 会写入该路径）
    let dsh_home = config::get_dsh_data_path(app_handle);
    fs::create_dir_all(&dsh_home).map_err(|e| format!("create dsh home failed: {e}"))?;

    let bin_dir = get_bin_dir(app_handle);
    let written = write_shims(app_handle, &bin_dir)?;
    // 开发（debug）构建不注册用户 PATH：bin 目录与 PATH 是共享的用户级状态，
    // 由生产版维护；开发版只写 shim（debug 下仅 pnpm shim，见 write_shims），
    // 既不增删 PATH 条目、也不覆盖生产的 dsh shim，避免干扰生产命令行集成。
    if cfg!(debug_assertions) {
        log::info!(
            "CLI shims ensured at {}: {} (debug build: PATH registration skipped)",
            bin_dir.display(),
            shim_names(&written)
        );
        return Ok(get_status(app_handle));
    }
    register_path(app_handle)?;

    log::info!(
        "CLI shims ensured at {}: {}",
        bin_dir.display(),
        shim_names(&written)
    );
    log::info!("CLI links ensured at {}", bin_dir.display());
    Ok(get_status(app_handle))
}

/// 仅确保 shim 文件存在（写入 bin 目录，不注册用户 PATH）。
///
/// 供预装插件等应用内部流程使用：需要 `pnpm`/`dsh` 可被子进程解析，
/// 但不希望改动用户的 PATH 注册（避免与"命令行集成"开关状态不一致）。
pub fn ensure_shims(app_handle: &AppHandle) -> Result<(), String> {
    with_cli_sync(|_| {
        let bin_dir = get_bin_dir(app_handle);
        let written = write_shims(app_handle, &bin_dir)?;
        log::info!(
            "CLI shims ensured at {}: {}",
            bin_dir.display(),
            shim_names(&written)
        );
        Ok(())
    })
}

/// 确保内部插件安装专用 pnpm shim 存在；返回其目录供子进程 PATH 前置。
pub(crate) fn ensure_internal_pnpm_shims(app_handle: &AppHandle) -> Result<PathBuf, String> {
    with_cli_sync(|_| {
        let (dir, written) = super::shim::ensure_internal_pnpm_shims(app_handle)?;
        log::info!(
            "internal plugin pnpm shims ensured at {}: {}",
            dir.display(),
            shim_names(&written)
        );
        Ok(dir)
    })
}

/// 禁用并清理命令行集成（删除 shim + 移除 PATH 注册）
fn remove_locked(app_handle: &AppHandle) -> Result<CliLinkStatus, String> {
    // 开发（debug）构建不删除 shim、不注销 PATH：这些是共享的用户级状态，
    // 由生产版维护——开发版执行清理会让正在运行的生产版命令行集成失效。
    if cfg!(debug_assertions) {
        let bin_dir = get_bin_dir(app_handle);
        remove_shims(&bin_dir)?;
        log::info!(
            "debug CLI shims removed at {} (shared release PATH state kept)",
            bin_dir.display()
        );
        return Ok(get_status(app_handle));
    }
    let bin_dir = get_bin_dir(app_handle);
    // 删除清单一律由 shim 写入侧维护：关闭集成后连 `node` 启动器也要删掉，
    // 否则终端与其它应用解析到的 `node` 仍是随包 Electron（issue #1486）。
    remove_shims(&bin_dir)?;

    unregister_path(app_handle)?;

    log::info!("dsh/pnpm CLI links removed");
    Ok(get_status(app_handle))
}

/// 本机命令集成资源所有权状态（供设置页展示与迁移差异报告）。
pub fn ownership_status<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> OwnershipStatus {
    let bin_dir = get_bin_dir(app_handle);
    let file = ownership::read_ownership(&bin_dir);
    let mut managed = Vec::new();
    #[cfg(windows)]
    let command_names: &[(&str, &str)] = &[
        (super::shim::SHIM_CMD_NAME, "dsh"),
        (super::shim::NODE_SHIM_CMD_NAME, "node"),
        (super::shim::NPM_SHIM_CMD_NAME, "npm"),
        (super::shim::NPX_SHIM_CMD_NAME, "npx"),
        (super::shim::PNPM_SHIM_CMD_NAME, "pnpm"),
    ];
    #[cfg(not(windows))]
    let command_names: &[(&str, &str)] = &[
        (super::shim::SHIM_SH_NAME, "dsh"),
        (super::shim::NODE_SHIM_SH_NAME, "node"),
        (super::shim::PNPM_SHIM_SH_NAME, "pnpm"),
    ];
    for (name, command) in command_names {
        let path = bin_dir.join(name);
        if super::shim::is_generated_shim(&path) && !managed.iter().any(|item| item == command) {
            managed.push((*command).to_string());
        }
    }
    let mut diffs = file.diffs.clone();
    for diff in unowned_path_diffs(app_handle) {
        if !diffs.contains(&diff) {
            diffs.push(diff);
        }
    }
    OwnershipStatus {
        modified: !managed.is_empty() || path_registered(app_handle),
        managed_commands: managed,
        last_applied_at: file.last_applied_at,
        diffs,
        path_owned: file.path_registered,
    }
}

/// 按当前设置同步命令行集成与工具链接管（启动、环境页刷新、设置变更共用）。
pub fn sync_from_settings(app_handle: &AppHandle) -> Result<(), String> {
    with_cli_sync(|sync| sync.sync_from_settings(app_handle))
}

/// 清理 DSH 内部持久 PATH 条目：只移除有所有权记录的条目，并返回剩余差异。
pub fn cleanup_persistent_path(app_handle: &AppHandle) -> Result<Vec<String>, String> {
    with_cli_sync(|_| {
        unregister_path(app_handle)?;
        Ok(ownership_status(app_handle).diffs)
    })
}
