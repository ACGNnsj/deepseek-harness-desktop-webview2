use crate::config;
use crate::service::fs_guard;
use crate::AppHandle;
use base64::Engine;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use std::fs;
use std::path::{Path, PathBuf};
pub mod migrate;
pub(crate) mod mutation;
/// 桌面端默认档案（内置，不可删除，首装默认选中）
pub const DEFAULT_PROFILE: &str = "desktop";
pub const DESKTOP_PROFILE: &str = DEFAULT_PROFILE;
/// dsh 自身的默认档案（上游模板，桌面端不特殊对待）
pub const WEB_PROFILE: &str = "web";
pub(crate) fn carrier_node_args(desktop_host: bool) -> [std::ffi::OsString; 2] {
    let source = base64::engine::general_purpose::STANDARD.encode(include_str!("carrier.mjs"));
    [
        "--input-type=module".into(),
        format!(
            "--eval=import('data:text/javascript;base64,{source}').then(m=>m.main({desktop_host}))"
        )
        .into(),
    ]
}
/// 新建档案的初始 bundles：web 模板（`@deepseek-ai/dsh-base` +
/// `@deepseek-ai/dsh-web-app`，与 dsh-app-boot `PROFILE_TEMPLATES.web` 一致）。
/// 桌面端内嵌的是 dsh web 应用，新档案不带 `dsh-web-app` 将无法渲染任何界面。
const WEB_PROFILE_BUNDLES: [&str; 2] = ["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app"];
/// 桌面端默认追加的官方可选 bundle：官方工作树（`create_worktree` 工具 +
/// `ctx.worktrees` 运行时）与官方插件市场（`pluginMarket` 服务 + 插件页发现标签）。
/// 上游把它们列为 optional bundle，默认不装配，需要档案显式登记才生效；桌面端
/// 在这里统一补上，行为等同于用户自己在插件页把它们打开。
const DESKTOP_DEFAULT_BUNDLES: [&str; 2] = [
    "@deepseek-ai/dsh-experimental-tool-worktree",
    "@deepseek-ai/dsh-experimental-plugin-market-bundle",
];
/// 每个档案只播种一次桌面默认 bundle 的标记文件。播种完成后，用户在插件页
/// 关闭官方默认 bundle（或删除市场配置）必须保持关闭，不能在启动、升级或
/// 重复准备档案时自动补回。
const PROFILE_DEFAULTS_MARKER: &str = ".default-bundles-seeded";
const PROFILE_DEFAULTS_MARKER_CONTENT: &str = "1\n";
/// 插件市场服务行（官方 market bundle 的 `cordis.patch.yml` 插入项）。
const PLUGIN_MARKET_ENTRY_ID: &str = "plugin-market";
/// 桌面端默认的社区插件目录源。
const DEFAULT_PLUGIN_MARKET_INDEX: &str =
    "https://cdn.jsdelivr.net/npm/dsh-plugin-catalog/index.json";
/// CLI 侧其它 surface 的 bundle（dsh-app-boot `PROFILE_TEMPLATES` 中除 web 外的
/// 模板）。它们与 web 层存在同名 insert 行（如 `code-runtime`），把 web 层叠加到
/// 这类档案上会让 loader 抛 `duplicate loader entry` 硬崩溃，因此核心 bundle 层
/// 自愈必须避开它们（见 [`ensure_profile_core_bundles`]）。
const NON_WEB_SURFACE_BUNDLES: [&str; 4] = [
    "@deepseek-ai/dsh-headless",
    "@deepseek-ai/dsh-acp-app",
    "@deepseek-ai/dsh-sdk-app",
    "@deepseek-ai/dsh-sdk-minimal",
];
/// dsh `initProfile` 生成的空 patch 层（与官方一致）
const PROFILE_PATCH_TEMPLATE: &str = "# Your patch layer for this dsh profile, applied after every bundle layer:\n# a top-level YAML array of loader patch entries (id-targeted config\n# overrides, disables, and insert lists; `!!js` expressions allowed).\n[]\n";
/// dsh `initProfile` 生成的 pnpm 设置（与官方一致）
const PROFILE_PNPM_WORKSPACE: &str =
    "packages:\n  - .\n\nnodeLinker: hoisted\nautoInstallPeers: false\n\n# The desktop runtime intentionally reviews this fresh transitive release.\nminimumReleaseAgeExclude:\n  - zod@4.4.3\n";
