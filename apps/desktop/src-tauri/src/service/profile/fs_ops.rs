use super::*;

/// 重置档案：清空档案目录后按官方模板重新初始化。
///
/// 只重建 `$DSH_HOME/profiles/<id>`：会话数据存放在 `$DSH_HOME/sessions`（档案
/// 目录之外），因此重置不影响任何会话。档案内的插件、补丁与设置随目录一并清除，
/// 随后由 [`init_profile_dir`] 写回 web 模板清单 —— 即回到「刚新建」的状态。
pub fn reset(app_handle: &AppHandle, id: &str) -> Result<(), String> {
    let profiles_root = config::get_dsh_data_path(app_handle).join("profiles");
    reset_with_root(&profiles_root, id)
}

/// [`reset`] 的根目录显式版本（便于单测注入临时目录，与 [`clone_with_root`] 同形）。
pub fn reset_with_root(profiles_root: &Path, id: &str) -> Result<(), String> {
    // 目录缺失（全新安装/被外部清理）时无需删除，直接按模板初始化出干净档案。
    if fs_guard::join_safe(profiles_root, id)?.is_dir() {
        let dir = fs_guard::safe_remove_target(profiles_root, id)?;
        fs::remove_dir_all(&dir).map_err(|e| format!("PROFILE_RESET_FAILED: {e}"))?;
    }
    init_profile_dir(&profiles_root.join(id), id)
}

/// 克隆档案：全量复制源档案目录，自动递增命名（web → web-1 → web-2）。
///
/// 以 `profiles_root` 为根，便于单测注入临时目录；调用方（`bridge::clone_profile`）
/// 自行从 `AppHandle` 解析 `$DSH_HOME/profiles`，并把密集的目录树复制放进
/// `spawn_blocking`，避免阻塞 Tauri 异步运行时。
///
/// - `source_id` 经 `fs_guard::validate_id` 校验，拒绝路径穿越；
/// - `name` 为 `None` 时按 source_id 自动递增；`Some` 时规范化并校验冲突；
/// - 复制后清除搬入的 pnpm 元数据（`.modules.yaml`），并重写 manifest name 为
///   `dsh-profile-<new-id>`。
pub fn clone_with_root(
    profiles_root: &Path,
    source_id: &str,
    name: Option<&str>,
) -> Result<Profile, String> {
    fs_guard::validate_id(source_id)?;
    let src_dir = fs_guard::join_safe(profiles_root, source_id)?;
    if !src_dir.is_dir() {
        return Err(format!(
            "PROFILE_NOT_FOUND: profile {source_id} does not exist"
        ));
    }

    let new_id = match name {
        Some(n) => {
            let trimmed = n.trim();
            if trimmed.is_empty() {
                return Err("PROFILE_EMPTY_NAME: profile name is empty".to_string());
            }
            let id = normalize_profile_id(trimmed);
            if id.is_empty() {
                return Err(
                    "PROFILE_INVALID_NAME: profile name has no usable characters".to_string(),
                );
            }
            if id.len() > 64 {
                return Err("PROFILE_NAME_TOO_LONG: profile id exceeds 64 characters".to_string());
            }
            if id == DEFAULT_PROFILE {
                return Err("PROFILE_RESERVED: this name is reserved".to_string());
            }
            let target = profiles_root.join(&id);
            if target.is_dir() {
                return Err(format!("PROFILE_EXISTS: profile {id} already exists"));
            }
            id
        }
        None => next_profile_id(profiles_root, source_id)?,
    };

    let dst_dir = profiles_root.join(&new_id);
    copy_dir_tree(&src_dir, &dst_dir)?;
    crate::service::migrate::purge_carried_pnpm_metadata(&dst_dir);
    rewrite_manifest_name(&dst_dir, &new_id)?;

    Ok(Profile {
        id: new_id.clone(),
        name: manifest_display_name(&dst_dir, &new_id),
        default: false,
        builtin: false,
        active: false,
    })
}

/// 解析下一个未占用的自动递增 id（base → base-1 → base-2 …，上限 1000）。
pub(super) fn next_profile_id(profiles_root: &Path, base: &str) -> Result<String, String> {
    let mut n = 1;
    loop {
        if n > 1000 {
            return Err("PROFILE_CLONE_EXHAUSTED: too many clones".to_string());
        }
        let candidate = format!("{base}-{n}");
        if !profiles_root.join(&candidate).is_dir() {
            return Ok(candidate);
        }
        n += 1;
    }
}

