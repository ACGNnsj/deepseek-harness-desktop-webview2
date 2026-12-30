use super::*;

/// 旧版内置插件资源目录名。作为查找回退保留（已装旧布局插件的自愈仍能命中），
/// 同时由 [`remove_legacy_bundled_plugins`] 在启动时清理升级残留的整目录副本。
pub(super) const BUNDLED_PLUGINS_DIR: &str = "internal-plugins";
/// 旧版预装插件资源目录名，仅用于启动迁移清理
pub(super) const LEGACY_BUNDLED_PLUGINS_DIR: &str = "preset-plugins";

/// 在资源根目录下定位某内置插件：pnpm deploy 将包放在 `node_modules/<name>`，
/// 旧版 `internal-plugins/<id>` 布局仅作为兼容回退。
pub(super) fn find_bundled_in_root(root: &std::path::Path, id: &str) -> Option<PathBuf> {
    let probe = |base: &std::path::Path| {
        let resources = base.join("resources");
        let deployed = resources.join("node_modules").join(id);
        if deployed.join("package.json").exists() {
            return Some(deployed);
        }
        let legacy = resources.join(BUNDLED_PLUGINS_DIR).join(id);
        if legacy.join("package.json").exists() {
            return Some(legacy);
        }
        let flat_legacy = base.join(BUNDLED_PLUGINS_DIR).join(id);
        flat_legacy
            .join("package.json")
            .exists()
            .then_some(flat_legacy)
    };
    probe(root).or_else(|| {
        let deployed = root.join("node_modules").join(id);
        deployed.join("package.json").exists().then_some(deployed)
    })
}

/// 定位内置插件捆绑目录：debug 优先命中仓库根 `packages/*` 源码目录；
/// release/兜底按 `resources/node_modules/<name>`（构建期 `pnpm deploy` 产物）查找，
/// 旧版 `resources/internal-plugins/<id>` 仅作兼容回退。
///
/// 用于安装（`install.rs` 生成 `link:` 依赖）与启动自愈（`internal.rs` 核对路径）。
///
/// **开发覆盖（仅 debug 构建）**：仓库根 `packages/*` 中非私有且含 `dsh` 对象的
/// 包自动成为内置插件，本函数对 id 命中即返回其源码目录 `packages/<dir>`——pnpm
/// `link:` 依赖是目录联接（junction），改源码 + 重启服务即热更新，无需提交子插件
/// git、无需构建期打包；仓库里不存在该 id 时回落随包目录，让开发与发布共用一套
/// 兜底逻辑。
pub(crate) fn bundled_plugin_dir(app_handle: &AppHandle, id: &str) -> Option<PathBuf> {
    let resources = app_handle.path().resource_dir().ok();
    if let Some(stable_root) = appimage_bundled_root(app_handle)
        && let Some(dir) = stable_bundled_dir(resources.as_deref(), &stable_root, id)
    {
        return Some(dir);
    }
    bundled_plugin_dir_from(resources.as_deref(), id)
}

/// AppImage 内置插件稳定副本根：`<app_data>/internal-plugins/<版本>`。
///
/// 只有 AppImage 需要：镜像每次启动都挂载到新的临时目录，随包资源路径随之变化
/// （issue #1411），直接拿它当 `link:` 目标会让启动自愈每次都判定路径失效、
/// 把全部内置插件重装一遍。其余安装方式的资源目录跨启动稳定，行为保持不变。
pub(crate) fn appimage_bundled_root(app_handle: &AppHandle) -> Option<PathBuf> {
    appimage_bundled_root_at(&config::get_base_dir(app_handle))
}

/// [`appimage_bundled_root`] 的数据目录版本：启动进程链路只持有数据目录，
/// 复用同一份门禁判定，不必再拿 AppHandle。
pub(crate) fn appimage_bundled_root_at(base: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let running = crate::service::update::version::running_appimage().is_some();
    #[cfg(not(target_os = "linux"))]
    let running = false;
    appimage_bundled_root_from(running, base)
}

pub(super) fn appimage_bundled_root_from(is_appimage: bool, base: &Path) -> Option<PathBuf> {
    is_appimage.then(|| {
        base.join(BUNDLED_PLUGINS_DIR)
            .join(env!("CARGO_PKG_VERSION"))
    })
}

