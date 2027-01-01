use super::*;

/// 核心列表：本地核心 + deepseek-harness-pkg 各发布版本（按版本去重）。
///
/// 版本行数据源为 GitHub releases（`fetch_dsh_pkg_releases`，最新在前，含
/// Pre-release label）：预览版（label 或 tag 命名，见 `download::is_preview_tag`）
/// 照常列出供手动下载安装，仅带「预览版」标记、不参与更新提示。pkg 仓库会对
/// 同一版本打多个 tag（含测试打包），这里按版本去重——同一版本只保留**最后一个**
/// tag，预览标记以保留的 tag 为准。releases 拉取失败（离线/限流）时回退 git
/// tags（无 label，预览标记按 tag 命名兜底），再失败降级为磁盘扫描，只列出
/// 本地、激活与已下载的历史版本。
pub async fn list(app_handle: &AppHandle, core_asar: Option<bool>) -> Vec<HarnessCore> {
    let core_asar = core_asar.unwrap_or_else(|| config::get_store_dat_setting(app_handle).core_asar);
    if core_asar {
        let (release_metas, remote_catalog_available) = fetch_release_catalog(app_handle).await;
        rows_with_release_catalog(app_handle, release_metas, remote_catalog_available)
    } else {
        let (versions, remote_catalog_available) = if super::super::directory_core_uses_pkg() {
            let (release_metas, remote_catalog_available) =
                fetch_release_catalog(app_handle).await;
            (
                super::super::directory_versions_from_releases(&release_metas),
                remote_catalog_available,
            )
        } else {
            match download::npm::fetch_versions(app_handle).await {
                Ok(versions) => (versions, true),
                Err(error) => {
                    log::warn!(
                        "Failed to fetch dsh versions from npm ({}), falling back to disk scan",
                        error
                    );
                    (Vec::new(), false)
                }
            }
        };
        rows_with_npm_catalog(app_handle, versions, remote_catalog_available)
    }
}

/// 版本行数据源：GitHub releases → git tags → 空（离线/限流时调用方降级为磁盘扫描）。
pub(super) async fn fetch_release_catalog(app_handle: &AppHandle) -> (Vec<download::DshPkgReleaseMeta>, bool) {
    match download::fetch_dsh_pkg_releases(app_handle).await {
        Ok(metas) => (metas, true),
        Err(e) => {
            log::warn!(
                "Failed to fetch dsh pkg releases ({}), falling back to git tags",
                e
            );
            match download::fetch_dsh_pkg_tags(app_handle).await {
                Ok(tags) => (
                    tags.into_iter()
                        .map(|(tag, _)| download::DshPkgReleaseMeta {
                            tag,
                            prerelease: false,
                        })
                        .collect(),
                    true,
                ),
                Err(e) => {
                    log::warn!("Failed to fetch dsh pkg tags: {}", e);
                    (Vec::new(), false)
                }
            }
        }
    }
}

/// 只用本地信息（激活记录 + 磁盘槽位）构造核心列表，不联网。
///
/// 核心切换是纯本地操作，回包不该等一轮 GitHub 往返（`fetch_dsh_pkg_releases`
/// 数秒级，离线更久）；切换后的「新激活行」与离线列表都走这条路。
pub(super) fn list_local(app_handle: &AppHandle) -> Vec<HarnessCore> {
    if config::get_store_dat_setting(app_handle).core_asar {
        rows_with_release_catalog(app_handle, Vec::new(), false)
    } else {
        rows_with_npm_catalog(app_handle, Vec::new(), false)
    }
}

/// 随包内核行：仅随包资源构建存在，固定置顶为 `app-bundled`。
fn bundled_core_row<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    core_asar: bool,
    bundled_active: bool,
) -> Option<HarnessCore> {
    let bundled_dir = config::dependencies::bundled_core_dir(app_handle);
    let dir = bundled_dir.as_ref()?;
    let version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs, dir)
        .unwrap_or_default();
    let dir_str = dir.to_string_lossy().into_owned();
    Some(HarnessCore {
        id: BUNDLED_CORE_ID.to_string(),
        source: CoreSource::App,
        version,
        tag: String::default(),
        path: dir_str.clone(),
        dir: dir_str,
        present: config::core_entry_exists(
            &ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(dir, app_handle),
        ),
        active: bundled_active && !(core_asar && is_directory_core(dir)),
        removable: false,
        preview: false,
        orphaned: core_asar && is_directory_core(dir),
        bundled: true,
        error: None,
    })
}

