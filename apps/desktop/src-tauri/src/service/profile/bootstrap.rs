use super::*;

/// 初始化档案目录：与官方 `dsh-app-boot::initProfile` 的产物一致
/// 官方 `initProfile` 形态的档案清单（web 模板 bundles + 桌面端默认官方 bundle）。
pub(super) fn web_profile_manifest(id: &str) -> serde_json::Value {
    let bundles: Vec<&str> = WEB_PROFILE_BUNDLES
        .iter()
        .chain(DESKTOP_DEFAULT_BUNDLES.iter())
        .copied()
        .collect();
    serde_json::json!({
        "name": format!("dsh-profile-{id}"),
        "private": true,
        "dependencies": {},
        "dsh": { "profile": { "bundles": bundles } }
    })
}

pub(super) fn plugin_market_entry_yaml() -> String {
    format!(
        "- id: {PLUGIN_MARKET_ENTRY_ID}\n  config:\n    indexes:\n      - {DEFAULT_PLUGIN_MARKET_INDEX}\n"
    )
}

/// 首次播种时向档案补丁层追加默认插件市场配置；已有 `plugin-market` 条目
/// （用户改过源或停用）时保持原样，避免与设置页的写入互相覆盖。
pub(super) fn ensure_profile_market_index(dir: &Path) -> Result<bool, String> {
    let patch_path = dir.join("cordis.patch.yml");
    let entry_yaml = plugin_market_entry_yaml();
    let content = match fs::read_to_string(&patch_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let header = PROFILE_PATCH_TEMPLATE.strip_suffix("[]\n").unwrap_or("");
            atomic_write(&patch_path, &format!("{header}{entry_yaml}"), "PROFILE_PATCH_WRITE")?;
            log::info!(
                "Profile patch seeded with the default plugin market index: {}",
                patch_path.display()
            );
            return Ok(true);
        }
        Err(error) => {
            return Err(format!(
                "PROFILE_PATCH_READ_FAILED: {}: {error}",
                patch_path.display()
            ))
        }
    };
    let document = if content.trim().is_empty() {
        Value::Sequence(Vec::new())
    } else {
        let parsed = crate::service::plugin::parse_patch_layer(&content)
            .map_err(|e| format!("PROFILE_PATCH_PARSE_FAILED: {e}"))?;
        match parsed {
            Value::Sequence(_) => parsed,
            Value::Null => Value::Sequence(Vec::new()),
            _ => {
                return Err(
                    "PROFILE_PATCH_NOT_ARRAY: cordis.patch.yml must be a top-level array"
                        .to_string(),
                )
            }
        }
    };
    let Value::Sequence(entries) = &document else {
        unreachable!();
    };
    if entries
        .iter()
        .any(|entry| entry.get("id").and_then(Value::as_str) == Some(PLUGIN_MARKET_ENTRY_ID))
    {
        return Ok(false);
    }
    let rendered = if entries.is_empty() {
        let kept: Vec<&str> = content
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                trimmed != "[]"
                    && !trimmed
                        .strip_prefix("[]")
                        .is_some_and(|rest| rest.trim_start().starts_with('#'))
            })
            .collect();
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&entry_yaml);
        out
    } else {
        let block = content
            .lines()
            .find(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.starts_with('#')
            })
            .is_some_and(|line| line.trim_start().starts_with('-'));
        if block {
            let mut out = content.clone();
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&entry_yaml);
            out
        } else {
            let mut next = entries.clone();
            let entry: Value = serde_yaml::from_str(&entry_yaml)
                .map_err(|e| format!("PROFILE_PATCH_RENDER_FAILED: {e}"))?;
            if let Value::Sequence(mut rows) = entry {
                next.append(&mut rows);
            }
            crate::service::plugin::render_patch_layer(&Value::Sequence(next))
                .map_err(|e| format!("PROFILE_PATCH_RENDER_FAILED: {e}"))?
        }
    };
    atomic_write(&patch_path, &rendered, "PROFILE_PATCH_WRITE")?;
    log::info!(
        "Profile patch seeded with the default plugin market index: {}",
        patch_path.display()
    );
    Ok(true)
}

pub(super) fn defaults_seeded(dir: &Path) -> bool {
    dir.join(PROFILE_DEFAULTS_MARKER).is_file()
}

pub(super) fn mark_defaults_seeded(dir: &Path) -> Result<bool, String> {
    if defaults_seeded(dir) {
        return Ok(false);
    }
    fs::create_dir_all(dir).map_err(|e| format!("PROFILE_DEFAULTS_MARKER_MKDIR: {e}"))?;
    atomic_write(
        &dir.join(PROFILE_DEFAULTS_MARKER),
        PROFILE_DEFAULTS_MARKER_CONTENT,
        "PROFILE_DEFAULTS_MARKER_WRITE",
    )?;
    Ok(true)
}

