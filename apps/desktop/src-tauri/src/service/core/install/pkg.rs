use super::*;

pub(super) fn is_active_shared_slot<R: tauri::Runtime>(app: &AppHandle<R>, dir: &Path) -> bool {
    super::super::active_source(app) == super::super::CoreSource::App
        && super::super::version::same_dir(
            &config::dependencies::active_root(app, config::dependencies::DEP_DSH),
            dir,
        )
}

pub(super) fn runnable_pkg_directory_entry<R: tauri::Runtime>(app: &AppHandle<R>, dir: &Path) -> bool {
    std::fs::metadata(config::dsh_binary_at(dir, app))
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

pub(super) async fn recover_interrupted_commit_slots(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut slots = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(leaf) = name
            .strip_prefix('.')
            .and_then(|value| value.strip_suffix(".backup"))
            .filter(|value| !value.is_empty() && !value.starts_with('.'))
        else {
            continue;
        };
        slots.push(root.join(leaf));
    }
    for dest in slots {
        match download::recover_interrupted_commit(&dest).await {
            Ok(true) => log::warn!(
                "INSTALL_RECOVERED: restored interrupted pkg directory core slot {} from its local backup",
                dest.display()
            ),
            Ok(false) => {}
            Err(error) => log::warn!(
                "INSTALL_RECOVERY_FAILED: {}: {error}",
                dest.display()
            ),
        }
    }
}

pub(crate) async fn recover_interrupted_pkg_commits<R: tauri::Runtime>(app: &AppHandle<R>) {
    if directory_core_uses_pkg() {
        recover_interrupted_commit_slots(&config::dependencies::npm_deps_root(app)).await;
    }
}


pub(super) async fn resolve_pkg_directory_tag(app: &AppHandle, version: &str) -> Result<String, String> {
    pkg_release_tag_for_version(app, version).await?.ok_or_else(|| {
        let asset = config::dsh_pkg_asset_name(false)
            .unwrap_or_else(|_| "deepseek-harness-pkg-<platform>.zip".to_string());
        format!(
            "CORE_PKG_RELEASE_MISSING: deepseek-harness-pkg has no published 0.3 directory core for dsh {version}; publish a pkg release built with dsh {version} containing {asset} and a trusted sha256 digest"
        )
    })
}

pub(super) async fn install_pkg_directory_into(
    app: &AppHandle,
    dir: &Path,
    version: &str,
    tracker: &mut download::ProgressTracker<'_, tauri::Wry>,
    site: PkgInstallSite<'_>,
) -> Result<(), String> {
    let tag = resolve_pkg_directory_tag(app, version).await?;
    let info = download::fetch_dsh_pkg_asset(app, &tag, Some(false))
        .await
        .map_err(|error| format!("CORE_PACKAGE_METADATA_FAILED: {error}"))?;
    let digest = info.digest.clone().ok_or_else(|| {
        format!(
            "CORE_INTEGRITY_UNAVAILABLE: trusted SHA-256 unavailable for {tag}, cannot download safely"
        )
    })?;
    let asset_name = config::dsh_pkg_asset_name(false)?;
    let mut urls = vec![info.asset_url.clone()];
    urls.extend(config::mirror_download_urls(&info.asset_url));
    tracker.start_phase("install", &format!("Installing Harness core {version}"));
    tracker.update(
        10.0,
        format!("Downloading {asset_name} ({tag})"),
        format!("Downloading {} for {tag}", info.asset_url),
    );
    let buffer = download::download_file_from_sources(tracker, urls)
        .await
        .map_err(|error| format!("CORE_DOWNLOAD_FAILED: {error}"))?;
    tracker.update(
        70.0,
        format!("Extracting {asset_name} ({tag})"),
        format!("Verifying and extracting {tag} into {}", dir.display()),
    );
    let standalone_service = match site {
        PkgInstallSite::CallerSerialized => None,
        PkgInstallSite::Standalone(ctx) => Some(SystemPkgSlotService {
            app: app.clone(),
            ctx,
        }),
    };
    let protection = match standalone_service.as_ref() {
        Some(service) => PkgCommitProtection::Standalone(service),
        None => PkgCommitProtection::CallerSerialized,
    };
    publish_pkg_directory_payload(
        app,
        dir,
        &asset_name,
        buffer,
        &digest,
        &tag,
        version,
        tracker,
        protection,
        &SystemPkgPayloadValidator,
    )
    .await?;
    tracker.update(95.0, format!("Core {version} installed"), String::new());
    tracker.end_phase();
    Ok(())
}

