//! 插件清单：读取随安装包分发的 `resources/manifest.jsonc` 的 `plugins` 节
//! （`preset` 社区预设、`built-in` 内置插件、`depercated` 弃用名单分开维护）；
//! 运行时合并为统一结构供安装、展示与自愈逻辑使用。
//! 清单缺失/损坏时报错并回落为空清单，不阻断启动。

use crate::AppHandle;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tauri::Manager;

use crate::config;
use crate::config::manifest::{Manifest, PluginDescription, PluginEntry, PluginVersion};

/// 插件静态信息，对应清单中的条目
#[derive(Debug, Clone)]
pub struct PreinstallPluginInfo {
    /// 前端主键 / 仓库跳转查找键
    pub id: String,
    /// 传给 `dsh plugin add` 的依赖形式（npm 包名或 git 依赖形式）
    pub spec: String,
    /// 版本区间声明：字符串形式或（插件版本区间 ↔ 核心版本区间）配对矩阵
    pub version: Option<PluginVersion>,
    /// 内置插件：条目来自发布清单，或 debug 下仓库根 `packages/*` 中带有
    /// 有效 `dsh` 对象的 workspace 包。内置插件固定从本地捆绑目录安装，启动时
    /// 强制核对「已安装 + 路径指向当前捆绑目录」，因此不出现在首次引导清单里。
    pub internal: bool,
    /// 安装进 profile 后实际出现在 `dependencies`/`bundles` 里的包名。
    /// 默认与 `id` 相同；scoped 包或 id 与包名不同时显式指定。
    pub package: Option<String>,
    pub name: String,
    pub description: PluginDescription,
    pub repo_url: String,
    /// 绿色「推荐」chip，默认勾选
    pub recommended: bool,
    /// 黄色「修复」chip，默认勾选（Windows 极简模式修复项）
    pub fix: bool,
    /// 预设新增标记
    pub new: bool,
    /// 无 chip 但默认勾选（不标「推荐」，首次引导仍直接勾上）
    pub default_checked: bool,
    /// 显式声明首次引导不默认勾选：仍可标「推荐」chip，但不预选（如 dsh-im）
    pub default_unchecked: bool,
    /// 仅 Windows 平台列出
    pub win_only: bool,
}

impl PreinstallPluginInfo {
    /// 当前核心是否已超出该预设声明的全部核心版本区间。
    ///
    /// 任一侧版本缺失或无法解析时按兼容处理：清单字段是发布侧提示，解析失败
    /// 不应把插件在界面上误标为「不支持当前核心」。
    pub(crate) fn unsupported_on(&self, core_version: Option<&str>) -> bool {
        self.version
            .as_ref()
            .is_some_and(|version| version.unsupported_on(core_version))
    }
}

/// 清单条目 → 统一插件信息：`checked` 是唯一真值，按前端预选语义派生出
/// 「默认勾选」与「显式不预选」两个标记。
fn plugin_info(entry: PluginEntry, internal: bool) -> PreinstallPluginInfo {
    let checked = entry.checked;
    PreinstallPluginInfo {
        id: entry.id,
        spec: entry.spec,
        version: entry.version,
        internal,
        package: entry.package,
        name: entry.name,
        description: entry.description,
        repo_url: entry.repo,
        recommended: entry.recommended,
        fix: entry.fix,
        new: entry.new,
        default_checked: checked && !entry.recommended,
        default_unchecked: !checked,
        win_only: entry.win_only,
    }
}


/// 内置插件 `package.json` 中本模块使用的字段。
#[derive(Deserialize)]
struct PluginPackageJson {
    #[serde(default)]
    description: String,
}

/// 内置插件描述的唯一真值：插件捆绑目录下 `package.json` 的 `description`。
///
/// 描述属于插件自身元数据，与发布到 npm 的那份 `package.json` 同源；清单
/// `plugins.built-in` 只登记「随包分发哪些插件」，不再重复登记描述，避免同一句话
/// 在两处各存一份、升级时互相漂移。debug 的 dev 发现与 release 的随包清单最终都落到
/// 同一个 `package.json`，两种构建因此得到同值。读取失败（目录缺失、JSON 损坏、
/// 描述为空）返回 `None`，调用方沿用清单登记的空描述——不阻断启动。
fn bundled_plugin_description(resources: Option<&Path>, id: &str) -> Option<String> {
    let dir = bundled_plugin_dir_from(resources, id)?;
    let raw = std::fs::read_to_string(dir.join("package.json")).ok()?;
    package_json_description(&raw)
}

/// [`bundled_plugin_description`] 的纯函数部分：从 `package.json` 原文取描述。
fn package_json_description(raw: &str) -> Option<String> {
    let manifest = serde_json::from_str::<PluginPackageJson>(raw).ok()?;
    let description = manifest.description.trim();
    (!description.is_empty()).then(|| description.to_string())
}