/// 补齐 web 核心层，并在首次迁移时播种桌面端默认官方 bundle 及默认插件市场
/// 目录源；禁用与内置调度冲突的历史官方实验 bundle，不卸载依赖。
/// 默认 bundle 和市场源只播种一次：之后的启动、升级或重复准备只保留用户当前
/// 选择，用户关闭官方默认 bundle 后不会被自动恢复。
/// 非 web 档案保持原样；损坏清单报错，不静默重建。返回是否修改了档案文件。
pub(super) fn ensure_profile_core_bundles(dir: &Path, id: &str) -> Result<bool, String> {
    let manifest_path = dir.join("package.json");
    let mut manifest: serde_json::Value = match fs::read_to_string(&manifest_path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
            format!(
                "PROFILE_MANIFEST_PARSE_FAILED: {}: {e}",
                manifest_path.display()
            )
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|e| format!("PROFILE_MKDIR: {e}"))?;
            let manifest = web_profile_manifest(id);
            write_profile_manifest_file(&manifest_path, &manifest)?;
            log::info!(
                "Profile manifest created with the official web template: {}",
                manifest_path.display()
            );
            if let Err(error) = ensure_profile_market_index(dir) {
                log::warn!("PROFILE_MARKET_INDEX_SKIPPED: {error}");
            }
            mark_defaults_seeded(dir)?;
            return Ok(true);
        }
        Err(error) => {
            return Err(format!(
                "PROFILE_MANIFEST_READ_FAILED: {}: {error}",
                manifest_path.display()
            ))
        }
    };

    let existing = manifest
        .pointer("/dsh/profile/bundles")
        .and_then(serde_json::Value::as_array);
    let current: Vec<String> = existing
        .map(|bundles| {
            bundles
                .iter()
                .filter_map(|bundle| bundle.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if let Some(foreign) = current
        .iter()
        .find(|bundle| NON_WEB_SURFACE_BUNDLES.contains(&bundle.as_str()))
    {
        log::warn!(
            "PROFILE_CORE_BUNDLES_SKIPPED: profile {id} is a non-web dsh surface ({foreign}); \
             leaving {} untouched (the web layer would duplicate loader entries)",
            manifest_path.display()
        );
        return Ok(false);
    }

    let seeded = defaults_seeded(dir);
    // 历史实验调度若排在桌面调度后，禁用覆写会落空；直接关闭组合包，不改核心加载器。
    // 首次迁移把默认官方 bundle 播种到核心层之后；之后只保留用户当前的列表，
    // 用户移除或关闭的默认 bundle 不再补回。
    let mut desired: Vec<String> = WEB_PROFILE_BUNDLES
        .iter()
        .map(|bundle| (*bundle).to_string())
        .collect();
    if !seeded {
        desired.extend(DESKTOP_DEFAULT_BUNDLES.iter().map(|bundle| (*bundle).to_string()));
    }
    desired.extend(
        current
            .iter()
            .filter(|bundle| {
                !WEB_PROFILE_BUNDLES.contains(&bundle.as_str())
                    && (seeded || !DESKTOP_DEFAULT_BUNDLES.contains(&bundle.as_str()))
                    && bundle.as_str() != "@deepseek-ai/dsh-experimental-schedule-bundle"
            })
            .cloned(),
    );
    if existing.is_some() && current == desired {
        if seeded {
            return Ok(false);
        }
        ensure_profile_market_index(dir)?;
        return mark_defaults_seeded(dir);
    }

    let root = manifest
        .as_object_mut()
        .ok_or_else(|| format!("PROFILE_MANIFEST_NOT_OBJECT: {}", manifest_path.display()))?;
    let dsh = root
        .entry("dsh".to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            format!(
                "PROFILE_MANIFEST_DSH_NOT_OBJECT: {}",
                manifest_path.display()
            )
        })?;
    let profile = dsh
        .entry("profile".to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            format!(
                "PROFILE_MANIFEST_PROFILE_NOT_OBJECT: {}",
                manifest_path.display()
            )
        })?;
    profile.insert("bundles".to_string(), serde_json::json!(desired));
    write_profile_manifest_file(&manifest_path, &manifest)?;
    log::warn!(
        "PROFILE_CORE_BUNDLES_RESTORED: profile {id} web bundles normalized from {:?} to {:?} in {}",
        current,
        desired,
        manifest_path.display()
    );
    if !seeded {
        if let Err(error) = ensure_profile_market_index(dir) {
            log::warn!("PROFILE_MARKET_INDEX_SKIPPED: {error}");
        }
        mark_defaults_seeded(dir)?;
    }
    Ok(true)
}

