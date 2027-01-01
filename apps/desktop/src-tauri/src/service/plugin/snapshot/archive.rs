use crate::AppHandle;
use crate::config;
use crate::service::fs_guard;
use crate::service::workflow::instances::ProfileCtx;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::super::installed::profile_dir;

/// 归档内嵌清单文件名。
pub(super) const MANIFEST_NAME: &str = "manifest.json";
/// 归档内包体所在前缀目录。
pub(super) const PACKAGE_PREFIX: &str = "package";

/// 快照信息（序列化 camelCase 给前端）。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]

/// 归档内嵌清单（自包含元数据，还原前据此校验完整性）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SnapshotManifest {
    pub(super) plugin_id: String,
    pub(super) created: String,
    pub(super) include_config: bool,
    /// 安装 spec（npm 包名 / git 依赖形式），还原重装时可用
    pub(super) spec: String,
    /// 关联的 cordis 补丁条目（v1 为空）
    pub(super) patches: Vec<String>,
    /// 归档内包体文件条目数
    pub(super) entry_count: usize,
    /// 归档文件字节数
    pub(super) archive_size: u64,
}

/// 快照目录（`$DSH_HOME/.plugin-backups/`），不存在时自动创建。
pub(super) fn snapshot_dir(app_handle: &AppHandle) -> PathBuf {
    let dir = config::get_dsh_data_path(app_handle).join(SNAPSHOT_DIR_NAME);
    fs::create_dir_all(&dir).ok();
    dir
}

/// 生成快照文件名：插件 id 可能含 `/`（scoped 包）与 `@`，`validate_id` 不认可，
/// 先替换为 `_` 再走字符集白名单校验，杜绝 `..` / 分隔符等穿越形态。
///
/// 文件名不参与回读（读取靠内嵌 manifest），同名冲突仅在两个 id 净化后完全相同时
/// 发生，实际 npm 包名几乎不可能，属可接受的覆盖语义。
pub(super) fn snapshot_filename(id: &str) -> Result<String, String> {
    if id.trim().is_empty() {
        return Err("SNAPSHOT_INVALID_ID: 插件 id 为空".to_string());
    }
    if id.len() > 128 {
        return Err("SNAPSHOT_INVALID_ID: 插件 id 过长".to_string());
    }
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    fs_guard::validate_id(&sanitized).map_err(|e| format!("SNAPSHOT_INVALID_ID: {e}"))?;
    if sanitized.is_empty() {
        return Err("SNAPSHOT_INVALID_ID: 插件 id 为空".to_string());
    }
    Ok(format!("{sanitized}.tgz"))
}

/// 生成 UTC 时间戳（`YYYY-MM-DDTHH-MM-SS`），与档案备份一致。
pub(super) fn now_timestamp() -> String {
    use time::OffsetDateTime;
    let now = OffsetDateTime::now_utc();
    let date = now.date();
    let time = now.time();
    format!(
        "{:04}-{:02}-{:02}T{:02}-{:02}-{:02}",
        date.year(),
        date.month() as u8,
        date.day(),
        time.hour(),
        time.minute(),
        time.second()
    )
}

/// 解析插件包在 `node_modules` 下的真实目录：
/// - pnpm 布局：`node_modules/<id>` 是指向 `.pnpm/<name>@<ver>/node_modules/<name>`
///   的符号链接，`dunce::canonicalize` 解析到真实目录；
/// - 非 pnpm 布局：`node_modules/<id>` 即真实目录。
///
/// 快照归档真实目录内容，避免把符号链接本身当内容。
pub(super) fn resolve_real_target(node_modules: &Path, id: &str) -> Result<PathBuf, String> {
    let entry = node_modules.join(id);
    if !entry.exists() {
        return Err(format!(
            "SNAPSHOT_NOT_INSTALLED: {id} 未安装（{} 不存在）",
            entry.display()
        ));
    }
    let real = dunce::canonicalize(&entry).map_err(|e| format!("SNAPSHOT_RESOLVE_TARGET: {e}"))?;
    if !real.is_dir() {
        return Err(format!(
            "SNAPSHOT_NOT_DIR: {id} 的安装目标 {} 不是目录",
            real.display()
        ));
    }
    Ok(real)
}