/// 稳定副本命中即返回；副本缺失时先整棵复制随包部署树，再探测。
///
/// 复制失败只告警并返回 `None`：调用方回落到随包的挂载目录，本次启动照常可用，
/// 下次启动会再试一次，绝不阻断启动。
pub(super) fn stable_bundled_dir(resources: Option<&Path>, stable_root: &Path, id: &str) -> Option<PathBuf> {
    if let Some(dir) = stable_bundled_plugin_dir(stable_root, id) {
        return Some(dir);
    }
    let source = bundled_node_modules_root(resources)?;
    if let Err(error) = ensure_stable_bundled_root(stable_root, &source) {
        log::warn!("{error}");
        return None;
    }
    stable_bundled_plugin_dir(stable_root, id)
}

/// 随包部署树根：`<resource_dir>/resources/node_modules`（打包布局）优先，
/// 其次扁平布局 `<resource_dir>/node_modules`。
pub(super) fn bundled_node_modules_root(resources: Option<&Path>) -> Option<PathBuf> {
    let root = resources?;
    [
        root.join("resources").join("node_modules"),
        root.join("node_modules"),
    ]
    .into_iter()
    .find(|dir| dir.is_dir())
}

/// 稳定副本内某内置插件的目录：`<stable_root>/node_modules/<id>`。
///
/// 副本里必须保留 `node_modules` 这一层：插件目录的裸 import 依赖同级包解析
/// （构建期 `pnpm deploy` 的 hoisted 布局），换一层目录名就解析不到依赖。
pub(super) fn stable_bundled_plugin_dir(stable_root: &Path, id: &str) -> Option<PathBuf> {
    let dir = stable_root.join("node_modules").join(id);
    dir.join("package.json").is_file().then_some(dir)
}

/// 稳定副本的复制与 rename 必须独占：插件安装目标解析与启动自愈可能在同一进程内
/// 并发进入，共用同一个 `<root>.tmp-<pid>` 会互相删掉对方正在写的目录。
pub(super) static STABLE_COPY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 确保 `stable_root` 下有一份可用的随包部署树副本（`source` 即部署树的
/// `node_modules`）。
///
/// 先复制到 `<root>.tmp-<pid>` 再整体 rename：进程中途退出只会留下临时目录，
/// 不会被判定为就绪副本；rename 前若已存在不完整的同名目录则先清掉，避免半成品
/// 永久挡住重建。
pub(crate) fn ensure_stable_bundled_root(stable_root: &Path, source: &Path) -> Result<(), String> {
    let _guard = STABLE_COPY_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if stable_root_ready(stable_root) {
        return Ok(());
    }
    let Some(name) = stable_root.file_name() else {
        return Err(format!(
            "INTERNAL_PLUGINS_STABLE_COPY_FAILED: invalid stable root {}",
            stable_root.display()
        ));
    };
    let Some(parent) = stable_root.parent() else {
        return Err(format!(
            "INTERNAL_PLUGINS_STABLE_COPY_FAILED: invalid stable root {}",
            stable_root.display()
        ));
    };
    let staging = parent.join(format!(
        "{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "INTERNAL_PLUGINS_STABLE_COPY_FAILED: {}: {error}",
            parent.display()
        )
    })?;
    std::fs::remove_dir_all(&staging).ok();
    let outcome = (|| {
        if stable_root.exists() {
            std::fs::remove_dir_all(stable_root)?;
        }
        copy_dir_all(source, &staging.join("node_modules"))?;
        std::fs::rename(&staging, stable_root)
    })();
    if let Err(error) = outcome {
        std::fs::remove_dir_all(&staging).ok();
        return Err(format!(
            "INTERNAL_PLUGINS_STABLE_COPY_FAILED: {} -> {}: {error}",
            source.display(),
            stable_root.display()
        ));
    }
    log::info!(
        "Stable bundled plugins copied: {} -> {}",
        source.display(),
        stable_root.display()
    );
    Ok(())
}

/// 副本是否就绪：复制只在 `<root>.tmp-<pid>` 完成后整体 rename，所以 `node_modules`
/// 存在即代表上一次复制已完整落盘。
pub(super) fn stable_root_ready(stable_root: &Path) -> bool {
    stable_root.join("node_modules").is_dir()
}

