use tauri_specta::Event as _;
use super::*;

/// 档案 `node_modules/.modules.yaml` 记录的 `storeDir` 原文（含 `v11` 这类版本段）。
///
/// 这是 pnpm 自己写下的安装布局事实，兼容性判断必须拿它与候选 pnpm 实际解析出的
/// store 路径比对，不能拿 CLI 主版本去对 store 目录号：pnpm 12 的 store 版本仍是
/// v11，两者早已不是一一对应（issue #1663）。
pub(crate) fn profile_store_dir(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) -> Option<String> {
    profile_store_dir_at(&profile_dir(app_handle, ctx.profile()))
}

pub(crate) fn profile_store_dir_at(profile_dir: &Path) -> Option<String> {
    parse_store_dir_from_modules_yaml(&read_modules_yaml_at(profile_dir)?)
}

/// 候选 pnpm 与档案 `.modules.yaml` 记录之间的 store 兼容关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoreCompat {
    /// pnpm 自己解析出的 store 与记录完全一致（pnpm 会继续安装）。
    Matches,
    /// 明确解析到另一份 store（pnpm 会以 `ERR_PNPM_UNEXPECTED_STORE` 拒绝）。
    Differs,
    /// 探测不可用，无法判断（不得据此删除档案元数据）。
    Unknown,
}

/// 判定候选 pnpm 的 store 兼容性：先看 `pnpm store path` 的解析结果，探测失败才退回
/// 「CLI 主版本 == store 版本号」这个旧口径。
///
/// 旧口径在 pnpm 12 上永远不成立（12 用 store v11），会把兼容的组合误判为不兼容并
/// 清空 `.modules.yaml`（issue #1663）。因此只有两者相等时才算匹配；不相等只代表
/// 无法确认，不能当作 `Differs`。
pub(crate) fn store_compat(
    recorded_store: &str,
    resolved_store: Option<&str>,
    cli_major: Option<u32>,
) -> StoreCompat {
    if let Some(resolved) = resolved_store {
        return if store_paths_equal(recorded_store, resolved) {
            StoreCompat::Matches
        } else {
            StoreCompat::Differs
        };
    }
    match (cli_major, parse_store_version_from_store_dir(recorded_store)) {
        (Some(major), Some(version)) if major == version => StoreCompat::Matches,
        _ => StoreCompat::Unknown,
    }
}

/// pnpm 解析出的 store 路径是否就是档案记录的那一份。
///
/// pnpm 自己的 `checkCompatibility` 就是比较完整 store 路径；这里只做可移植的
/// 归一化（分隔符、末尾分隔符，Windows 上大小写不敏感）。
pub(super) fn store_paths_equal(recorded_store: &str, resolved_store: &str) -> bool {
    fn normalize(path: &str) -> String {
        let trimmed = path.trim().trim_end_matches(['\\', '/']);
        let normalized = if trimmed.is_empty() { path.trim() } else { trimmed };
        normalized.replace('\\', "/")
    }
    let recorded = normalize(recorded_store);
    let resolved = normalize(resolved_store);
    if cfg!(windows) {
        recorded.eq_ignore_ascii_case(&resolved)
    } else {
        recorded == resolved
    }
}

/// 从 store 目录末段解析版本号（`...\store\v11` → 11）。
pub(super) fn parse_store_version_from_store_dir(store_dir: &str) -> Option<u32> {
    let last = store_dir
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()?;
    last.strip_prefix('v')?.parse().ok()
}

/// 仅当选定的 pnpm 明确解析到另一份 store 时才删除元数据（触发全量重建）。
///
/// 探测不可用的组合绝不删除元数据，否则一次误判就会把整个档案当全新安装重建
/// （issue #1663）。
pub(super) fn reset_modules_metadata_if_store_differs(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    window: &Window,
    recorded_store: &str,
    compat: StoreCompat,
) {
    if compat != StoreCompat::Differs {
        return;
    }
    log::warn!(
        "the pnpm in use resolves a different store than the profile record ({recorded_store}); resetting profile modules metadata"
    );
    if reset_incompatible_modules_metadata(ctx, app_handle) {
        let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                line: "[pnpm] the pnpm in use resolves a different store than this profile's modules metadata; rebuilding the profile modules metadata".to_string(),
            }));
    }
}