/// 内置插件的安装依赖形式：`link:<绝对路径>`（正斜杠、去尾部斜杠）。
///
/// 用 `link:` 而非 `file:`：pnpm 会把 `file:D:/...`（Windows 盘符冒号）当相对
/// 路径拼到 cwd 下（报 `scandir <cwd>\D:\... ENOENT`），而 `link:` 正确按绝对
/// 路径解析并建立目录联接（junction，改源码重启服务即热更新）。pnpm 按传入
/// 形式把 `link:` 依赖写入 profile 的 package.json；安装（`install.rs`）与启动
/// 自愈（`internal.rs`）共用这一规范形比对路径是否正确。
///
/// 生成前用 `dunce::simplified` 归一化 Windows 扩展长度路径前缀（`\\?\`
/// verbatim）：`resource_dir()` 在部分 Windows 环境返回 verbatim 形式，直接
/// 拼进 `link:` 会得到 `link://?/G:/...`，pnpm 会把 `//?/G:/...` 当作相对路径
/// 解析并生成 `..\?\G:\...` 的坏联接（内置插件重装死循环的根因），因此此处
/// 统一转成常规绝对路径。dunce 在非 Windows 平台是 no-op，跨平台安全。
pub(crate) fn bundled_dep_spec(dir: &std::path::Path) -> String {
    let normalized = dunce::simplified(dir).to_string_lossy().replace('\\', "/");
    format!("link:{}", normalized.trim_end_matches('/'))
}

/// 读取 `plugins.preset` / `plugins.built-in` 并合并；内部属性由清单节归属决定，
/// 不依赖条目字段。
///
/// **开发覆盖（仅 debug 构建）**：仓库根 `packages/*` 中非私有且含 `dsh` 对象的
/// workspace 包会按 id 覆盖静态内置清单条目，未登记的新插件一并追加，因此开发时
/// 观察到的内置插件集合以仓库源码为准，与 release（只认随包清单）逻辑一致。
pub(crate) fn load_presets(app_handle: &AppHandle) -> Vec<PreinstallPluginInfo> {
    let Some(manifest) = config::manifest::read(app_handle) else {
        return Vec::new();
    };
    presets_from_manifest(&manifest, app_handle.path().resource_dir().ok().as_deref())
}

pub(crate) fn presets_from_manifest(
    manifest: &Manifest,
    resources: Option<&Path>,
) -> Vec<PreinstallPluginInfo> {
    let mut plugins: Vec<PreinstallPluginInfo> = manifest
        .plugins
        .preset
        .iter()
        .cloned()
        .map(|entry| plugin_info(entry, false))
        .collect();
    let internal: Vec<PreinstallPluginInfo> = manifest
        .plugins
        .built_in
        .iter()
        .cloned()
        .map(|entry| plugin_info(entry, true))
        .collect();
    #[cfg(debug_assertions)]
    let internal = merge_dev_internal_plugins(internal);
    plugins.extend(internal.into_iter().map(|mut plugin| {
        if let Some(description) = bundled_plugin_description(resources, &plugin.id) {
            plugin.description = description.into();
        }
        plugin
    }));
    plugins
}

/// 读取弃用插件名单（`resources/manifest.jsonc` 的 `plugins.depercated`），返回
/// 已登记的预设插件 id 集合。
pub(crate) fn load_deprecated_ids(app_handle: &AppHandle) -> HashSet<String> {
    config::manifest::read(app_handle)
        .map(|manifest| manifest.plugins.deprecated.into_iter().collect())
        .unwrap_or_default()
}

/// 预装清单中某 id 对应的仓库地址
pub fn repo_url_of(app_handle: &AppHandle, id: &str) -> Option<String> {
    load_presets(app_handle)
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.repo_url)
}

/// FNV-1a 64 位哈希（无外部依赖，跨平台稳定）
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// 当前 `plugins` 节的内容指纹（十六进制 FNV-1a）。
///
/// 指纹只覆盖插件节：清单同时承载引擎版本、宠物与依赖映射规范，改宠物不应把用户
/// 重新拉回首次引导。清单缺失/不可读返回 None。
pub(crate) fn current_preset_hash(app_handle: &AppHandle) -> Option<String> {
    let manifest = config::manifest::read(app_handle)?;
    let canonical = serde_json::to_string(&manifest.plugins).ok()?;
    Some(format!("{:016x}", fnv1a(canonical.as_bytes())))
}

/// 是否需要进入预装插件引导：
/// - 引导从未完成（首启/中途退出）→ 需要
/// - 老用户升级无指纹基线（文件在）→ 弹一次建立基线
/// - 有基线且内容已变更 → 需要
/// - 文件缺失视为无变化，避免每次启动都弹空引导
pub(crate) fn preinstall_pending(app_handle: &AppHandle) -> bool {
    let setting = config::get_store_dat_setting(app_handle);
    if !setting.preinstall_done {
        return true;
    }
    match (
        setting.preset_hash.as_deref(),
        current_preset_hash(app_handle),
    ) {
        (None, Some(_)) => true,
        (Some(prev), Some(cur)) => prev != cur,
        _ => false,
    }
}


mod bundled;
#[cfg(debug_assertions)]
mod dev;
#[cfg(test)]
mod tests;

pub(crate) use bundled::{
    appimage_bundled_root, appimage_bundled_root_at, bundled_plugin_dir, bundled_plugin_dir_from,
    ensure_stable_bundled_root, remove_legacy_bundled_plugins,
};
#[cfg(test)]
use bundled::*;
#[cfg(debug_assertions)]
pub(super) use dev::dev_plugins_root;
#[cfg(debug_assertions)]
use dev::*;