/// GitHub releases 按版本去重，同版本保留最后一个 tag（含预览标记）。
fn collect_release_version_tags(
    release_metas: &[download::DshPkgReleaseMeta],
) -> Vec<(String, String, bool)> {
    let mut version_tags: Vec<(String, String, bool)> = Vec::new(); // (version, tag, preview)，保持首次出现顺序
    for meta in release_metas {
        let Some(version) = download::parse_version_from_tag(&meta.tag) else {
            continue;
        };
        let preview = meta.prerelease || download::is_preview_tag(&meta.tag);
        if let Some(entry) = version_tags.iter_mut().find(|(v, _, _)| v == &version) {
            entry.1 = meta.tag.clone();
            entry.2 = preview;
        } else {
            version_tags.push((version, meta.tag.clone(), preview));
        }
    }
    version_tags.sort_by(|(a, _, _), (b, _, _)| {
        match (semver::Version::parse(a), semver::Version::parse(b)) {
            (Ok(a), Ok(b)) => b.cmp(&a),
            _ => b.cmp(a),
        }
    });
    version_tags
}

/// 激活副本未能对上任何版本行时的兜底行（无 tag、不可卸载）。
fn fallback_active_row(
    active_dir: &Path,
    active: bool,
    orphaned: bool,
    manifest_version: Option<&str>,
    active_tag: Option<&str>,
) -> HarnessCore {
    let path = active_dir.to_string_lossy().into_owned();
    HarnessCore {
        id: "app".to_string(),
        source: CoreSource::App,
        version: manifest_version.unwrap_or_default().to_string(),
        tag: String::default(),
        dir: path.clone(),
        path,
        present: true,
        active,
        removable: false,
        orphaned,
        bundled: false,
        preview: active_tag.is_some_and(download::is_preview_tag),
        error: None,
    }
}