pub(crate) async fn publish_pkg_directory_payload<'a, R: tauri::Runtime>(
    app: &AppHandle<R>,
    dir: &Path,
    asset_name: &str,
    buffer: Vec<u8>,
    digest: &str,
    tag: &str,
    version: &str,
    tracker: &'a download::ProgressTracker<'a, R>,
    protection: PkgCommitProtection<'_, R>,
    validator: &dyn PkgPayloadValidator<R>,
) -> Result<(), String> {
    download::verify_sha256(&ensure_services(app).download, &buffer, digest)
        .map_err(|error| format!("CORE_INTEGRITY_FAILED: {error}"))?;
    let parent = dir
        .parent()
        .ok_or_else(|| format!("CORE_INSTALL_DIR_INVALID: {}", dir.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("CORE_INSTALL_DIR_FAILED: {error}"))?;
    let leaf = dir
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("CORE_INSTALL_DIR_INVALID: {}", dir.display()))?;
    let work = tempfile::Builder::new()
        .prefix(&format!(".{leaf}.pkg-install-"))
        .tempdir_in(parent)
        .map_err(|error| format!("CORE_INSTALL_STAGING_FAILED: {error}"))?;
    let staged = work.path().join("core");
    download::ensure_extract(tracker, asset_name.to_string(), buffer, staged.clone())
        .await
        .map_err(|error| format!("CORE_EXTRACT_FAILED: {error}"))?;
    let installed = config::dsh_version_at(&ensure_services(app).caches.catalogs, &config::manifest_in(&staged));
    if installed.as_deref() != Some(version) {
        return Err(format!(
            "CORE_INSTALL_VERSION_MISMATCH: expected dsh {version}, payload declares {}",
            installed.as_deref().unwrap_or("<missing>")
        ));
    }
    if !runnable_pkg_directory_entry(app, &staged) {
        return Err(format!(
            "CORE_INSTALL_INCOMPLETE: {version} payload installed without a runnable entry"
        ));
    }
    let marker = serde_json::json!({
        "tag": tag,
        "asset": asset_name,
        "sha256": digest.strip_prefix("sha256:").unwrap_or(digest),
    });
    std::fs::write(staged.join(PKG_DIRECTORY_MARKER), format!("{marker}\n"))
        .map_err(|error| format!("CORE_INSTALL_PROVENANCE_FAILED: {error}"))?;
    validator
        .validate_runnable(app, &config::dsh_binary_at(&staged, app), version)
        .await?;
    match protection {
        PkgCommitProtection::CallerSerialized => {
            let lock = download::slot_lock(dir);
            let _slot = lock.lock().await;
            download::commit_staged_install(&staged, dir, &download::install_backup_path(dir))
                .await
        }
        PkgCommitProtection::Standalone(service) => {
            commit_standalone_pkg_payload(app, service, &staged, dir).await
        }
    }
}

pub(super) async fn commit_standalone_pkg_payload<R: tauri::Runtime>(
    app: &AppHandle<R>,
    service: &dyn PkgSlotService<R>,
    staged: &Path,
    dir: &Path,
) -> Result<(), String> {
    commit_pkg_payload_guarded(
        app.clone(),
        service,
        staged,
        dir,
        || is_active_shared_slot(app, dir),
        config::dsh_binary_at(dir, app),
    )
    .await
}

pub(super) async fn commit_pkg_payload_guarded<R: tauri::Runtime, F: Fn() -> bool>(
    app: AppHandle<R>,
    service: &dyn PkgSlotService<R>,
    staged: &Path,
    dir: &Path,
    is_active: F,
    old_entry: std::path::PathBuf,
) -> Result<(), String> {
    let transition = service.acquire_core_transition().await?;
    let lock = download::slot_lock(dir);
    let slot = lock.lock().await;
    let backup = download::install_backup_path(dir);
    if !is_active() {
        return download::commit_staged_install(staged, dir, &backup).await;
    }
    service.require_exclusive_profile()?;
    let was_running = service.has_owned_process();
    let result = async {
        if was_running {
            service.stop(app.clone()).await?;
        }
        service.terminate_stale(app.clone()).await?;
        download::commit_staged_install(staged, dir, &backup).await
    }
    .await;
    drop(slot);
    drop(transition);
    match result {
        Ok(()) => {
            if was_running && !service.has_owned_process() {
                service.start(app.clone()).await.map_err(|error| {
                    format!("CORE_INSTALL_RESTART_FAILED: {error}")
                })?;
            }
            Ok(())
        }
        Err(error) => {
            if was_running
                && !service.has_owned_process()
                && old_entry.is_file()
                && let Err(restart) = service.start(app.clone()).await
            {
                return Err(format!(
                    "{error}; restarting the previous core failed: {restart}"
                ));
            }
            Err(error)
        }
    }
}

