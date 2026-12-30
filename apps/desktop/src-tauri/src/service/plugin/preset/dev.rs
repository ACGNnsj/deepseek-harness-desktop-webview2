use super::*;

/// debug workspace 插件 package.json 中用于生成内置元数据的字段。
#[cfg(debug_assertions)]
#[derive(Clone, Deserialize, Default)]
pub(super) struct DevPluginPackageJson {
    #[serde(default)]
    name: Option<String>,
    /// `private: true` 的包（bundler、工具包与演示占位插件）不参与内置插件发现
    #[serde(default)]
    private: bool,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    repository: Option<serde_json::Value>,
    #[serde(default)]
    dsh: Option<serde_json::Value>,
}

#[cfg(debug_assertions)]
pub(super) struct DevPluginCandidate {
    pub(super) info: PreinstallPluginInfo,
    pub(super) directory: PathBuf,
}

#[cfg(debug_assertions)]
pub(in crate::service::plugin) fn dev_plugins_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("packages")
}

#[cfg(debug_assertions)]
pub(super) fn dev_repo_url(manifest: &DevPluginPackageJson) -> String {
    let repository = manifest.repository.as_ref().and_then(|repository| {
        repository
            .as_str()
            .or_else(|| repository.get("url").and_then(serde_json::Value::as_str))
    });
    repository
        .or(manifest.homepage.as_deref())
        .map(crate::service::plugin::watch::normalize_repo_url)
        .unwrap_or_default()
}

/// 扫描指定 workspace 根目录下的开发插件。
///
/// 只有 package.json 可解析、非私有（无 `private: true`）、name 非空且 `dsh` 是
/// 对象的目录才是内置插件；扫描失败只跳过当前目录，不阻断桌面端启动。目录名不
/// 参与插件身份判定，因此 package.name 与目录名不一致时仍使用真实 npm 包名作为
/// id、依赖键和 node_modules 路径。`private: true` 的包（bundler、工具包与演示
/// 占位插件）不是可发布的内置插件，即使含 `dsh` 也一并忽略。
#[cfg(debug_assertions)]
pub(super) fn discover_dev_internal_plugins_at(root: &Path) -> Vec<DevPluginCandidate> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|file_type| file_type.is_dir())
                .map(|_| entry)
        })
        .collect();
    entries.sort_by_key(|entry| entry.file_name());

    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter_map(|entry| {
            let directory = entry.path();
            let manifest_path = directory.join("package.json");
            let raw = std::fs::read_to_string(&manifest_path).ok()?;
            let manifest = match serde_json::from_str::<DevPluginPackageJson>(&raw) {
                Ok(manifest) => manifest,
                Err(error) => {
                    log::warn!(
                        "DEV_INTERNAL_PLUGIN_MANIFEST_INVALID: {}: {error}",
                        manifest_path.display()
                    );
                    return None;
                }
            };
            if manifest.private {
                return None;
            }
            if !manifest
                .dsh
                .as_ref()
                .is_some_and(serde_json::Value::is_object)
            {
                return None;
            }
            // 先借出 repository/homepage 计算 repo_url，再消费 name / description：
            // 三者都来自同一 manifest，顺序错开会在部分移动后再借用。
            let repo_url = dev_repo_url(&manifest);
            let name = manifest.name.filter(|name| !name.trim().is_empty())?;
            if !seen.insert(name.clone()) {
                log::warn!("DEV_INTERNAL_PLUGIN_DUPLICATE: {name}");
                return None;
            }
            let info = PreinstallPluginInfo {
                id: name.clone(),
                spec: name.clone(),
                internal: true,
                package: Some(name.clone()),
                name: name.clone(),
                description: manifest.description.unwrap_or_default().into(),
                repo_url,
                recommended: false,
                fix: false,
                new: false,
                default_checked: false,
                default_unchecked: false,
                version: None,
                win_only: false,
            };
            Some(DevPluginCandidate { info, directory })
        })
        .collect()
}

#[cfg(debug_assertions)]
pub(super) fn discover_dev_internal_plugins() -> Vec<DevPluginCandidate> {
    discover_dev_internal_plugins_at(&dev_plugins_root())
}

/// 按 id 定位仓库根 `packages/<name>` 下的开发插件源码目录（debug 专用）。
///
/// 返回整个扫描结果再按 id 匹配：发现的候选已由 package.json 校验过，因此命中即
/// 目录有效。重扫描是磁盘开销，但仅 debug 构建、且目录数很少，安全。
#[cfg(debug_assertions)]
pub(super) fn dev_plugin_dir(id: &str) -> Option<PathBuf> {
    discover_dev_internal_plugins()
        .into_iter()
        .find(|candidate| candidate.info.id == id)
        .map(|candidate| candidate.directory)
}

/// 把仓库根 `packages/*` 发现的内置插件合并进清单的 `plugins.built-in` 静态条目。
///
/// 同名 dev 候选覆盖静态条目（开发时以仓库源码为准，安装目标指到 `packages/`）；
/// 未在静态清单中出现的 dev 插件会被追加，保证 debug 观察到的内置插件集合
/// 以仓库源码为准，与 release（只认随包分发的静态清单）共用同一套安装/自愈逻辑。
#[cfg(debug_assertions)]
pub(super) fn merge_dev_internal_plugins(internal: Vec<PreinstallPluginInfo>) -> Vec<PreinstallPluginInfo> {
    merge_dev_internal_plugins_at(&dev_plugins_root(), internal)
}

/// [`merge_dev_internal_plugins`] 的根目录参数化版本，便于单测注入临时扫描根。
#[cfg(debug_assertions)]
pub(super) fn merge_dev_internal_plugins_at(
    root: &Path,
    mut internal: Vec<PreinstallPluginInfo>,
) -> Vec<PreinstallPluginInfo> {
    let mut by_id: std::collections::HashMap<String, DevPluginCandidate> =
        discover_dev_internal_plugins_at(root)
            .into_iter()
            .map(|candidate| (candidate.info.id.clone(), candidate))
            .collect();
    for plugin in internal.iter_mut() {
        if let Some(candidate) = by_id.remove(&plugin.id) {
            // 版本区间是发布侧对核心的计划（清单声明），dev 候选不带该字段，覆盖时沿用静态条目。
            let version = plugin.version.take();
            *plugin = candidate.info;
            plugin.version = version;
        }
    }
    internal.extend(by_id.into_values().map(|candidate| candidate.info));
    internal
}