/// 版本行的路径与存在性：就地激活副本优先，其次已安装槽位。
fn release_row_presence(
    active_dir: &Path,
    active_present: bool,
    slot: Option<&Path>,
    in_place: bool,
) -> (bool, String, String) {
    let path = if in_place {
        active_dir.to_string_lossy().into_owned()
    } else {
        slot.map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let present = if in_place {
        active_present
    } else {
        slot.is_some()
    };
    (present, path.clone(), path)
}

/// 磁盘上可识别的核心槽位目录名（激活目录 `dsh` 及其它文件返回 None）。
fn slot_tag(name: &str) -> Option<&str> {
    (name.starts_with("dsh-") || name.starts_with("src-") || name.starts_with(".retired-"))
        .then_some(name)
}

/// 按给定版本行数据源构造核心列表（`release_metas` 为空即离线/本地视图）。
pub(super) fn rows_with_release_catalog<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    release_metas: Vec<download::DshPkgReleaseMeta>,
    remote_catalog_available: bool,
) -> Vec<HarnessCore> {
    let source = active_source(app_handle);
    let local = local_core(app_handle);
    let local_bin = local
        .as_ref()
        .map(|c| c.bin.to_string_lossy().into_owned())
        .or_else(|| find_user_dsh_bin(app_handle).map(|b| b.to_string_lossy().into_owned()));
    let local_error = (local.is_none() && local_bin.is_some())
        .then(|| "CORE_LOCAL_UNAVAILABLE: local core was found but is not runnable".to_string());

    let mut rows: Vec<HarnessCore> = vec![HarnessCore {
        id: "local".to_string(),
        source: CoreSource::Local,
        version: local
            .as_ref()
            .map(|c| c.version.clone())
            .unwrap_or_default(),
        tag: String::default(),
        path: local_bin.clone().unwrap_or_default(),
        dir: local
            .as_ref()
            .map(|c| c.package_dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        present: local.is_some(),
        active: source == CoreSource::Local,
        removable: false,
        preview: false,
        orphaned: false,
        bundled: false,
        error: local_error,
    }];

    // 当前要求的核心形态：asar 归档与展开后的目录树是并列的两条正路，只有与设置不符的
    // 目录核心才按历史遗留处理（退役槽位与 asar 模式下残留的目录核心）。
    let core_asar = config::get_store_dat_setting(app_handle).core_asar;

    let bundled_active = active_is_bundled(app_handle);
    if let Some(row) = bundled_core_row(app_handle, core_asar, bundled_active) {
        rows.insert(0, row);
    }

    // 激活的预打包信息：tag（可空，旧安装无记录）+ 原地的 ASAR 目录状态。
    // ASAR 核心固定保留在 `dependencies/dsh`，即使当前生效的是 npm 或本地核心也要
    // 如实列出它的版本行；是否「当前使用」由实际活动根单独判断。
    let active_tag = config::get_store_dat_setting(app_handle).dsh_pkg_tag;
    let active_dir = dependencies_dir(app_handle).join("dsh");
    let actual_active = config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH);
    let active_running = source == CoreSource::App && same_dir(&actual_active, &active_dir);
    let active_present = config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
        &config::dsh_binary_at(&active_dir, app_handle));
    // 激活核心按「版本」而非 tag 匹配版本行：pkg 仓库会对同一版本重打包/打
    // 测试 tag，版本行去重后保留的 tag 未必等于本机安装时的记录 tag。按 tag
    // 精确匹配会让激活版本行误标「未下载」并在列表底部多出一条重复激活行。
    // 激活副本的引擎版本：发行包清单里 `dependencies["@deepseek-ai/dsh"]` 是打包时钉住的
    // 引擎版本（版本行的版本号就是它），顶层 `version` 还滞后一个发行版。旧记录没有版本
    // 号时从激活目录兜底读取。
    let manifest_version = active_present
        .then(|| read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
            &active_dir))
        .flatten()
        .or_else(|| config::get_dsh_version(app_handle));
    // 就地安装的激活副本（`dependencies/dsh` 那一份目录）的 release 身份只认 store 里的
    // tag 记录：引擎版本号只是"版本行的版本号"，凭它认领版本行会把这份目录标成另一个
    // tag 的已装行——切换找不到槽位（CORE_VERSION_NOT_DOWNLOADED）、卸载找不到目录
    // （CORE_VERSION_NOT_FOUND），并吞掉核心更新提示（issue #790）。
    // 随包内核激活时（`app-bundled` 行已经代表它）不再让版本行认领同一份目录。
    let active_legacy = core_asar && is_directory_core(&active_dir);
    let installed_release = (!bundled_active && !active_legacy && active_present)
        .then(|| trusted_release_version(active_tag.as_deref(), manifest_version.as_deref()))
        .flatten();

    // 版本行：GitHub releases（最新在前，含 Pre-release label）→ 按版本去重，
    // 同版本只保留最后一个 tag。releases 拉取失败（离线/限流）时回退 git tags，
    // 预览标记按 tag 命名兜底（见 `download::is_preview_tag`）。
    let version_tags = collect_release_version_tags(&release_metas);

    // 激活行就地标记：按版本匹配激活核心（不置顶，作为普通版本行标 active）
    let mut active_rendered = false;
    for (version, catalog_tag, preview) in &version_tags {
        // 已安装的预打包核心：即使本次以本地核心运行（source=Local）也要如实标为
        // "已安装"，避免本地核心出现后预打包被当作未下载/消失（issue #54）。
        let in_place = installed_release.as_deref() == Some(version.as_str());
        // 就地安装的副本没有槽位目录，它的 release 身份取 store 里的 tag 记录：同版本被
        // 重打包时版本行去重后保留的 tag 未必是本机安装时的那个，按它生成的 id 切换/
        // 卸载会找不到目录（issue #790）。
        let tag = if in_place {
            active_tag.as_deref().unwrap_or(catalog_tag.as_str())
        } else {
            catalog_tag.as_str()
        };
        let slot =
            existing_slot_dir(app_handle, tag).filter(|slot| installed_asar_slot(slot, app_handle));
        let slot_active = source == CoreSource::App
            && slot.as_ref().is_some_and(|slot| same_dir(&actual_active, slot));
        let is_active = (in_place && active_running) || slot_active;
        if is_active {
            active_rendered = true;
        }
        let removable = !in_place && !slot_active && slot.is_some();
        let (present, path, dir) = if slot_active {
            let s = slot
                .as_ref()
                .map(|slot| slot.to_string_lossy().into_owned())
                .unwrap_or_default();
            (true, s.clone(), s)
        } else {
            release_row_presence(&active_dir, active_present, slot.as_deref(), in_place)
        };
        rows.push(HarnessCore {
            id: format!("app-{tag}"),
            source: CoreSource::App,
            version: version.clone(),
            tag: tag.to_string(),
            path,
            dir,
            present,
            active: is_active,
            removable,
            preview: *preview,
            orphaned: false,
            bundled: false,
            error: None,
        });
    }

    // 激活副本没能对上任何版本行（离线/限流/tag 被移除/记录与清单不一致）：补一行没有
    // release 身份的旧激活行，按清单引擎版本如实呈现为"已安装"，激活入口走
    // `set_active("app")`。它没有槽位目录，因此既不列 tag 也不提供卸载（issue #790）。
    // 纳入版本行之后，保持列表不置顶；无论当前是否以本地核心运行都要列出，
    // 避免"本地核心出现后预打包消失"。
    // 随包内核已独立成行时不再兜底：`active_dir` 就是随包目录，再补一行会把下载版本
    // 的旧 tag 指向随包目录，出现重复且错误的「当前使用中」。
    if !active_rendered && (active_running || active_legacy) && !bundled_active {
        rows.push(fallback_active_row(
            &active_dir,
            active_running && !active_legacy,
            active_legacy,
            manifest_version.as_deref(),
            active_tag.as_deref(),
        ));
    }

    // 磁盘扫描：tags 拉取失败/限流，或存在已下载但不在 tags 列表的版本（被移除的
    // 测试打包）时，把已下载的 `dsh-*` 槽位补进列表；同样按版本去重。
    // 激活版本已由版本行（或底部激活行）呈现，先放入 seen 避免扫描再补一条重复行。
    // 只放可信的 release 身份：认不出身份时就别拿清单引擎版本顶替，否则版本号相同的
    // 真实槽位会被跳过，既看不见也卸不掉，更新提示还会当成「没装过」再让用户重下一遍
    // （issue #790）。
    let mut seen_versions: HashSet<String> =
        version_tags.iter().map(|(v, _, _)| v.clone()).collect();
    let known_tags: HashSet<String> = version_tags.iter().map(|(_, tag, _)| tag.clone()).collect();
    let mut seen_tags = known_tags.clone();
    if !bundled_active && let Some(v) = &installed_release {
        seen_versions.insert(v.clone());
    }
    if let Ok(entries) = std::fs::read_dir(dependencies_dir(app_handle)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // 槽位目录名即 tag（`dsh-0.1.0-rc.8-...`）。`dsh` 为激活目录，跳过。
            let Some(tag) = slot_tag(&name) else { continue };
            let tag = tag.to_string();
            if !entry.path().is_dir() {
                continue;
            }
            let version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
                &entry.path())
                .or_else(|| download::parse_version_from_tag(&tag))
                .unwrap_or_default();
            let dir = entry.path();
            if safe_slot_path(&dependencies_dir(app_handle), &tag).is_err() {
                continue;
            }
            let legacy = is_directory_core(&dir) && (core_asar || name.starts_with(".retired-"));
            let is_active = source == CoreSource::App && same_dir(&dir, &actual_active);
            if is_active && !legacy && known_tags.contains(&tag) {
                continue;
            }
            if !legacy && (version.is_empty() || !seen_tags.insert(tag.clone())) {
                continue;
            }
            let orphaned = legacy || (remote_catalog_available && !known_tags.contains(&tag));
            let duplicate_version = !orphaned && !seen_versions.insert(version.clone());
            if !is_active && duplicate_version {
                continue;
            }
            rows.push(HarnessCore {
                id: if legacy {
                    format!("app-retired-{tag}")
                } else {
                    format!("app-{tag}")
                },
                source: CoreSource::App,
                version: version.clone(),
                tag: tag.clone(),
                path: dir.to_string_lossy().into_owned(),
                dir: dir.to_string_lossy().into_owned(),
                present: legacy || installed_asar_slot(&dir, app_handle),
                active: is_active,
                removable: !is_active,
                // 无远程元数据（离线/限流）：预览标记按 tag 命名兜底
                preview: download::is_preview_tag(&tag),
                orphaned,
                bundled: false,
                error: legacy.then(|| {
                    "CORE_VERSION_LEGACY_DIRECTORY: managed directory cores are retired".to_string()
                }),
            });
        }
    }

    rows
}