/// 探测候选 pnpm 实际解析出的 store 路径（`pnpm store path`）。
///
/// 子进程带上与 [`super::super::env::build_plugin_envs`] 相同的 store 下传：档案记录的
/// store 基目录压过用户级/全局配置，探测结果就是安装子进程会用的那份 store。
/// 返回值含 `v11` 这类 store 版本段，可直接与 `.modules.yaml` 的 `storeDir` 比对。
pub(super) async fn pnpm_store_path_at_bounded(
    services: &PluginServices,
    pnpm: &Path,
    store_base_dir: &str,
    cwd: &Path,
    node: Option<&Path>,
    bin_dir: Option<&Path>,
    owner: ProcessOwner,
) -> Result<Option<String>, String> {
    let mut command = pnpm_probe_command(pnpm, &["store", "path"], node, bin_dir);
    command.current_dir(cwd);
    pin_store_probe_env(&mut command, store_base_dir);
    let Some(output) = pnpm_probe_at_bounded(services, pnpm, command, owner).await? else {
        return Ok(None);
    };
    Ok(parse_pnpm_store_path_output(pnpm, &output))
}

/// 用户版 pnpm 与档案 store 记录的兼容判定；探测不可用时按 CLI 主版本兜底。
pub(crate) async fn user_pnpm_store_compat(
    services: &PluginServices,
    pnpm: &Path,
    recorded_store: &str,
    cli_major: Option<u32>,
    cwd: &Path,
    node: Option<&Path>,
    bin_dir: Option<&Path>,
    owner: ProcessOwner,
) -> Result<StoreCompat, String> {
    let resolved = pnpm_store_path_at_bounded(
        services,
        pnpm,
        &strip_store_version(recorded_store),
        cwd,
        node,
        bin_dir,
        owner,
    )
    .await?;
    Ok(store_compat(recorded_store, resolved.as_deref(), cli_major))
}

/// 捆绑版 pnpm 与档案 store 记录的兼容判定。
///
/// 捆绑版是纯 JS 发行，经随包 Node 执行（与 shim 的 NODE/PNPM_BIN 转发一致），
/// 因此探测也必须走 Node。
pub(crate) async fn bundled_pnpm_store_compat(
    app_handle: &AppHandle,
    recorded_store: &str,
    cwd: &Path,
    owner: ProcessOwner,
) -> Result<StoreCompat, String> {
    let bundled = config::get_pnpm_binary_path(app_handle);
    if !bundled.is_file() {
        return Ok(StoreCompat::Unknown);
    }
    let mut command = crate::service::workflow::node_command(app_handle)?;
    command.arg(&bundled);
    command.args(["store", "path"]);
    command.current_dir(cwd);
    pin_store_probe_env(&mut command, &strip_store_version(recorded_store));
    let Some(output) = pnpm_probe_at_bounded(&ensure_services(app_handle).plugin, &bundled,
        command, owner).await? else {
        return Ok(StoreCompat::Unknown);
    };
    let resolved = parse_pnpm_store_path_output(&bundled, &output);
    Ok(store_compat(
        recorded_store,
        resolved.as_deref(),
        bundled_pnpm_major(app_handle),
    ))
}

pub(super) fn pin_store_probe_env(command: &mut std::process::Command, store_base_dir: &str) {
    // pnpm 10 认 npm_config_*，pnpm 11+ 认 pnpm_config_*；两个前缀同设，值相同。
    command.env("npm_config_store_dir", store_base_dir);
    command.env("pnpm_config_store_dir", store_base_dir);
}

/// `pnpm store path` 的输出（末行形似绝对路径的内容），不可解析时返回 None。
pub(super) fn parse_pnpm_store_path_output(pnpm: &Path, output: &std::process::Output) -> Option<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::warn!(
            "pnpm store path probe failed for {} with status {}: {}",
            pnpm.display(),
            output.status,
            stderr.trim()
        );
        return None;
    }
    parse_pnpm_store_path_stdout(&String::from_utf8_lossy(&output.stdout))
}