/// 递归复制目录树到全新目标（跳过 profile 根下隐藏目录，保留 `.npmrc`）。
///
/// 顶层目录串行创建后，同级条目用 rayon `par_iter` 并行处理：目录递归、文件
/// `fs::copy` 并发执行，大幅加速大档案（含 node_modules）的克隆。
pub(super) fn copy_dir_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("COPY_MKDIR: {e}"))?;
    let read_dir = fs::read_dir(src).map_err(|e| format!("COPY_READ: {e}"))?;
    let entries: Vec<_> = read_dir
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("COPY_ENTRY: {e}"))?;
    entries
        .par_iter()
        .try_for_each(|entry| -> Result<(), String> {
            let name = entry.file_name();
            // 仅跳过运行时产物（不随克隆迁移）
            if let Some(s) = name.to_str()
                && (crate::config::HARNESS_PID_MARKER_NAMES.contains(&s) || s == ".backups")
            {
                return Ok(());
            }
            let src_path = entry.path();
            let dst_path = dst.join(&name);
            let ty = entry.file_type().map_err(|e| format!("COPY_TYPE: {e}"))?;
            if ty.is_symlink() {
                // 保留符号链接原样（如 node_modules/.bin 下的可执行链接）
                let target =
                    std::fs::read_link(&src_path).map_err(|e| format!("COPY_LINK_READ: {e}"))?;
                copy_symlink(&target, &dst_path)?;
            } else if ty.is_dir() {
                copy_dir_tree(&src_path, &dst_path)?;
            } else if ty.is_file() {
                fs::copy(&src_path, &dst_path).map_err(|e| format!("COPY_FILE: {e}"))?;
            }
            Ok(())
        })?;
    Ok(())
}

/// 在目标位置重建一条符号链接（指向原链接相同的目标）。
#[cfg(unix)]
pub(super) fn copy_symlink(target: &std::path::Path, dst: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, dst).map_err(|e| format!("COPY_LINK_CREATE: {e}"))
}

/// 在目标位置重建一条符号链接（Windows 下需要权限，best-effort）。
#[cfg(windows)]
pub(super) fn copy_symlink(target: &std::path::Path, dst: &Path) -> Result<(), String> {
    // Windows 符号链接需要管理员权限，目录联接不需要但仅限目录。
    // best-effort：失败不阻断克隆，仅记录告警。
    if dst.parent().is_some() {
        let _ = std::os::windows::fs::symlink_dir(target, dst)
            .or_else(|_| std::os::windows::fs::symlink_file(target, dst))
            .map_err(|e| log::warn!("copy_symlink failed for {}: {e}", dst.display()));
    }
    Ok(())
}

/// 重写克隆/改名档案 manifest 的 `name` 字段为 `dsh-profile-<new-id>`。
///
/// 走 [`rewrite_manifest_name_atomic`] 的「同目录临时文件 + rename」原子替换：
/// 直接 `fs::write` 会先截断原文件，写入中途崩溃/断电就留下一份空的或截断的
/// `package.json`，而截断的清单不在自愈范围内（可能承载用户数据，只报错不重建），
/// 等于把可恢复状态变成永久不可恢复。
pub(super) fn rewrite_manifest_name(dir: &Path, new_id: &str) -> Result<(), String> {
    let path = dir.join("package.json");
    let content = fs::read_to_string(&path).map_err(|e| format!("MANIFEST_READ: {e}"))?;
    let mut manifest: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("MANIFEST_PARSE: {e}"))?;
    if let Some(obj) = manifest.as_object_mut() {
        obj.insert(
            "name".to_string(),
            serde_json::Value::String(format!("dsh-profile-{new_id}")),
        );
    }
    rewrite_manifest_name_atomic(&path, &manifest)
}

/// 同目录临时文件 + rename 原子替换写入档案清单（调用方决定错误码前缀）。
pub(super) fn rewrite_manifest_name_atomic(path: &Path, manifest: &serde_json::Value) -> Result<(), String> {
    let content =
        serde_json::to_string_pretty(manifest).map_err(|e| format!("MANIFEST_RENDER: {e}"))?;
    atomic_write(path, &format!("{content}\n"), "MANIFEST_WRITE")
}