/// 写回档案清单（pretty JSON + 尾换行，与 dsh `initProfile` 产物形态一致）。
///
/// 同目录临时文件 + rename 原子替换（与 `service::plugin::internal` 的清单写回同
/// 一策略）：写入中途崩溃/断电不会留下截断的 `package.json`——不可解析的清单不在
/// 自愈范围内（可能承载用户数据，只报错不重建），截断即等于把可恢复状态变成
/// 永久不可恢复。
pub(super) fn write_profile_manifest_file(path: &Path, manifest: &serde_json::Value) -> Result<(), String> {
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|e| format!("PROFILE_MANIFEST_RENDER: {e}"))?;
    atomic_write(path, &format!("{content}\n"), "PROFILE_MANIFEST_WRITE")
}

/// 同目录临时文件 + rename 的原子替换写入：写临时文件失败或 rename 失败都清理
/// 临时文件并返回 `<code>: <原因>`。写入中途崩溃/断电不会留下截断的目标文件。
pub(super) fn atomic_write(path: &Path, content: &str, code: &str) -> Result<(), String> {
    let temp = path.with_extension(format!("json.profile.{}.tmp", std::process::id()));
    if let Err(e) = fs::write(&temp, content) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{code}: {e}"));
    }
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{code}: {e}"));
    }
    Ok(())
}

/// spawn dsh 之前调用：确保当前档案带上桌面端内嵌 web UI 依赖的核心 bundle 层。
///
/// 返回是否发生了补齐。`web` 等官方模板档案缺失时交由 dsh 按模板初始化（这里
/// 不抢先建目录）；档案已存在但缺核心层（issue #452 的「只有 dsh-base + 插件」
/// 形态：宿主不提供 webServer/connection，内置插件恒为 pending，服务必然启动
/// 失败）时补齐并写回，令本轮启动即可恢复。
pub fn ensure_active_profile_core_bundles(
    app_handle: &AppHandle,
    profile: &str,
) -> Result<bool, String> {
    prepare_at(&config::get_dsh_data_path(app_handle), profile)
}

pub(crate) fn prepare_at(data_home: &Path, id: &str) -> Result<bool, String> {
    let dir = fs_guard::join_safe(&data_home.join("profiles"), id)?;
    if !dir.is_dir() {
        return Ok(false);
    }
    ensure_profile_core_bundles(&dir, id)
}

/// 初始化档案目录：与官方 `dsh-app-boot::initProfile` 的产物一致
/// （web 模板 bundles；已有文件绝不覆盖，重跑为 no-op），并补齐既有清单缺失的
/// 核心 web bundle 层（见 [`ensure_profile_core_bundles`]）。
pub(super) fn init_profile_dir(dir: &Path, id: &str) -> Result<(), String> {
    // 建目录 + 真实写入探测：目录已存在但属主不是当前用户时（issue #466，典型：
    // 此前用 sudo 运行过 dsh），std 的 `create_dir_all` 会直接返回 Ok，直到后面
    // 写清单才以裸 EACCES 失败——`PROFILE_MKDIR: Permission denied` 报的就是这条
    // 路径。用 perm 的探测把「不可写 + 属主 + chown 命令」在最早一步给出。
    crate::service::perm::ensure_dir_writable(dir, "PROFILE_MKDIR")?;

    ensure_profile_core_bundles(dir, id)?;

    let patch_path = dir.join("cordis.patch.yml");
    if !patch_path.exists() {
        fs::write(&patch_path, PROFILE_PATCH_TEMPLATE)
            .map_err(|e| format!("PROFILE_PATCH_WRITE: {e}"))?;
    }

    let workspace_path = dir.join("pnpm-workspace.yaml");
    if !workspace_path.exists() {
        fs::write(&workspace_path, PROFILE_PNPM_WORKSPACE)
            .map_err(|e| format!("PROFILE_WORKSPACE_WRITE: {e}"))?;
    }

    // pnpm 无 TTY 环境重装/更新会触发交互确认（ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY），
    // 与 ensure_profile_npmrc 一致地预写 .npmrc（幂等，绝不覆盖已有配置）。
    let npmrc_path = dir.join(".npmrc");
    let npmrc_existing = fs::read_to_string(&npmrc_path).unwrap_or_default();
    if !npmrc_existing
        .lines()
        .any(|l| l.trim() == "confirmModulesPurge=false")
    {
        let mut content = npmrc_existing;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str("confirmModulesPurge=false\n");
        fs::write(&npmrc_path, content).map_err(|e| format!("PROFILE_NPMRC_WRITE: {e}"))?;
    }

    Ok(())
}
