//! shim 脚本内容生成与落盘：`dsh` / `pnpm` 的 cmd、ps1、sh 包装脚本。
//!
//! 模块划分：
//! - [`templates`]：共享脚本片段常量（node 解析、用户优先逻辑）
//! - [`build`]：各平台 shim 构建函数（纯函数，便于测试）
//! - [`write`]：落盘（生成标记识别、悬空符号链接、用户文件保留）
//!
//! shim 文本必须全英文：cmd/ps1 按系统代码页解析，中文注释会乱码成命令执行。

use crate::app_services::ensure_services;
use crate::config;
use crate::AppHandle;
use dsh_cli_shim::build::ShimPaths;
use std::path::{Path, PathBuf};
use tauri::Runtime;

pub use dsh_cli_shim::{
    INTERNAL_PNPM_SHIM_DIR_NAME, is_generated_shim, remove_shims, trusted_pnpm_shim_dir,
    user_dsh_preserved,
};
#[cfg(test)]
pub use dsh_cli_shim::{
    escape_path_cmd, escape_path_ps1, escape_path_sh, portable_path_cmd,
    write_internal_pnpm_shim_at, write_shims_at,
};
#[cfg(windows)]
pub use dsh_cli_shim::{
    NODE_SHIM_CMD_NAME, NPM_SHIM_CMD_NAME, NPX_SHIM_CMD_NAME, PNPM_SHIM_CMD_NAME, SHIM_CMD_NAME,
};
#[cfg(all(windows, test))]
pub use dsh_cli_shim::{
    CONSOLE_PRELOAD_NAME, NPM_SHIM_PS1_NAME, NPX_SHIM_PS1_NAME, PNPM_SHIM_PS1_NAME, SHIM_PS1_NAME,
};
#[cfg(unix)]
pub use dsh_cli_shim::{NODE_SHIM_SH_NAME, PNPM_SHIM_SH_NAME, SHIM_SH_NAME};