/// 就地安装的激活副本（`dependencies/dsh`）的 release 身份：只认 store 里的 tag 记录，
/// 且记录里的版本号必须与清单里的引擎版本一致。
///
/// 发行包 package.json 里 `dependencies["@deepseek-ai/dsh"]` 是打包时钉住的引擎版本、
/// 顶层 `version` 还滞后一个发行版，都不是 release 身份；记录与清单不一致说明记录停在
/// 上一次安装（切换中断/就地覆盖），此时任何版本行都不能认领这份目录，交给无 tag 的
/// `app` 兜底行如实呈现（issue #790）。
pub(super) fn trusted_release_version(
    active_tag: Option<&str>,
    manifest_version: Option<&str>,
) -> Option<String> {
    let version = active_tag.and_then(download::parse_version_from_tag)?;
    (Some(version.as_str()) == manifest_version).then_some(version)
}

pub(super) fn rows_with_npm_catalog<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    versions: Vec<String>,
    remote_catalog_available: bool,
) -> Vec<HarnessCore> {
    let source = active_source(app_handle);
    let local = local_core(app_handle);
    let local_bin = local
        .as_ref()
        .map(|core| core.bin.to_string_lossy().into_owned())
        .or_else(|| find_user_dsh_bin(app_handle).map(|bin| bin.to_string_lossy().into_owned()));
    let local_version = local.as_ref().map(|core| core.version.as_str());
    let local_error = (local.is_none() && local_bin.is_some())
        .then(|| "CORE_LOCAL_UNAVAILABLE: local core was found but is not runnable".to_string());

    let mut rows: Vec<HarnessCore> = vec![HarnessCore {
        id: "local".to_string(),
        source: CoreSource::Local,
        version: local
            .as_ref()
            .map(|core| core.version.clone())
            .unwrap_or_default(),
        tag: String::default(),
        path: local_bin.clone().unwrap_or_default(),
        dir: local
            .as_ref()
            .map(|core| core.package_dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        present: local.is_some(),
        active: source == CoreSource::Local,
        removable: false,
        preview: false,
        orphaned: false,
        bundled: false,
        error: local_error,
    }];

    let bundled_dir = config::dependencies::bundled_core_dir(app_handle);
    let bundled_active = active_is_bundled(app_handle);
    if let Some(dir) = &bundled_dir {
        let version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
            dir).unwrap_or_default();
        let dir_str = dir.to_string_lossy().into_owned();
        rows.insert(
            0,
            HarnessCore {
                id: BUNDLED_CORE_ID.to_string(),
                source: CoreSource::App,
                version,
                tag: String::default(),
                path: dir_str.clone(),
                dir: dir_str,
                present: config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
                    &config::dsh_binary_at(dir, app_handle)),
                active: bundled_active,
                removable: false,
                preview: false,
                orphaned: false,
                bundled: true,
                error: None,
            },
        );
    }

    let npm_root = npm_dependencies_dir(app_handle);
    let npm_running = source == CoreSource::App && running_npm(app_handle);
    let recorded = config::get_store_dat_setting(app_handle)
        .dsh_core_version
        .and_then(|value| config::normalize_core_version(&value));
    let active_slot = recorded.clone().and_then(|version| {
        existing_slot_dir_in(&npm_root, &version).filter(|dir| installed_npm_slot(dir, app_handle))
    });

    let mut active_rendered = false;
    let delivery = super::super::directory_core_delivery();
    for version in &versions {
        let installed = existing_slot_dir_in(&npm_root, version)
            .filter(|dir| installed_npm_slot(dir, app_handle));
        let slot = installed
            .as_ref()
            .filter(|dir| super::super::directory_slot_ready(dir, delivery));
        let is_active =
            npm_running && recorded.as_deref() == Some(version.as_str()) && installed.is_some();
        if is_active {
            active_rendered = true;
        }
        if local_version == Some(version.as_str()) && installed.is_none() {
            continue;
        }
        let removable = installed.is_some() && !is_active;
        let shown = if is_active { installed.as_ref() } else { slot };
        let (present, path, dir) = if let Some(slot) = &shown {
            let slot = slot.to_string_lossy().into_owned();
            (true, slot.clone(), slot)
        } else {
            (false, String::default(), String::default())
        };
        rows.push(HarnessCore {
            id: format!("app-{version}"),
            source: CoreSource::App,
            version: version.clone(),
            tag: String::default(),
            path,
            dir,
            present,
            active: is_active,
            removable,
            preview: download::npm::is_preview_version(version),
            orphaned: false,
            bundled: false,
            error: None,
        });
    }

    let mut seen_versions: HashSet<String> = versions.iter().cloned().collect();
    let mut seen_slots: HashSet<String> = versions.iter().cloned().collect();

    if npm_running && !active_rendered && let Some(dir) = &active_slot {
        rows.push(HarnessCore {
            id: "app".to_string(),
            source: CoreSource::App,
            version: recorded.clone().unwrap_or_default(),
            tag: String::default(),
            path: dir.to_string_lossy().into_owned(),
            dir: dir.to_string_lossy().into_owned(),
            present: true,
            active: true,
            removable: false,
            orphaned: false,
            bundled: false,
            preview: recorded
                .as_deref()
                .is_some_and(download::npm::is_preview_version),
            error: None,
        });
        if let Some(version) = &recorded {
            seen_versions.insert(version.clone());
        }
        if let Some(slot) = dir.file_name() {
            seen_slots.insert(slot.to_string_lossy().into_owned());
        }
    }

    if !npm_running && source == CoreSource::App && !bundled_active {
        let active_dir = config::get_dsh_install_path(app_handle);
        if config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(&active_dir, app_handle)) {
            let tag = config::get_store_dat_setting(app_handle).dsh_pkg_tag.unwrap_or_default();
            let version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
                &active_dir).unwrap_or_else(|| {
                download::parse_version_from_tag(&tag).unwrap_or_default()
            });
            let dir = active_dir.to_string_lossy().into_owned();
            rows.push(HarnessCore {
                id: "app".to_string(),
                source: CoreSource::App,
                version,
                tag,
                path: dir.clone(),
                dir,
                present: true,
                active: true,
                removable: false,
                preview: false,
                orphaned: false,
                bundled: false,
                error: None,
            });
        }
    }

    // 目录清单不可用时没有对应行可去重，预置记录版本反而会把盘上的已下载槽位藏掉。
    if remote_catalog_available && let Some(version) = &recorded {
        seen_versions.insert(version.clone());
    }
    if let Ok(entries) = std::fs::read_dir(&npm_root) {
        for entry in entries.flatten() {
            let slot = entry.file_name().to_string_lossy().into_owned();
            if slot.starts_with('.') || slot.starts_with("dsh-") || slot.starts_with("src-") || !entry.path().is_dir() {
                continue;
            }
            if safe_slot_path(&npm_root, &slot).is_err() || !seen_slots.insert(slot.clone()) {
                continue;
            }
            let dir = entry.path();
            let version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
                &dir).unwrap_or_default();
            if version.is_empty() {
                continue;
            }
            let present = installed_npm_slot(&dir, app_handle)
                && super::super::directory_slot_ready(&dir, delivery);
            let orphaned = remote_catalog_available && !seen_versions.contains(&version);
            if !orphaned && !seen_versions.insert(version.clone()) {
                continue;
            }
            let dir_str = dir.to_string_lossy().into_owned();
            rows.push(HarnessCore {
                id: format!("app-{slot}"),
                source: CoreSource::App,
                version: version.clone(),
                tag: String::default(),
                path: dir_str.clone(),
                dir: dir_str,
                present,
                active: false,
                removable: true,
                preview: download::npm::is_preview_version(&version),
                orphaned,
                bundled: false,
                error: None,
            });
        }
    }

    rows
}