pub(super) fn parse_pnpm_store_path_stdout(stdout: &str) -> Option<String> {
    // 不能只取最后一个非空行：用户的 pnpm 包装脚本可能在成功后追加
    // `pnpm wrapper: done` 之类的诊断，把它当成 store 路径会得出「不兼容」
    // 并误删 `.modules.yaml`。只接受形似绝对路径的行。
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && looks_like_store_path(line))
        .map(str::to_string)
}

pub(super) fn looks_like_store_path(line: &str) -> bool {
    if Path::new(line).is_absolute() {
        return true;
    }
    // 探测与用例要跨平台稳定：Windows 盘符/UNC 与 Unix 根路径都算绝对路径，
    // 不依赖当前宿主平台的 `Path::is_absolute` 判定。
    if line.starts_with('/') || line.starts_with(r"\\") {
        return true;
    }
    let bytes = line.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// 档案 `node_modules` 使用的 pnpm store 主版本（`<profile>/node_modules/.modules.yaml`
/// 的 `storeDir` 路径段，如 `...\store\v10` → 10）。
///
/// pnpm 10 与 11 的 store 布局互不兼容：用与 store 主版本不一致的 pnpm 更新
/// 已装插件会 `ERR_PNPM_UNEXPECTED_STORE` 退出。档案尚未安装过依赖（没有
/// node_modules）时返回 `None`，由调用方走"全新档案"逻辑。
pub(crate) fn profile_store_major_at(profile_dir: &Path) -> Option<u32> {
    parse_store_major_from_modules_yaml(&read_modules_yaml_at(profile_dir)?)
}

/// 档案 `node_modules/.modules.yaml` 记录的 pnpm store 基目录（去掉 `v10` 版本段）。
///
/// 与 [`profile_store_major_at`] 同源，但给出整条路径：pnpm 只在「解析出的 store」与
/// `node_modules/.modules.yaml` 记录的一致时才继续安装，否则 `ERR_PNPM_UNEXPECTED_STORE`。
/// 用户的 pnpm 用户级/全局配置（或 `npm_config_store_dir` 环境变量）可能把 store 指到
/// 别处，而档案早已按自己那份 store 装好——此时任何 `dsh plugin` 安装/升级都会失败，
/// 与插件本身无关。把这个基目录下传给子进程（见 [`super::super::env::build_plugin_envs`]）即可
/// 保证子进程落在与档案一致的那份 store 上。
///
/// 下传的必须是基目录而非记录原文（含版本段）：版本段由 pnpm 按自身主版本追加，见
/// [`strip_store_version`]。
pub(crate) fn profile_store_base_dir(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) -> Option<String> {
    profile_store_base_dir_at(&profile_dir(app_handle, ctx.profile()))
}

pub(crate) fn profile_store_base_dir_at(profile_dir: &Path) -> Option<String> {
    let store_dir = parse_store_dir_from_modules_yaml(&read_modules_yaml_at(profile_dir)?)?;
    Some(strip_store_version(&store_dir))
}

/// 去掉 store 目录末尾的 pnpm 版本段（`...\store\v10` → `...\store`）。
///
/// pnpm 计算实际 store 时只在「传入路径已以自身 `STORE_VERSION` 结尾」时原样使用，
/// 否则追加自己的版本段（`getStorePath`）。下传带版本段的路径只在 pnpm 主版本与
/// 档案一致时才等价：主版本不一致时会拼出不存在的嵌套路径（`store\v10\v11`），
/// 与 `.modules.yaml` 的记录必然失配。去掉版本段后由 pnpm 自行补齐 —— 一致时结果
/// 完全相同，不一致时也落在同一份 store 的兄弟目录，不会多出一个位置。末尾不是
/// `v<数字>` 段（包含路径本身就是版本段名）时原样返回。
pub(super) fn strip_store_version(store_dir: &str) -> String {
    let trimmed = store_dir.trim_end_matches(['\\', '/']);
    let last = trimmed.rsplit(['\\', '/']).next().unwrap_or_default();
    let keep = trimmed.len() - last.len();
    let digits = last.strip_prefix('v').unwrap_or_default();
    if keep == 0 || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return store_dir.to_string();
    }
    trimmed[..keep].trim_end_matches(['\\', '/']).to_string()
}

