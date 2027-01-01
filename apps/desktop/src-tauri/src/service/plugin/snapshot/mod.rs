//! 单插件快照：创建 / 读取 / 删除 / 还原插件的原子快照（issue #303）。
//!
//! 快照 = `$DSH_HOME/.plugin-backups/<插件id>.tgz`，每插件单份、覆盖式替换
//! （先写临时文件 + fsync + 同盘 rename，避免半成品归档）。无中央索引：
//! 列表 = 枚举 `*.tgz` 读取内嵌 `manifest.json`，mtime 即快照时间。
//!
//! 归档内嵌 `manifest.json` 自包含元数据（pluginId / created / includeConfig /
//! spec / patches / entryCount / archiveSize），还原前校验归档完整性
//! （entryCount / archiveSize 与磁盘比对），防损坏归档被误还原。
//!
//! v1 快照 = 包体（`include_config = false`）：配置段读写桥是未落地的前置任务，
//! 按 issue 约定降级为「只还原包 + 提示重启」。归档打包插件的**真实目录**
//! （pnpm 下 `node_modules/<name>` 是指向 `.pnpm/<name>@<ver>/node_modules/<name>`
//! 的符号链接，先解析真实目标再归档），跳过符号链接条目，避免把链接本身当内容。
//!
//! 还原为三阶段 + 回滚：
//! 1. 预检：id 校验 + 快照存在 + 归档完整性 + 操作锁 + 停止服务；
//! 2. 暂存：同盘解压到 `.staging-*` 并校验（package.json 可解析、无逃逸、
//!    拒绝符号链接——复用 `archive::extract_archive_gzip`）；
//! 3. 切换：真实目录 → `.backup-*` rename，暂存包体 → 真实目录 rename，
//!    校验后清理备份；任一步失败则反转已做步骤（备份还原回原位）。
//!
//! 还原范围：仅 `is_actionable_plugin_ref`（第三方插件）；`@deepseek-ai/*`
//! 核心/官方包拒绝还原（快照仍允许创建）。

use crate::app_services::{ensure_services};
use crate::service::workflow::instances::ProfileCtx;
use std::fs;
use std::path::{Path, PathBuf};
use crate::AppHandle;

use crate::config;
use crate::service::fs_guard;

use super::installed::{is_installed, profile_dir};
use super::process::acquire_operation_lock;
use super::recovery::is_actionable_plugin_ref;

mod archive;

#[cfg(test)]
mod tests;

use archive::{
    MANIFEST_NAME, PACKAGE_PREFIX, SnapshotManifest, append_package_tree, count_tree,
    now_timestamp, read_manifest, resolve_real_target, resolve_restore_target, resolve_spec,
    snapshot_dir, snapshot_filename, verify_archive_integrity, write_archive_atomic,
    write_back_manifest_refs,
};

/// 快照目录名（`$DSH_HOME/.plugin-backups`）。
const SNAPSHOT_DIR_NAME: &str = ".plugin-backups";

/// 快照信息（序列化 camelCase 给前端）。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    /// 插件 id（npm 包名）
    pub id: String,
    /// 快照时间（UTC，`YYYY-MM-DDTHH-MM-SS`）
    pub created: String,
    /// 归档字节数
    pub size: u64,
    /// 是否包含配置段（v1 恒为 false）
    pub include_config: bool,
}

/// 批量快照的单项结果（单项失败不阻断其它项）。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotResult {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 快照查询信息（`get_plugin_backup` 返回值）。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginBackupInfo {
    /// 是否存在快照
    pub exists: bool,
    /// 快照时间（UTC），无快照时为 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// 归档字节数，无快照时为 0
    pub size: u64,
    /// 是否包含配置段（v1 恒为 false）
    pub include_config: bool,
}


