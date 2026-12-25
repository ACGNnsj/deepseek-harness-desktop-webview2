//! 预打包核心的多版本管理：列出、切换、下载历史版本、卸载。
//!
//! 磁盘布局：激活版本固定为 `dependencies/dsh`（既有代码全部依赖该路径），
//! 历史版本存放在 `dependencies/<tag>` 槽位，切换/卸载依赖既有版本行。本地
//! 核心的探测见 [`super::local`]，来源判定与活动入口见 [`super::source`]。
//!
//! 随包资源构建（离线包）不适用上面的目录互换：随包内核必须留在安装目录里
//! （`$Resources/dsh`，见 [`config::dependencies::bundled_core_dir`]），它在面板里
//! 作为固定置顶的「本地」行存在，切换只是把 `dsh` 依赖根指向目标槽位或指回随包内核。

use crate::app_services::{ensure_services};
use crate::AppHandle;
use crate::config;
use crate::service::{download, fs_guard, workflow};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::is_directory_core;
use super::legacy::preserve_directory_core;
use super::local::{find_user_dsh_bin, local_core};
use super::source::{
    CoreSource, HarnessCore, active_is_bundled, active_source, core_supports_bundled_plugins,
    ensure_app_core_supported,
};

/// 随包内核的行 id：面板据此置顶并标记「本地」，[`set_active`] 据此切回随包内核。
const BUNDLED_CORE_ID: &str = "app-bundled";

const SLOT_PRUNE_KEEP: usize = 2;

/// 与当前 `core_asar` 模式不一致的历史格式槽位保留数。
///
/// 这类槽位在当前模式下不会被加载（列表里判为「未下载」），留着只占磁盘；
/// 设为 0 后启动回收会把它们全部清掉，需要回退到旧格式时重新下载即可。
const LEGACY_FORMAT_PRUNE_KEEP: usize = 0;

/// `dependencies` 目录（下载的核心槽位与普通安装的 `dsh` 激活目录的共同父级）。
///
/// 位置由依赖根决定（默认 AppData，用户可搬到别的盘，见 `config::dependencies::deps_root`）：
/// 槽位是桌面端自己下载的产物，即使清单把激活核心托管到安装包资源（离线包
/// `$Resources/dsh`）也不能让下载产物写进安装目录——那里在 macOS `.app` 上是签名的
/// 只读内容、在 Linux deb 里属于 root，且会随应用升级被覆盖。
fn dependencies_dir<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> PathBuf {
    config::dependencies::deps_root(app_handle)
}

fn same_dir(left: &Path, right: &Path) -> bool {
    match (dunce::canonicalize(left), dunce::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => dunce::simplified(left) == dunce::simplified(right),
    }
}

fn npm_dependencies_dir<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> PathBuf {
    config::dependencies::npm_deps_root(app_handle)
}

fn asar_active_dir<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> PathBuf {
    dependencies_dir(app_handle).join("dsh")
}

fn running_npm<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> bool {
    config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH)
        .starts_with(npm_dependencies_dir(app_handle))
}

fn running_asar<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> bool {
    let active = dunce::simplified(&config::dependencies::active_root(
        app_handle,
        config::dependencies::DEP_DSH,
    ))
    .to_path_buf();
    active == dunce::simplified(&asar_active_dir(app_handle))
}

/// 槽位是否可用：盘上的形态必须与 `core_asar` 要求的一致（asar 模式下是归档、目录模式下
/// 是目录树），且入口存在。切换核心格式后旧槽位因此判为「未下载」，让安装流程重下。
fn installed_slot<R: tauri::Runtime>(dir: &Path, app: &AppHandle<R>) -> bool {
    config::core_archive_in(dir).is_some() == config::get_store_dat_setting(app).core_asar
        && config::core_entry_exists(&ensure_services(app).caches.catalogs,
            &config::dsh_binary_at(dir, app))
}

fn installed_asar_slot<R: tauri::Runtime>(dir: &Path, app: &AppHandle<R>) -> bool {
    config::core_archive_in(dir).is_some()
        && config::core_entry_exists(&ensure_services(app).caches.catalogs,
            &config::dsh_binary_at(dir, app))
}

fn installed_npm_slot<R: tauri::Runtime>(dir: &Path, app: &AppHandle<R>) -> bool {
    config::core_archive_in(dir).is_none()
        && config::core_entry_exists(&ensure_services(app).caches.catalogs,
            &config::dsh_binary_at(dir, app))
}

/// 槽位在盘上是否是一个完整安装（不限 asar / 目录形态），供过期槽位回收判定使用：
/// 已切换 `core_asar` 模式的旧格式槽位虽然不能被当前模式加载，但盘上仍是完整安装，
/// 属于可回收的历史槽位，而不是「未安装」。`dsh_binary_at` 本身两种形态都兼容，
/// 归档入口走 asar 索引校验、目录入口走存在性校验。
fn any_installed_slot<R: tauri::Runtime>(dir: &Path, app: &AppHandle<R>) -> bool {
    config::core_entry_exists(&ensure_services(app).caches.catalogs, &config::dsh_binary_at(dir,
        app))
}

fn existing_slot_dir_in(root: &Path, slot: &str) -> Option<PathBuf> {
    let path = safe_slot_path(root, slot).ok()?;
    path.is_dir().then_some(path)
}

/// 定位已下载的 asar 槽位：`dependencies/<tag>` 存在时返回该目录。
fn existing_slot_dir<R: tauri::Runtime>(app_handle: &AppHandle<R>, slot: &str) -> Option<PathBuf> {
    existing_slot_dir_in(&dependencies_dir(app_handle), slot)
}

fn existing_npm_slot_dir<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    slot: &str,
) -> Option<PathBuf> {
    existing_slot_dir_in(&npm_dependencies_dir(app_handle), slot)
}

/// 构造槽位路径，并拒绝越出 dependencies 根目录的既有路径或符号链接。
fn safe_slot_path(deps: &Path, tag: &str) -> Result<PathBuf, String> {
    fs_guard::validate_id(tag)?;
    let path = deps.join(tag);
    if path.exists() {
        fs_guard::ensure_within(&path, deps)?;
    }
    Ok(path)
}

/// 读取发行版目录 `package.json` 中 `@deepseek-ai/dsh` 依赖版本（历史槽位展示用）。
fn read_manifest_dsh_version(
    cache: &crate::config::asar::CatalogCache,
    dir: &Path,
) -> Option<String> {
    config::dsh_version_at(cache, &config::manifest_in(dir))
}

/// 核心列表：本地核心 + deepseek-harness-pkg 各发布版本（按版本去重）。
///
/// 版本行数据源为 GitHub releases（`fetch_dsh_pkg_releases`，最新在前，含
/// Pre-release label）：预览版（label 或 tag 命名，见 `download::is_preview_tag`）
/// 照常列出供手动下载安装，仅带「预览版」标记、不参与更新提示。pkg 仓库会对
/// 同一版本打多个 tag（含测试打包），这里按版本去重——同一版本只保留**最后一个**
/// tag，预览标记以保留的 tag 为准。releases 拉取失败（离线/限流）时回退 git
/// tags（无 label，预览标记按 tag 命名兜底），再失败降级为磁盘扫描，只列出
/// 本地、激活与已下载的历史版本。

mod catalog;
mod switch;
mod cleanup;
#[cfg(test)]
mod tests;

pub use catalog::*;
pub use switch::*;
pub use cleanup::*;