/// 删除档案的 pnpm 安装元数据（`node_modules/.modules.yaml`），让 pnpm 以当前
/// 主版本重建安装树；返回是否真的删掉了文件。
///
/// pnpm 只在 `.modules.yaml` 存在时做兼容性校验（`checkCompatibility`：先
/// `layoutVersion`，再 `storeDir`、`virtualStoreDir`），而 `storeDir` 记的是解析后的
/// **完整**路径（含 `v10`/`v11` 版本段）。档案由 pnpm 10 安装、本机只剩 pnpm 11
/// 时，pnpm 11 解析出的 store 与记录必然不同，任何安装/升级都以
/// `ERR_PNPM_UNEXPECTED_STORE` 失败 —— 档案本身健康，用户看到的却只是「插件安装
/// 失败」。该文件是纯元数据，删掉后 pnpm 跳过校验、按当前 pnpm 的 store 布局重新
/// 链接（与 `service::migrate` 处理 `ERR_PNPM_UNEXPECTED_VIRTUAL_STORE` 的做法一致）。
pub(crate) fn reset_incompatible_modules_metadata(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) -> bool {
    let modules_yaml = profile_dir(app_handle, ctx.profile())
        .join("node_modules")
        .join(".modules.yaml");
    if !modules_yaml.is_file() {
        return false;
    }
    match std::fs::remove_file(&modules_yaml) {
        Ok(()) => {
            log::info!(
                "reset incompatible pnpm modules metadata: {}",
                modules_yaml.display()
            );
            true
        }
        Err(e) => {
            log::warn!("reset {} failed: {e}", modules_yaml.display());
            false
        }
    }
}

/// 读取档案的 `node_modules/.modules.yaml`；文件缺失（全新档案）返回 `None`。
pub(super) fn read_modules_yaml_at(profile_dir: &Path) -> Option<String> {
    std::fs::read_to_string(profile_dir.join("node_modules").join(".modules.yaml")).ok()
}

/// 从 `.modules.yaml` 文本解析 `storeDir`（纯函数，便于单测）。
///
/// pnpm 落盘该文件可能是 YAML 块结构，也可能是 **JSON 流结构**（pnpm 11 实测输出
/// `{ "storeDir": "..." }`）。旧实现按行前缀匹配裸 `storeDir:`，遇到 JSON 形态
/// 恒定返回 None，于是 `profile_store_major` 永远未知：store 主版本选版、
/// `reset_incompatible_modules_metadata` 与 `pnpm_config_store_dir` 下传全部静默
/// 失效（症状是 `ensure_pnpm` 打「for plugin install」而不是「matching profile
/// store」、`build_plugin_envs` 从不打 store 固定日志）。JSON 是 YAML 的子集，
/// 统一按 YAML 解析即可覆盖两种形态；转义也交给解析器，不再手工替换 `\\`。
pub(super) fn parse_store_dir_from_modules_yaml(content: &str) -> Option<String> {
    let value: serde_yaml::Value = serde_yaml::from_str(content).ok()?;
    let raw = value.get("storeDir")?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(raw.to_string())
}

/// 从 `.modules.yaml` 文本解析 store 主版本（纯函数，便于单测）。
pub(super) fn parse_store_major_from_modules_yaml(content: &str) -> Option<u32> {
    // storeDir 形如 `C:\Users\xx\AppData\Local\pnpm\store\v10`，取末段 `v10` 的数字
    let store_dir = parse_store_dir_from_modules_yaml(content)?;
    let major = store_dir.rsplit(['\\', '/']).next()?.strip_prefix('v')?;
    major.parse().ok()
}