pub(super) fn copy_dir_all(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        if std::fs::metadata(&from)?.is_dir() {
            copy_dir_all(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

pub(crate) fn bundled_plugin_dir_from(resources: Option<&Path>, id: &str) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        if let Some(dir) = dev_plugin_dir(id) {
            return Some(dir);
        }
        let installed = dev_plugins_root().with_file_name("node_modules").join(id);
        if installed.join("package.json").is_file() {
            return Some(installed);
        }
    }
    if let Some(candidate) = resources.and_then(|root| find_bundled_in_root(root, id)) {
        return Some(candidate);
    }
    let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources");
    let deployed = resources.join("node_modules").join(id);
    if deployed.join("package.json").exists() {
        return Some(deployed);
    }
    let legacy = resources.join(BUNDLED_PLUGINS_DIR).join(id);
    legacy.join("package.json").exists().then_some(legacy)
}


/// 删除旧版随包资源目录 `resources/preset-plugins` 与 `resources/internal-plugins`，
/// 避免升级安装保留不再使用/已迁至 `resources/node_modules/<name>` 的内置插件副本；
/// 同时清掉数据目录下非当前版本、且已超过保留期的稳定副本根（见
/// [`appimage_bundled_root`] 与 [`stale_stable_bundled_roots`]）。
/// 仅处理随包资源根与数据目录，绝不删除源码 checkout；逐个尝试所有布局后再汇总
/// 错误，避免一个被占用的旧目录阻碍其余目录清理。
pub(crate) fn remove_legacy_bundled_plugins(app_handle: &AppHandle) -> Result<(), String> {
    let mut candidates = stale_stable_bundled_roots(
        &config::get_base_dir(app_handle).join(BUNDLED_PLUGINS_DIR),
        env!("CARGO_PKG_VERSION"),
        STABLE_ROOT_GRACE,
    );
    if let Ok(root) = app_handle.path().resource_dir() {
        candidates.extend([
            root.join(LEGACY_BUNDLED_PLUGINS_DIR),
            root.join("resources").join(LEGACY_BUNDLED_PLUGINS_DIR),
            root.join(BUNDLED_PLUGINS_DIR),
            root.join("resources").join(BUNDLED_PLUGINS_DIR),
        ]);
    }
    // resource_dir() 在不同平台可能返回安装根或 resources 根；若 root 本身即
    // resources，则上面的 `root/resources` 会误拼一个不存在的嵌套资源根，这里
    // 只删真正存在且含旧布局的目录（remove_legacy_candidates 本身也会跳过
    // 不存在的目录）。
    remove_legacy_candidates(candidates, |path| std::fs::remove_dir_all(path))
}

/// 刚被写过的稳定副本目录保留期。跨版本清理要求目录「确定过期」：用户升级后
/// 旧版本进程可能仍在运行，它的 `link:` 目标就在自己版本的副本里，删掉会当场失效。
pub(super) const STABLE_ROOT_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// 稳定副本根下不属于当前版本的目录（升级残留与中断的 `.tmp-<pid>` 半成品）。
///
/// 只有超过 `grace` 未被动过的目录才算残骸：另一个版本的进程可能正在写自己的副本。
/// 修改时间读不到时按「仍在使用」处理，宁可少删。
pub(super) fn stale_stable_bundled_roots(
    plugins_root: &Path,
    current_version: &str,
    grace: std::time::Duration,
) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(plugins_root) else {
        return Vec::new();
    };
    let now = std::time::SystemTime::now();
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            path.file_name()
                .is_none_or(|name| name.to_string_lossy() != current_version)
        })
        .filter(|path| !touched_recently(path, now, grace))
        .collect()
}

pub(super) fn touched_recently(path: &Path, now: std::time::SystemTime, grace: std::time::Duration) -> bool {
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return true;
    };
    now.duration_since(modified)
        .ok()
        .is_none_or(|age| age < grace)
}

/// 对候选旧目录执行最佳努力清理；删除动作参数化是为了验证单项失败后仍继续处理。
pub(super) fn remove_legacy_candidates(
    mut candidates: Vec<PathBuf>,
    mut remove: impl FnMut(&std::path::Path) -> std::io::Result<()>,
) -> Result<(), String> {
    candidates.sort();
    candidates.dedup();
    let mut failures = Vec::new();

    for path in candidates {
        if !path.is_dir() {
            continue;
        }
        match remove(&path) {
            Ok(()) => {
                log::info!(
                    "removed legacy bundled plugins directory: {}",
                    path.display()
                );
            }
            Err(e) => failures.push(format!(
                "LEGACY_PRESET_PLUGINS_REMOVE_FAILED: {}: {e}",
                path.display()
            )),
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// 内置插件的安装依赖形式：`link:<绝对路径>`（正斜杠、去尾部斜杠）。
///
/// 用 `link:` 而非 `file:`：pnpm 会把 `file:D:/...`（Windows 盘符冒号）当相对
/// 路径拼到 cwd 下（报 `scandir <cwd>\D:\... ENOENT`），而 `link:` 正确按绝对
/// 路径解析并建立目录联接（junction，改源码重启服务即热更新）。pnpm 按传入
/// 形式把 `link:` 依赖写入 profile 的 package.json；安装（`install.rs`）与启动
/// 自愈（`internal.rs`）共用这一规范形比对路径是否正确。