/// 构造某个已下载 tag 的核心行（下载完成/已存在时返回）。
pub(super) fn row_for_tag(app_handle: &AppHandle, tag: &str, dir: &Path) -> HarnessCore {
    let active = config::get_dsh_pkg_tag(app_handle).as_deref() == Some(tag)
        && active_source(app_handle) == CoreSource::App
        && running_asar(app_handle);
    let dir_str = dir.to_string_lossy().into_owned();
    HarnessCore {
        id: format!("app-{tag}"),
        source: CoreSource::App,
        version: download::parse_version_from_tag(tag).unwrap_or_default(),
        tag: tag.to_string(),
        path: dir_str.clone(),
        dir: dir_str,
        present: true,
        active,
        removable: true,
        preview: download::is_preview_tag(tag),
        orphaned: false,
        bundled: false,
        error: None,
    }
}

pub(super) fn row_for_npm_version(app_handle: &AppHandle, version: &str, dir: &Path) -> HarnessCore {
    let active = config::get_dsh_core_version(app_handle).as_deref() == Some(version)
        && active_source(app_handle) == CoreSource::App
        && running_npm(app_handle);
    let dir_str = dir.to_string_lossy().into_owned();
    HarnessCore {
        id: format!("app-{version}"),
        source: CoreSource::App,
        version: version.to_string(),
        tag: String::default(),
        path: dir_str.clone(),
        dir: dir_str,
        present: true,
        active,
        removable: true,
        preview: download::npm::is_preview_version(version),
        orphaned: false,
        bundled: false,
        error: None,
    }
}