/// 快照对核心/官方包同样允许（只读操作），范围限制只作用于还原。
pub fn create(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) -> Result<SnapshotInfo, String> {
    let node_modules = profile_dir(app_handle, ctx.profile()).join("node_modules");
    let real = resolve_real_target(&node_modules, id)?;

    let (entry_count, archive_size) = count_tree(&real);
    let created = now_timestamp();
    let manifest = SnapshotManifest {
        plugin_id: id.to_string(),
        created: created.clone(),
        include_config: false,
        spec: resolve_spec(ctx, app_handle, id),
        patches: Vec::new(),
        entry_count,
        archive_size,
    };

    let dir = snapshot_dir(app_handle);
    let dest = dir.join(snapshot_filename(id)?);
    write_archive_atomic(&dest, |tmp| {
        let file = fs::File::create(tmp).map_err(|e| format!("SNAPSHOT_CREATE_FILE: {e}"))?;
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(enc);
        // 先写 manifest.json（根）
        let manifest_bytes = serde_json::to_vec(&manifest)
            .map_err(|e| format!("SNAPSHOT_MANIFEST_SERIALIZE: {e}"))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, MANIFEST_NAME, &manifest_bytes[..])
            .map_err(|e| format!("SNAPSHOT_APPEND_MANIFEST: {e}"))?;
        // 再写包体（跳过符号链接）
        append_package_tree(&mut builder, &real, Path::new(PACKAGE_PREFIX))?;
        builder
            .finish()
            .map_err(|e| format!("SNAPSHOT_FINISH: {e}"))?;
        Ok(())
    })?;

    Ok(SnapshotInfo {
        id: id.to_string(),
        created,
        size: fs::metadata(&dest).map(|m| m.len()).unwrap_or(0),
        include_config: false,
    })
}