/// 统计目录下文件条目数与总字节数（跳过符号链接，与归档口径一致）。
pub(super) fn count_tree(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut size = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (files, size);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let (f, s) = count_tree(&path);
            files += f;
            size += s;
        } else {
            files += 1;
            size += meta.len();
        }
    }
    (files, size)
}

/// 递归追加目录内容到 tar 构建器（前缀 `package/`），跳过符号链接条目。
pub(super) fn append_package_tree(
    builder: &mut tar::Builder<impl Write>,
    dir: &Path,
    prefix: &Path,
) -> Result<(), String> {
    let metadata = fs::metadata(dir).map_err(|e| format!("SNAPSHOT_METADATA: {e}"))?;
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_mode(snapshot_mode(&metadata));
    header.set_size(0);
    header.set_cksum();
    builder
        .append_data(&mut header, prefix, std::io::empty())
        .map_err(|e| format!("SNAPSHOT_APPEND_DIR: {e}"))?;
    for entry in fs::read_dir(dir).map_err(|e| format!("SNAPSHOT_READDIR: {e}"))? {
        let entry = entry.map_err(|e| format!("SNAPSHOT_ENTRY: {e}"))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("SNAPSHOT_METADATA: {e}"))?;
        // 跳过符号链接（含指向目录的链接）：不归档链接本身，也不递归进入
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = prefix.join(entry.file_name());
        if meta.is_dir() {
            append_package_tree(builder, &path, &rel)?;
        } else {
            let file = fs::File::open(&path).map_err(|e| format!("SNAPSHOT_OPEN: {e}"))?;
            let mut header = tar::Header::new_gnu();
            header.set_size(meta.len());
            header.set_mode(snapshot_mode(&meta));
            header.set_cksum();
            builder
                .append_data(&mut header, &rel, file)
                .map_err(|e| format!("SNAPSHOT_APPEND_FILE: {e}"))?;
        }
    }
    Ok(())
}

pub(super) fn snapshot_mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    if metadata.is_dir() { 0o755 } else { 0o644 }
}

