//! 安装包下载、完整性校验与交付系统处理器打开。
//!
//! 下载源顺序：用户配置的代理站 → 官方 GitHub 直连 → 内置代理镜像；第三方源同样
//! 仅在已取得可信摘要时才可使用。
//!
//! 下载源策略：先取 `expanded_assets` 页面的 SHA-256 摘要作为完整性凭据，再选择
//! 下载源——镜像兜底（GitHub 代理镜像）仅在已取得可信摘要时才可使用，否则宁可失败，
//! 防止第三方镜像投毒未被察觉；官方 GitHub 直连在摘要缺失时仍可按旧行为下载，
//! 下载后若有摘要则强制校验。

use crate::app_services::{DownloadServices, ensure_services};
use crate::AppHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use tauri::{Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::config;
use crate::service::workflow;

use super::meta::{LatestRelease, fetch_latest_release};
use super::version::current_version;
#[cfg(target_os = "linux")]
use super::version::{running_appimage, self_updatable};
use super::{DOWNLOAD_TIMEOUT_SECS, UPDATES_DIR};


mod prune;
mod download;
mod apply;
#[cfg(test)]
mod tests;

pub use prune::*;
pub use download::*;
pub use apply::*;
