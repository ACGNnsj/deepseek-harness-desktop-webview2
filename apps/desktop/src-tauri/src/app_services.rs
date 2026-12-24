//! 按 `App` 实例托管的可变运行时状态与磁盘元数据缓存。
//!
//! 进程级 OS 单例（logger / single_instance / LIFETIME_JOB）、只读常量与正则、
//! 单调自增序列号继续保留为 `static`，不塞进这里。
//!
//! 生产入口由 `desktop::builder()` 在 `.build(context)` 前 `.manage(AppServices::default())`；
//! `ensure_services` 沿用 `desktop::window_session::ensure_registry` 的惰性兜底，
//! 让未走生产 builder 的 `mock_builder()` 单测零样板地拿到独立状态。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::Manager;

use crate::config::dependencies::DependencyMapping;
use crate::config::NodeVersionIdentity;
use crate::config::DshTheme;

#[derive(Default)]
pub struct DesktopServices {
    pub drop_grants: Mutex<crate::bridge::drop::DropGrantStore>,
    pub monitor: Mutex<crate::bridge::task_manager::Monitor>,
    pub clipboard_state: Mutex<crate::bridge::clipboard::ClipboardState>,
    #[cfg(target_os = "linux")]
    pub clipboard_sender:
        std::sync::Mutex<Option<std::sync::mpsc::Sender<crate::bridge::clipboard::x11_owner::Request>>>,
    pub install_lock: tokio::sync::Mutex<()>,
    pub pending_oauth: Mutex<Vec<(u64, String)>>,
    #[cfg(target_os = "macos")]
    pub current_policy: Mutex<Option<crate::desktop::activation::PolicyState>>,
    #[cfg(target_os = "macos")]
    pub pending_accessory: Mutex<bool>,
    #[cfg(target_os = "macos")]
    pub macos_fullscreen_menu_item: Mutex<Option<tauri::menu::MenuItem<tauri::Wry>>>,
    pub last_emitted_theme: Mutex<Option<DshTheme>>,
}

/// 磁盘元数据解析缓存：全部以「路径 + mtime」为键，切换 data_dir / deps_root
/// 后由 [`RuntimeCaches::invalidate_all`] 统一清空，避免陈旧缓存跨目录串用。
pub(crate) type SharedCatalogCache =
    Arc<Mutex<Option<HashMap<PathBuf, (u64, u64, Arc<crate::config::asar::Catalog>)>>>>;

#[derive(Clone, Default)]
pub struct RuntimeCaches {
    pub catalogs: SharedCatalogCache,
    pub mapping_lock: Arc<Mutex<()>>,
    pub dependency_cache: Arc<Mutex<Option<(PathBuf, u64, DependencyMapping)>>>,
    pub manifest_cache: Arc<Mutex<Option<(PathBuf, u64, crate::config::manifest::Manifest)>>>,
    pub node_version_cache: Arc<Mutex<Option<(NodeVersionIdentity, String)>>>,
    pub setting_lock: Arc<Mutex<()>>,
}

impl RuntimeCaches {
    pub fn invalidate_all(&self) {
        *self
            .catalogs
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        *self
            .dependency_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        *self
            .manifest_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        *self
            .node_version_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

#[derive(Default)]
pub struct WorkflowServices;

#[derive(Default)]
pub struct PluginServices;

#[derive(Default)]
pub struct DownloadServices;

#[allow(dead_code)]
#[derive(Default)]
pub struct AppServices {
    pub desktop: DesktopServices,
    pub caches: RuntimeCaches,
    pub workflow: WorkflowServices,
    pub plugin: PluginServices,
    pub download: DownloadServices,
}

/// 复用已注册的 `AppServices`；仅 `mock_builder()` 单测等未注册场景惰性创建。
pub(crate) fn ensure_services<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, AppServices> {
    if app.try_state::<AppServices>().is_none() {
        app.manage(AppServices::default());
    }
    app.state::<AppServices>()
}