/// shim 生成时烘焙的依赖路径：按依赖映射表解析，可能指向 AppData 之外的任意
/// 位置（如安装目录的 `resources/*` 捆绑副本）。
pub fn shim_paths<R: Runtime>(
    app_handle: &AppHandle<R>,
    bin_dir: &Path,
) -> Result<ShimPaths, String> {
    // 运行时只有一个：随包 Electron（Node 模式）。若取不到就整体失败——
    // 烘焙一个不存在的路径只会让 shim 在用户终端里静默失效。
    let node_bin = config::node_executable(app_handle)?;
    // issue #1530 / #1731：系统信任库开关只下发给认识它的运行时（不认识会让 node
    // 以 bad option 拒绝启动），并且只落在各 shim 自己 node 的 argv 上，不经
    // NODE_OPTIONS 泄漏给 pnpm 派生的 lifecycle 子进程。
    let system_ca = config::proxy::node_path_supports_system_ca(
        &ensure_services(app_handle).caches,
        &node_bin,
    );
    // 本机有版本兼容的原生 Node 时优先用它（issue #1739）：Electron 是 GUI 镜像、
    // 没有控制台，工具树不该落在它上面。
    #[cfg(windows)]
    let user_node = super::path::find_user_node(bin_dir);
    #[cfg(not(windows))]
    let user_node: Option<PathBuf> = {
        let _ = bin_dir;
        None
    };
    let toolchain = crate::service::toolchain::resolve(app_handle, None);
    let tool_node = toolchain
        .node
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let npm_cli = toolchain
        .npm
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let pnpm_cli = toolchain
        .pnpm
        .path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let pnpm_native = toolchain.pnpm.native && pnpm_cli.is_some();
    let tool_node_electron = toolchain.node.source == crate::service::toolchain::ToolSource::Bundled;
    Ok(ShimPaths {
        node_bin,
        tool_node,
        tool_node_electron,
        npm_cli,
        pnpm_cli,
        pnpm_native,
        npm_candidates: toolchain
            .npm
            .candidates_checked
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect(),
        pnpm_candidates: toolchain
            .pnpm
            .candidates_checked
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect(),
        node_takeover: toolchain.node.takeover_enabled,
        npm_takeover: toolchain.npm.takeover_enabled,
        pnpm_takeover: toolchain.pnpm.takeover_enabled,
        dsh_bin: config::get_dsh_binary_path(app_handle),
        pnpm_bin: config::get_pnpm_binary_path(app_handle),
        bundled_git_dir: bundled_git_dir(app_handle),
        system_ca,
        user_node,
        hide_console: false,
    })
}
/// 捆绑 MinGit 的 `cmd` 目录（系统 Git 缺 HTTPS helper 时由 shim 注入 PATH）。
#[cfg(windows)]
fn bundled_git_dir<R: Runtime>(app_handle: &AppHandle<R>) -> Option<PathBuf> {
    config::get_mingit_binary_path(app_handle)
        .parent()
        .map(Path::to_path_buf)
}
#[cfg(not(windows))]
fn bundled_git_dir<R: Runtime>(_app_handle: &AppHandle<R>) -> Option<PathBuf> {
    None
}
/// 将 shim 文件写入 bin 目录；目标已存在但非本应用生成的同名文件时跳过（保留）。
/// 目标为悬空符号链接时先移除链接再写入（链接目标已失效，保留只会让写入
/// 报 ENOENT）。
///
/// 覆盖式仅针对本应用生成的 shim（自愈时内容与当前安装一致）；用户手动放置的
/// 同名 `dsh`/`pnpm` 一律保留不动，避免覆盖用户自己的安装与配置。
pub fn write_shims<R: Runtime>(
    app_handle: &AppHandle<R>,
    bin_dir: &Path,
) -> Result<Vec<String>, String> {
    let paths = shim_paths(app_handle, bin_dir)?;
    dsh_cli_shim::write::write_shims_at(bin_dir, &paths, &config::get_dsh_data_path(app_handle))
}
/// 内部插件安装专用 pnpm shim 的路径：固定落在应用 bin 目录下的独立子目录，
/// 因此不依赖用户是否开启 pnpm takeover，也不会把 pnpm 抢到用户终端里。
pub fn internal_pnpm_shim_dir<R: Runtime>(app_handle: &AppHandle<R>) -> PathBuf {
    super::get_bin_dir(app_handle).join(INTERNAL_PNPM_SHIM_DIR_NAME)
}
/// 内部插件安装专用 pnpm shim 的路径表：始终直指随包 Electron 与 bundled pnpm，
/// 不经过工具链探测结果，避免用户 pnpm 目录/环境把实际安装带回代理。
fn internal_pnpm_shim_paths<R: Runtime>(app_handle: &AppHandle<R>) -> Result<ShimPaths, String> {
    let node_bin = config::node_executable(app_handle)?;
    let system_ca = config::proxy::node_path_supports_system_ca(
        &ensure_services(app_handle).caches,
        &node_bin,
    );
    Ok(ShimPaths {
        node_bin,
        tool_node: None,
        tool_node_electron: false,
        npm_cli: None,
        pnpm_cli: None,
        pnpm_native: false,
        npm_candidates: Vec::new(),
        pnpm_candidates: Vec::new(),
        node_takeover: false,
        npm_takeover: false,
        pnpm_takeover: false,
        dsh_bin: config::get_dsh_binary_path(app_handle),
        pnpm_bin: config::get_pnpm_binary_path(app_handle),
        bundled_git_dir: bundled_git_dir(app_handle),
        system_ca,
        user_node: None,
        hide_console: false,
    })
}
/// 确保内部插件安装专用 pnpm shim 存在并与当前 bundled pnpm / Electron 路径一致。
pub fn ensure_internal_pnpm_shims<R: Runtime>(
    app_handle: &AppHandle<R>,
) -> Result<(PathBuf, Vec<String>), String> {
    let shim_dir = internal_pnpm_shim_dir(app_handle);
    let paths = internal_pnpm_shim_paths(app_handle)?;
    let written = dsh_cli_shim::write_internal_pnpm_shim_at(&shim_dir, &paths)?;
    Ok((shim_dir, written))
}
/// 公共 bin 目录中由 DSH 生成且可执行的 pnpm shim 所在目录；外来文件不可信。
pub fn trusted_public_pnpm_shim_dir<R: Runtime>(app_handle: &AppHandle<R>) -> Option<PathBuf> {
    let bin_dir = super::get_bin_dir(app_handle);
    trusted_pnpm_shim_dir(&bin_dir).then_some(bin_dir)
}