/// 档案行（序列化 camelCase 给前端）
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// 档案 id（目录名，npm 包名语义）
    pub id: String,
    /// 展示名（manifest.name 去 `dsh-profile-` 前缀，缺失回落 id）
    pub name: String,
    /// 是否 dsh 默认档案（web）
    pub default: bool,
    /// 是否桌面端内置档案（Desktop，可重置不可删除）
    pub builtin: bool,
    /// 是否当前使用中的档案
    pub active: bool,
}
/// 指定档案的目录（`$DSH_HOME/profiles/<id>`）
pub fn profile_dir_of<R: tauri::Runtime>(app_handle: &AppHandle<R>, id: &str) -> PathBuf {
    config::get_dsh_data_path(app_handle)
        .join("profiles")
        .join(id)
}
/// pnpm 11 的最小发布时间策略会在 registry 元数据短暂不可用时把已审查的
/// lockfile 条目误判为违规。zod 是当前 Harness runtime closure 中的已审查条目，
/// 仅豁免 lockfile 使用的精确版本，避免关闭整个 supply-chain policy。
const PROFILE_MINIMUM_RELEASE_AGE_EXCLUDES: [&str; 1] = ["zod@4.4.3"];
/// 当前使用的档案 id。
///
pub fn active_profile<R: tauri::Runtime>(app_handle: &AppHandle<R>) -> String {
    let stored = config::get_store_dat_setting(app_handle).active_profile;
    if !stored.is_empty()
        && stored != DEFAULT_PROFILE
        && profile_dir_of(app_handle, &stored).is_dir()
    {
        stored
    } else {
        DEFAULT_PROFILE.to_string()
    }
}
/// 读取档案 manifest 的展示名：`dsh-profile-<id>` → `<id>`（首字母大写）。
fn manifest_display_name(dir: &Path, id: &str) -> String {
    let raw = fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
        .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(String::from))
        .unwrap_or_default();
    let stripped = raw
        .strip_prefix("dsh-profile-")
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| raw);
    let fallback = id.to_string();
    let name = if stripped.is_empty() {
        fallback
    } else {
        stripped
    };
    // 首字母大写，与既有「Web」展示风格一致
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => name,
    }
}
/// 档案列表（含 active/default 标记）。
pub fn list<R: tauri::Runtime>(app_handle: &AppHandle<R>, active: &str) -> Vec<Profile> {
    let profiles_root = config::get_dsh_data_path(app_handle).join("profiles");
    let mut out: Vec<Profile> = Vec::new();
    if let Ok(entries) = fs::read_dir(&profiles_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // 跳过隐藏/系统目录（如 node_modules 回退链接区、.dsh 内部目录）
            if id.starts_with('.') || id == "node_modules" {
                continue;
            }
            out.push(Profile {
                id: id.to_string(),
                name: manifest_display_name(&path, id),
                default: id == WEB_PROFILE,
                builtin: id == DEFAULT_PROFILE,
                active: id == active,
            });
        }
    }
    if !out.iter().any(|p| p.id == DEFAULT_PROFILE) {
        out.push(Profile {
            id: DEFAULT_PROFILE.to_string(),
            name: "Desktop".to_string(),
            default: false,
            builtin: true,
            active: active == DEFAULT_PROFILE,
        });
    }
    // 稳定排序：默认档案在前，其余按 id 字典序
    out.sort_by_key(|p| (!p.default, p.id.clone()));
    out
}
/// 把展示名规范为档案 id：小写、非字母数字转 `-`（连续分隔符合并）、去首尾 `-`。
fn normalize_profile_id(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending_sep = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            if pending_sep && !out.is_empty() {
                out.push('-');
            }
            pending_sep = false;
            out.push(c);
        } else if c == ' ' || c == '-' || c == '_' {
            pending_sep = true;
        }
        // 其余字符（中文/符号）丢弃
    }
    out.trim_matches('-').to_string()
}
/// 新建档案：初始化 `$DSH_HOME/profiles/<id>`（manifest + patch + pnpm 设置）。
pub fn create(app_handle: &AppHandle, name: &str) -> Result<Profile, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("PROFILE_EMPTY_NAME: profile name is empty".to_string());
    }
    let id = normalize_profile_id(trimmed);
    if id.is_empty() {
        return Err("PROFILE_INVALID_NAME: profile name has no usable characters".to_string());
    }
    if id.len() > 64 {
        return Err("PROFILE_NAME_TOO_LONG: profile id exceeds 64 characters".to_string());
    }
    if id == DEFAULT_PROFILE {
        return Err("PROFILE_RESERVED: this name is reserved".to_string());
    }
    let dir = profile_dir_of(app_handle, &id);
    if dir.is_dir() {
        return Err(format!("PROFILE_EXISTS: profile {id} already exists"));
    }
    if let Err(error) = init_profile_dir(&dir, &id) {
        // 初始化中途失败会留下半成品目录，此后同名档案永远撞上 `PROFILE_EXISTS`：用户
        // 反复看到的只有「创建档案失败」，真实原因再也复现不出来。目录是本函数刚刚
        // 创建的（上面已确认不存在），因此整体回滚，让重试与首次尝试完全等价。
        if let Err(cleanup) = fs::remove_dir_all(&dir) {
            log::warn!("failed to roll back the half-initialized profile {id}: {cleanup}");
        }
        return Err(error);
    }
    Ok(Profile {
        id,
        name: trimmed.to_string(),
        default: false,
        builtin: false,
        active: false,
    })
}
/// 校验档案可切换并返回它在列表中的镜像，但不写入下次启动档案。
pub fn select<R: tauri::Runtime>(app_handle: &AppHandle<R>, id: &str) -> Result<Profile, String> {
    ensure_selectable(app_handle, id)?;
    list(app_handle, id)
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "PROFILE_NOT_FOUND: profile disappeared after switch".to_string())
}
/// 切换当前使用中的档案（持久化到桌面端 store，即下次启动的主窗口档案）。
pub fn set_active<R: tauri::Runtime>(app_handle: &AppHandle<R>, id: &str) -> Result<Profile, String> {
    ensure_selectable(app_handle, id)?;
    config::update_store_dat_setting(app_handle, |setting| {
        setting.active_profile = id.to_string();
    });
    select(app_handle, id)
}