/// 创建快照归档：写入临时文件 → fsync → rename 到目标（同盘原子替换）。
pub(super) fn write_archive_atomic(
    dest: &Path,
    write_fn: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let tmp = dest.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    write_fn(&tmp)?;
    // fsync 落盘后再 rename，保证归档完整（半成品不会出现在目标名上）。
    // Windows 上 FlushFileBuffers 需要写访问权限，须以 read+write 打开
    // （只读句柄 sync_all 会报 ERROR_ACCESS_DENIED os error 5）。
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&tmp)
        .map_err(|e| format!("SNAPSHOT_OPEN_TMP: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("SNAPSHOT_FSYNC: {e}"))?;
    fs::rename(&tmp, dest).map_err(|e| format!("SNAPSHOT_RENAME: {e}"))?;
    Ok(())
}

/// 读取归档内嵌 manifest.json。
pub(super) fn read_manifest(path: &Path) -> Result<SnapshotManifest, String> {
    let file = fs::File::open(path).map_err(|e| format!("SNAPSHOT_OPEN: {e}"))?;
    let dec = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(dec);
    for entry in archive
        .entries()
        .map_err(|e| format!("SNAPSHOT_LIST: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("SNAPSHOT_ENTRY: {e}"))?;
        let entry_path = entry
            .path()
            .map_err(|e| format!("SNAPSHOT_ENTRY_PATH: {e}"))?;
        if entry_path == Path::new(MANIFEST_NAME) {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("SNAPSHOT_READ_MANIFEST: {e}"))?;
            return serde_json::from_slice(&buf)
                .map_err(|e| format!("SNAPSHOT_MANIFEST_PARSE: {e}"));
        }
    }
    Err("SNAPSHOT_MANIFEST_MISSING: 归档缺少 manifest.json".to_string())
}

/// 重新统计归档内包体条目与字节数（跳过 manifest.json，与创建口径一致），
/// 供还原前完整性校验。
pub(super) fn count_archive_package(path: &Path) -> Result<(usize, u64), String> {
    let file = fs::File::open(path).map_err(|e| format!("SNAPSHOT_OPEN: {e}"))?;
    let dec = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(dec);
    let mut files = 0usize;
    let mut size = 0u64;
    for entry in archive
        .entries()
        .map_err(|e| format!("SNAPSHOT_LIST: {e}"))?
    {
        let entry = entry.map_err(|e| format!("SNAPSHOT_ENTRY: {e}"))?;
        let entry_path = entry
            .path()
            .map_err(|e| format!("SNAPSHOT_ENTRY_PATH: {e}"))?;
        if entry_path == Path::new(MANIFEST_NAME) {
            continue;
        }
        if entry.header().entry_type().is_file() {
            files += 1;
            size += entry.header().size().unwrap_or(0);
        }
    }
    Ok((files, size))
}

/// 校验归档完整性：包体条目数与解压后字节数必须与内嵌 manifest 一致（防损坏归档）。
///
/// `archive_size` 记录的是包体原始字节数（与 gzip 压缩后文件大小不同，因此不做
/// 磁盘文件大小比对），配合 `entry_count` 与解压字节数双重校验。
pub(super) fn verify_archive_integrity(path: &Path, manifest: &SnapshotManifest) -> Result<(), String> {
    let (files, size) = count_archive_package(path)?;
    if files != manifest.entry_count || size != manifest.archive_size {
        return Err(format!(
            "SNAPSHOT_INTEGRITY: 归档包体 {files} 项 {size}B 与清单记录 {} 项 {}B 不一致",
            manifest.entry_count, manifest.archive_size
        ));
    }
    Ok(())
}

/// 解析安装 spec：预设清单命中用 `spec`，否则回落 profile 清单 `dependencies[id]`，
/// 再不行回落 id 本身（作为还原重装的依赖形式）。
pub(super) fn resolve_spec(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) -> String {
    if let Some(preset) = super::preset::load_presets(app_handle)
        .iter()
        .find(|p| p.id == id)
    {
        return preset.spec.clone();
    }
    let manifest_path = profile_dir(app_handle, ctx.profile()).join("package.json");
    if let Ok(text) = fs::read_to_string(&manifest_path)
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(spec) = value
            .get("dependencies")
            .and_then(|d| d.get(id))
            .and_then(|v| v.as_str())
    {
        return spec.to_string();
    }
    id.to_string()
}

/// 创建单个插件的快照（手动 / 覆盖式：已存在则整体替换）。
///

pub(super) fn resolve_restore_target(node_modules: &Path, id: &str) -> Result<PathBuf, String> {
    if id != id.trim() || !is_actionable_plugin_ref(id) {
        return Err(format!("SNAPSHOT_INVALID_ID: {id}"));
    }
    let profile = node_modules
        .parent()
        .ok_or_else(|| "SNAPSHOT_NO_PARENT: node_modules 缺少父目录".to_string())?;
    let profile_real = dunce::canonicalize(profile)
        .map_err(|e| format!("SNAPSHOT_RESOLVE_PROFILE: {e}"))?;
    match fs::symlink_metadata(node_modules) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(node_modules).map_err(|e| format!("SNAPSHOT_MKDIR_MODULES: {e}"))?;
        }
        Err(e) => return Err(format!("SNAPSHOT_RESOLVE_MODULES: {e}")),
    }
    let root = fs_guard::ensure_within(node_modules, &profile_real)
        .map_err(|e| format!("SNAPSHOT_TARGET_ESCAPE: {e}"))?;
    if root == profile_real {
        return Err("SNAPSHOT_TARGET_ESCAPE: node_modules 指向档案根目录".to_string());
    }
    let entry = node_modules.join(id);
    let parent = entry.parent().ok_or_else(|| "SNAPSHOT_NO_PARENT: 插件缺少父目录".to_string())?;
    if fs::symlink_metadata(parent).is_ok() {
        fs_guard::ensure_within(parent, &root)
            .map_err(|e| format!("SNAPSHOT_TARGET_ESCAPE: {e}"))?;
    }
    match fs::symlink_metadata(&entry) {
        Ok(meta) => match dunce::canonicalize(&entry) {
            Ok(real) => {
                // issue #848：还原会删除旧目标，仅允许 node_modules 内的严格子目录。
                if real == root || !real.starts_with(&root) {
                    return Err(format!("SNAPSHOT_TARGET_ESCAPE: {}", real.display()));
                }
                if !real.is_dir() {
                    return Err(format!("SNAPSHOT_NOT_DIR: {}", real.display()));
                }
                // 目录链接还原到真实目录；普通目录返回词法路径，避免把 macOS 的
                // `/private/var` 等链接真实前缀泄漏给调用方（旧行为即如此）。
                if meta.file_type().is_symlink() {
                    Ok(real)
                } else {
                    Ok(entry)
                }
            }
            Err(e) if meta.file_type().is_symlink() && e.kind() == std::io::ErrorKind::NotFound => {
                #[cfg(windows)]
                let removal = {
                    use std::os::windows::fs::FileTypeExt;
                    if meta.file_type().is_symlink_dir() {
                        fs::remove_dir(&entry)
                    } else {
                        fs::remove_file(&entry)
                    }
                };
                #[cfg(not(windows))]
                let removal = fs::remove_file(&entry);
                removal.map_err(|e| format!("SNAPSHOT_REMOVE_BROKEN_LINK: {e}"))?;
                Ok(entry)
            }
            Err(e) => Err(format!("SNAPSHOT_RESOLVE_TARGET: {e}")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(entry),
        Err(e) => Err(format!("SNAPSHOT_RESOLVE_TARGET: {e}")),
    }
}

/// 把插件引用写回 profile 清单（还原被移除的插件时使用）：`dependencies[id]` 与
/// `dsh.profile.bundles` 均补回，使其可被加载。best-effort：失败仅告警不阻断还原。
///
/// 拆出纯路径版便于单元测试（不依赖 AppHandle）。
pub(super) fn write_back_manifest_refs_at(manifest_path: &Path, id: &str, spec: &str) {
    let Ok(text) = fs::read_to_string(manifest_path) else {
        return;
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let version = if spec.is_empty() { "*" } else { spec };
    let mut modified = false;
    // dependencies
    if value.get("dependencies").and_then(|d| d.get(id)).is_none() {
        if let Some(deps) = value
            .get_mut("dependencies")
            .and_then(|d| d.as_object_mut())
        {
            deps.insert(
                id.to_string(),
                serde_json::Value::String(version.to_string()),
            );
            modified = true;
        } else {
            value["dependencies"] = serde_json::json!({ id: version });
            modified = true;
        }
    }
    // bundles
    let bundled = value
        .get("dsh")
        .and_then(|d| d.get("profile"))
        .and_then(|p| p.get("bundles"))
        .and_then(|b| b.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(id)));
    if !bundled {
        let bundles = value
            .get_mut("dsh")
            .and_then(|d| d.get_mut("profile"))
            .and_then(|p| p.get_mut("bundles"))
            .and_then(|b| b.as_array_mut());
        match bundles {
            Some(arr) => {
                arr.push(serde_json::Value::String(id.to_string()));
                modified = true;
            }
            None => {
                if value.get("dsh").is_none() {
                    value["dsh"] = serde_json::json!({});
                }
                if value["dsh"].get("profile").is_none() {
                    value["dsh"]["profile"] = serde_json::json!({});
                }
                value["dsh"]["profile"]["bundles"] = serde_json::json!([id]);
                modified = true;
            }
        }
    }
    if !modified {
        return;
    }
    match serde_json::to_string_pretty(&value) {
        Ok(rendered) => {
            if let Err(e) = fs::write(manifest_path, format!("{rendered}\n")) {
                log::warn!("SNAPSHOT_WRITE_MANIFEST_FAILED: {id}: {e}");
            }
        }
        Err(e) => log::warn!("SNAPSHOT_RENDER_MANIFEST_FAILED: {id}: {e}"),
    }
}

/// AppHandle 包装：把引用写回 profile 清单（best-effort）。
pub(super) fn write_back_manifest_refs(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str, spec: &str) {
    write_back_manifest_refs_at(
        &profile_dir(app_handle, ctx.profile()).join("package.json"), id, spec,
    );
}

/// 还原单个插件快照（覆盖式，内部停服务 + 三阶段切换 + 回滚）。