/// 批量创建快照（自动升级前置用）：单项失败只记录在结果里，不阻断其它项。
pub fn create_many(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Vec<SnapshotResult> {
    ids.iter()
        .map(|id| match create(ctx, app_handle, id) {
            Ok(_) => SnapshotResult {
                id: id.clone(),
                ok: true,
                error: None,
            },
            Err(e) => SnapshotResult {
                id: id.clone(),
                ok: false,
                error: Some(e),
            },
        })
        .collect()
}

/// 自动快照（安装/升级前置，失败仅告警不阻断操作）。
pub fn create_best_effort(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) {
    if let Err(e) = create(ctx, app_handle, id) {
        log::warn!("SNAPSHOT_AUTO_FAILED: {id}: {e}");
    }
}

/// 快照是否存在（watch 列表轻量探测，只查文件存在性）。
pub fn has_snapshot(
    _ctx: &ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> bool {
    let Ok(filename) = snapshot_filename(id) else {
        return false;
    };
    snapshot_dir(app_handle).join(filename).is_file()
}

/// 查询快照信息（存在性 + 元数据）。
pub fn get(
    _ctx: &ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> PluginBackupInfo {
    let Ok(filename) = snapshot_filename(id) else {
        return PluginBackupInfo {
            exists: false,
            created: None,
            size: 0,
            include_config: false,
        };
    };
    let path = snapshot_dir(app_handle).join(filename);
    if !path.is_file() {
        return PluginBackupInfo {
            exists: false,
            created: None,
            size: 0,
            include_config: false,
        };
    }
    // 只读一次 manifest：`read_manifest` 需解压扫描整个归档，重复调用开销重复。
    // manifest 不可读时 created 回落当前时间（mtime 语义近似），保持 UI 可展示。
    let manifest = read_manifest(&path).ok();
    let created = manifest
        .as_ref()
        .map(|m| m.created.clone())
        .unwrap_or_else(now_timestamp);
    let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let include_config = manifest.is_some_and(|m| m.include_config);
    PluginBackupInfo {
        exists: true,
        created: Some(created),
        size,
        include_config,
    }
}

/// 删除快照（卸载级联清理 / 手动删除）：幂等，文件不存在视为成功。
pub fn delete(
    _ctx: &ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> Result<(), String> {
    let filename = snapshot_filename(id)?;
    let path = snapshot_dir(app_handle).join(filename);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("SNAPSHOT_DELETE: {e}")),
    }
}

/// 卸载级联清理快照（best-effort，不阻断卸载）。
pub fn delete_best_effort(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) {
    if let Err(e) = delete(ctx, app_handle, id) {
        log::warn!("SNAPSHOT_CASCADE_DELETE_FAILED: {id}: {e}");
    }
}

/// 解析还原目标：已安装时解析真实目录（有效链接 → `.pnpm/...` 真实目录），
/// 断裂链接移除后按真实目录重建；未安装时以 `node_modules/<id>` 为落点。

pub async fn restore(ctx: &ProfileCtx, app_handle: &AppHandle, id: &str) -> Result<(), String> {
    let guard = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    // 范围限制：仅第三方可行动插件可还原
    if !is_actionable_plugin_ref(id) {
        return Err(format!(
            "SNAPSHOT_RESTORE_REFUSED: 核心/官方包 {id} 不允许还原"
        ));
    }
    let filename = snapshot_filename(id)?;
    let archive_path = snapshot_dir(app_handle).join(filename);
    // 归档存在性与完整性校验（含 gzip 解压与全文件 SHA-256）放入 blocking 池，避免阻塞 Tokio 工作线程。
    let verify_archive = archive_path.clone();
    let verify_id = id.to_string();
    let manifest = tokio::task::spawn_blocking(move || -> Result<SnapshotManifest, String> {
        if !verify_archive.is_file() {
            return Err(format!("SNAPSHOT_NOT_FOUND: {verify_id} 无快照"));
        }
        let manifest = read_manifest(&verify_archive)?;
        verify_archive_integrity(&verify_archive, &manifest)?;
        Ok(manifest)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_VERIFY_TASK: {e}"))??;

    // 操作锁 + 停止服务（与安装/卸载一致，还原期间避免资源竞争）
    if crate::service::workflow::has_owned_process(ctx)
        && let Err(e) = crate::service::workflow::stop(ctx, app_handle.clone()).await
    {
        log::warn!("failed to stop harness before plugin restore: {e}");
    }

    let profile = profile_dir(app_handle, ctx.profile());
    let node_modules = profile.join("node_modules");
    let dest = resolve_restore_target(&node_modules, id)?;
    let token = format!("{}-{}", id.replace(['/', '\\'], "_"), std::process::id());
    let guard = tokio::task::spawn_blocking(move || -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
        let staging_parent = dest
            .parent()
            .ok_or_else(|| "SNAPSHOT_NO_PARENT: 还原目标缺少父目录".to_string())?;
        fs::create_dir_all(staging_parent)
            .map_err(|e| format!("SNAPSHOT_MKDIR_STAGING_PARENT: {e}"))?;

        let staging = staging_parent.join(format!(".staging-{token}"));
        let backup = staging_parent.join(format!(".backup-{token}"));
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir_all(&backup);

        // 阶段 2：暂存解压（复用 archive::extract_archive_gzip：快照归档为 gzip 压缩；
        // 共享 archive::extract_tar_entries，拒绝逃逸/符号链接）
        if let Err(e) =
            crate::service::backup::archive::extract_archive_gzip(&archive_path, &staging)
        {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
        let staged_pkg = staging.join(PACKAGE_PREFIX);
        let validate = (|| {
            if !staged_pkg.join("package.json").is_file() {
                return Err("SNAPSHOT_STAGING_INVALID: 暂存包缺少 package.json".to_string());
            }
            let text = fs::read_to_string(staged_pkg.join("package.json"))
                .map_err(|e| format!("SNAPSHOT_STAGING_READ: {e}"))?;
            serde_json::from_str::<serde_json::Value>(&text)
                .map_err(|e| format!("SNAPSHOT_STAGING_PARSE: package.json 无法解析: {e}"))?;
            Ok(())
        })();
        if let Err(e) = validate {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }

        // 阶段 3：切换（dest → backup，staging/package → dest），失败反转已做步骤
        let dest_existed = fs::symlink_metadata(&dest).is_ok();
        if dest_existed && let Err(e) = fs::rename(&dest, &backup) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("SNAPSHOT_SWITCH_BACKUP: {e}"));
        }
        if let Err(e) = fs::rename(&staged_pkg, &dest) {
            // 反转：清掉可能的半成品落点，备份还原回原位
            let _ = fs::remove_dir_all(&dest);
            if dest_existed {
                let _ = fs::rename(&backup, &dest);
            }
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("SNAPSHOT_SWITCH_STAGE: {e}"));
        }
        // 还原后核验：package.json 必须真实落盘（防假成功）
        if !dest.join("package.json").is_file() {
            let _ = fs::remove_dir_all(&dest);
            if dest_existed {
                let _ = fs::rename(&backup, &dest);
            }
            let _ = fs::remove_dir_all(&staging);
            return Err("SNAPSHOT_VERIFY_FAILED: 还原后 package.json 缺失".to_string());
        }
        // 成功：清理备份与暂存
        let _ = fs::remove_dir_all(&backup);
        let _ = fs::remove_dir_all(&staging);
        Ok(guard)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_RESTORE_TASK: {e}"))??;

    let post_ctx = ctx.clone();
    let post_app = app_handle.clone();
    let post_id = id.to_string();
    let post_spec = manifest.spec;
    if let Err(e) = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        if !is_installed(&post_ctx, &post_app, &post_id) {
            write_back_manifest_refs(&post_ctx, &post_app, &post_id, &post_spec);
        }
        if let Err(e) = fs::remove_file(profile.join("pnpm-lock.yaml"))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("failed to remove pnpm-lock.yaml after plugin restore: {e}");
        }
    })
    .await
    {
        log::warn!("failed to finalize plugin restore manifest/lockfile: {e}");
    }
    Ok(())
}