// 路径安全：拒绝 `..`、绝对路径、分隔符（防御式——id 理论上来自
// normalize 产物，但 CLI/配置可能把任意字符串塞进设置），并用
// fs_guard::join_safe 组装档案根目录下的目标路径。
fn ensure_selectable<R: tauri::Runtime>(app_handle: &AppHandle<R>, id: &str) -> Result<(), String> {
    let profiles_root = config::get_dsh_data_path(app_handle).join("profiles");
    let dir = fs_guard::join_safe(&profiles_root, id)?;
    if id != DEFAULT_PROFILE && !dir.is_dir() {
        return Err(format!("PROFILE_NOT_FOUND: profile {id} does not exist"));
    }
    Ok(())
}
/// 确保引导档案目录存在且含核心 web bundle 层（以 `profiles_root` 注入，便于单测）。
///
/// 幂等且绝不覆盖：目录已存在（含 CLI 侧手动创建的同名档案）时复用其依赖、
/// 插件与补丁层，只补齐缺失的档案文件与核心 bundle 条目。**不能只判断目录是否
/// 存在**：`dsh plugin add` 对无 `package.json` 的目录会按 `DEFAULT_PROFILE_BUNDLES`
/// （仅 dsh-base）初始化，若把这种半初始化目录当作「已就绪」，缺失的
/// `@deepseek-ai/dsh-web-app` 会让桌面端此后每次启动都失败（issue #452）。
fn ensure_desktop_profile_with_root(profiles_root: &Path) -> Result<(), String> {
    init_profile_dir(&profiles_root.join(DESKTOP_PROFILE), DESKTOP_PROFILE)
}
/// 确保默认档案目录存在（幂等）。首次安装时 store 里的 `active_profile` 默认值
/// 就是 `desktop`（见 config::default_active_profile），因此这里只需按官方模板
/// 把目录建出来，无需任何改写用户选择的迁移动作。
pub fn ensure_desktop_profile(app_handle: &AppHandle) {
    let profiles_root = config::get_dsh_data_path(app_handle).join("profiles");
    if let Err(e) = ensure_desktop_profile_with_root(&profiles_root) {
        log::warn!("Desktop profile init failed: {e}");
    }
}
/// 删除档案（默认档案与使用中的档案不可删除）。
pub fn remove(app_handle: &AppHandle, id: &str, active: &str) -> Result<(), String> {
    if id == DEFAULT_PROFILE {
        return Err(
            "PROFILE_DEFAULT_NOT_REMOVABLE: the default profile cannot be removed".to_string(),
        );
    }
    if id == active || crate::service::workflow::instances::is_attached(id) {
        return Err(
            "PROFILE_ACTIVE_NOT_REMOVABLE: the active profile cannot be removed".to_string(),
        );
    }
    // 路径安全：ID 字符集白名单 + 目标必须位于 profiles 根目录内（防 `..` 穿越）
    let profiles_root = config::get_dsh_data_path(app_handle).join("profiles");
    let dir = fs_guard::safe_remove_target(&profiles_root, id)?;
    if !dir.is_dir() {
        return Err(format!("PROFILE_NOT_FOUND: profile {id} does not exist"));
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("PROFILE_REMOVE_FAILED: {e}"))
}

mod policy;
mod fs_ops;
mod bootstrap;
#[cfg(test)]
mod tests;

pub use policy::*;
pub use fs_ops::*;
pub use bootstrap::*;
