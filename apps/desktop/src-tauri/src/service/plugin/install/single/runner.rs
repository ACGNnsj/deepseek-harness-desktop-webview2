use super::*;

/// `dsh plugin` 把 `--profile` 之后的参数**原样**转发给 pnpm（`dsh plugin --profile
/// <name> <pnpm-args...>`），所以动作动词只能出现一次：`sub_args` 里再带一次动词，
/// pnpm 收到的就是 `pnpm remove remove <id>`（issue #715 日志中的 `pnpm remove
/// remove dshmarket`）——`remove` 会去找一个名为 `remove` 的依赖，卸载/升级因此
/// 不生效甚至失败。
///
/// 版本豁免授权（`allow-version`，见 [`super::allow_version_exemptions`]）同样走
/// 这个形状：dsh 在转发给 pnpm 之前先拦下该动词，`--profile` 的拼装完全一致。
pub(in crate::service::plugin::install) fn single_plugin_args(
    profile: &str,
    action: &str,
    sub_args: &[String],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("plugin"),
        OsString::from("--profile"),
        OsString::from(profile),
        OsString::from(action),
    ];
    args.extend(sub_args.iter().map(OsString::from));
    args
}

/// 批量执行插件的升级/卸载：准备环境 → 停止服务 → 运行**一次** `dsh plugin`
/// （`dsh plugin` 把动词之后的参数原样转发 pnpm，一次调用即可处理多个依赖）→
/// 失败逐项记录错误、成功逐项清除错误。
pub(super) async fn run_plugin_command(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
    action: &str,
    sub_args: &[String],
) -> Result<(), String> {
    if ids.is_empty() {
        return Err("PLUGIN_EMPTY_ID: plugin id is empty".to_string());
    }
    let window = crate::service::workflow::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;

    cli::ensure_shims(app_handle)?;

    let node = crate::service::workflow::node_executable(app_handle)?;
    let dsh_bin = core::active_dsh_binary(app_handle);
    if !node.exists() {
        return Err("NODE_NOT_FOUND: Node.js runtime missing".to_string());
    }
    if !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs, &dsh_bin) {
        return Err("HARNESS_NOT_FOUND: dsh CLI missing".to_string());
    }

    let owner = new_process_owner();
    let prefer_bundled_pnpm = ensure_pnpm(ctx, app_handle, &window, owner).await?;
    // `.npmrc` 可能在服务启动后被删除；升级/卸载同样可能触发 pnpm 非交互清理。
    super::super::ensure_profile_npmrc(ctx, app_handle)?;
    // 与批量安装保持一致：旧档案也必须具备精确的 release-age 例外，
    // 否则升级/卸载触发 pnpm lockfile 校验时同样会被 issue #222 的问题阻断。
    super::super::ensure_profile_pnpm_policy(app_handle, ctx.profile())?;
    // 升级前自动快照当前版本（覆盖式），失败仅告警不阻断升级
    // （issue #303：自动快照失败不阻塞主流程；还原入口在插件面板）。
    // 与批量安装一致，这里**不再**停掉运行中的服务：插件包只会被随后的 pnpm 改写，
    // 先停服对快照一致性没有帮助，反而让用户在升级中途失去服务。
    if action == "update" {
        for id in ids {
            crate::service::plugin::snapshot::create_best_effort(ctx, app_handle, id);
        }
    }

    let envs = build_plugin_envs(ctx, app_handle, prefer_bundled_pnpm, true)?;

    let profile = ctx.profile().to_owned();
    let profile_path = crate::service::profile::profile_dir_of(app_handle, &profile);
    let mut args = super::super::plugin_cli_prefix(app_handle, &dsh_bin, &node)?;
    args.push(dsh_bin.as_os_str().to_os_string());
    args.extend(single_plugin_args(&profile, action, sub_args));

    let cwd = crate::service::core::active_core_dir(app_handle);
    log::info!("Running dsh plugin {action} for {ids:?}");
    let (exit_code, output, last_attempt) = run_plugin_with_allow_build_retry(
        ctx, app_handle, &node, &args, &cwd, &envs, &window, action, None, owner,
    )
    .await?;

    let (exit_code, output, last_attempt) =
        if exit_code != 0 && super::super::heal_locked_release_age(&profile_path, &last_attempt) {
            run_plugin_with_allow_build_retry(
                ctx, app_handle, &node, &args, &cwd, &envs, &window, action, None, owner,
            )
            .await?
        } else {
            (exit_code, output, last_attempt)
        };

    if exit_code != 0 {
        log::error!("dsh plugin {action} failed for {ids:?} with exit code {exit_code}");
        // 版本兼容性拒绝：dsh 在 pnpm 之前核对插件声明的 DSH peer 依赖，未授权精确版本
        // 即拒绝（不下载、不构建），升级同样会撞上（新版本声明了更高的核心 peer 依赖）。
        // 与批量安装路径一致地解析成精确三元组，交前端「授权后重跑」；不记插件错误——
        // 插件没坏，只是待用户授权。
        let incompatible = incompatible_versions(&last_attempt);
        if !incompatible.is_empty() {
            log::warn!(
                "dsh refused the {action} for incompatible plugin versions: {incompatible:?}"
            );
            return Err(format!(
                "{INCOMPATIBLE_PREFIX} {}",
                serde_json::to_string(&incompatible).unwrap_or_default()
            ));
        }
        // 真实的发布时长策略违规优先识别：档案已声明/装了太新的版本，pnpm 的 lockfile
        // 校验不放行，于是升级/卸载/安装都会在这里失败。不是插件故障、也不是网络问题
        // （发布时间都拿到了），重试无用——解析成精确 `包名@版本` 交给前端由用户授权，
        // 写进档案的 `minimumReleaseAgeExclude` 后再重跑。
        let policy_blocked = policy_blocked_versions(&last_attempt);
        if !policy_blocked.is_empty() {
            log::warn!(
                "pnpm release-age policy rejected {} profile entries during {action}: {policy_blocked:?}",
                policy_blocked.len()
            );
            return Err(format!(
                "PLUGIN_POLICY_BLOCKED: {}",
                serde_json::to_string(&policy_blocked).unwrap_or_default()
            ));
        }
        // lockfile 供应链校验因 registry 元数据拉取失败而误判违规时，对用户而言就是
        // 网络问题：给「检查网络后重试」而不是一条看不懂的供应链违规。分类只看最后
        // 一次尝试的输出——历次拼接会让早先一次的网络字样给真·违规「背书」；拼接串
        // 仍用于用户可见的诊断文本。
        let hint = git_transport_hint(&last_attempt);
        let network_error = network_error_hint(&last_attempt).is_some()
            || policy_verification_network_failure(&last_attempt)
            || (exit_code == 3 && last_attempt.trim().is_empty());
        let store_hint = store_mismatch_hint(&last_attempt);
        let message = if network_error {
            "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry."
                .to_string()
        } else if let Some(store_hint) = store_hint.as_deref() {
            store_hint.to_string()
        } else {
            pick_error_message(&output, hint)
        };
        for id in ids {
            if let Err(e) = errors::record(app_handle, id, action, &message) {
                log::warn!("failed to record plugin error for {id}: {e}");
            }
        }
        if network_error {
            return Err("NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry.".to_string());
        }
        // 与批量安装一致：把 pnpm 因 store 布局不匹配给出的两条路径补进错误里
        if let Some(store_hint) = store_hint {
            log::warn!("pnpm store incompatibility detected during plugin {action}: {store_hint}");
            return Err(format!(
                "PLUGIN_{}_FAILED: dsh plugin exited with code {exit_code} ({store_hint})",
                action.to_uppercase()
            ));
        }
        return Err(format!(
            "PLUGIN_{}_FAILED: dsh plugin exited with code {exit_code}",
            action.to_uppercase()
        ));
    }

    // 成功：逐项清除历史错误；卸载 win-terminal-inspector 时顺带清理 patch 挂载
    for id in ids {
        if let Err(e) = errors::clear(app_handle, id) {
            log::warn!("failed to clear plugin error for {id}: {e}");
        }
    }
    if action == "remove"
        && ids.iter().any(|id| id == "dsh-win-terminal-inspector")
        && let Err(e) = workflow::win_inspector::apply(ctx, app_handle)
    {
        log::warn!("win inspector patch prune failed after remove: {e}");
    }
    log::info!("dsh plugin {action} succeeded for {ids:?}");
    Ok(())
}

/// 升级后逐项核验：确认升级真的落地，并补构建缺失的声明入口。
///
/// 假成功核验：pnpm 以 0 退出、但该依赖的解析结果与升级前完全一致，说明这次
/// 升级没有落地。两种已知成因都属于「按当前策略不该动」，而不是插件损坏：
/// 1. 档案 spec 把版本钉死（`catalog:` 条目 / git 提交 / `link:` 本地目录），
///    `--latest` 也越不过声明范围——这一种由 [`update_many`] 在授权后用显式安装兜底
///    （见 [`force_upgrade_spec`]），只有兜底也推不动时才把「没升级」报给用户；
/// 2. pnpm 的 release-age 策略：新版本发布不足 `minimumReleaseAge`（pnpm 11
///    默认 1440 分钟 = 24 小时）时解析会回落到仍达标的最新版本，命令照旧以 0
///    退出且**不打印任何说明**——实测 bundled pnpm 11.7.0 在 `^2.10.15` 上
///    `update --latest` 静默停在 2.10.15。用户授权该精确版本后，档案豁免让
///    解析与 lockfile 校验放行该版本。因此这条消息不能只归因于 catalog 钉死。
///    必须如实报「没升级」——报成功会让用户以为已在新版本上（与 [`remove_many`] 的
///    「卸载后核验」同理）；但**不**记进插件错误：插件没坏，记了会让列表挂上
///    「可能已损坏或与当前环境不兼容」的误导标记（安装/升级真失败各有记录点）。
///
/// 入口核验与安装一致：git 托管插件升级后同样可能停在「prepare 未构建 → 声明
/// 入口缺失」坏态，若不拦截，下一次启动即崩溃（见 [`ensure_plugin_entry_built`]）。
/// 包名先解析（预设 package 覆盖 / 清单依赖 basename），解析不到时跳过核验
/// （警告即可，不误杀成功更新）。
///
/// 「版本已达目标」只跳过 [`update_verify_step`] 的指纹判定，**不**跳过入口核验：
/// 版本正确而声明入口缺失同样是坏态（见该函数说明）。
pub(super) async fn verify_update_landed(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
    before: Option<&str>,
    expected: Option<&str>,
) -> Result<(), String> {
    let profile = profile_dir(app_handle, ctx.profile());
    match update_verify_step(&profile, id, before, expected, || {
        known_latest(ctx, app_handle, id)
    }) {
        UpdateVerifyStep::Hold { detail, latest } => {
            // 只有「新版本太新」这一种成因有出路（授权那个精确版本即可过闸），因此把
            // 目标版本与「是否已在豁免清单里」一并带出去：已经授权过还是不动，说明成因
            // 是档案把来源钉死，界面就别再给按钮——否则用户只会反复点一个没用的动作。
            let retryable = latest.as_deref().is_some_and(|latest| {
                !profile_release_age_excluded(app_handle, &format!("{id}@{latest}"), ctx.profile())
            });
            log::warn!(
                "dsh plugin update made no change for {id}, still at {detail}, newest {latest:?}, actionable {retryable}"
            );
            return Err(format!(
                "{UPDATE_HOLD_PREFIX} {}",
                serde_json::json!({
                    "name": id,
                    "version": detail,
                    "latest": latest,
                    "retryable": retryable,
                })
            ));
        }
        UpdateVerifyStep::Entry => {}
    }
    let Some(name) = installed_package_name(ctx, app_handle, id) else {
        log::warn!("plugin {id} not resolvable to a package name, skipping entry verify");
        return Ok(());
    };
    let window = crate::service::workflow::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;
    let envs = build_plugin_envs(
        ctx, app_handle, harness_prefer_bundled_pnpm(ctx, app_handle).await?, true,
    )?;
    let pkg_dir = profile_dir(app_handle, ctx.profile()).join("node_modules").join(name);
    if let Err(e) = ensure_plugin_entry_built(ctx, app_handle, id, &pkg_dir, &envs, &window).await {
        if let Err(err) = errors::record(app_handle, id, "update", &e) {
            log::warn!("failed to record plugin error for {id}: {err}");
        }
        return Err(e);
    }
    Ok(())
}

/// 升级核验的第一步：这次升级该按「没落地」上报，还是继续核验声明入口。
///
/// 版本已经是用户请求的那个目标时**只**跳过指纹判定：pnpm 没有东西可改，指纹自然不变，
/// 但请求的状态已经达成——显式安装之后这一条必须算成功，否则「装上了」会被报成
/// 「没有变化」。入口核验**不能**跟着跳过：版本对而声明入口缺失（prepare 未构建、产物被
/// 删掉）同样是坏态，而 [`run_plugin_command`] 的成功分支会清掉历史插件错误，漏掉这一步
/// 就等于把坏态报成成功，下一次启动才崩（见 [`ensure_plugin_entry_built`]）。
///
/// 探测缓存以闭包传入：失败载荷里的 `latest` 需要它兜底，而读取要 `AppHandle`，
/// 这一步本身只需要一个档案目录——这样整条判定都能脱离 Tauri 单测。
pub(super) fn update_verify_step(
    profile: &Path,
    id: &str,
    before: Option<&str>,
    expected: Option<&str>,
    known_latest: impl Fn() -> Option<String>,
) -> UpdateVerifyStep {
    let reached = expected.is_some_and(|expected| {
        installed_package_version(profile, id).as_deref() == Some(expected)
    });
    if !reached
        && let Some(before) = before
        && dependency_fingerprint(profile, id).as_deref() == Some(before)
    {
        let detail = installed_package_version(profile, id).unwrap_or_else(|| before.to_string());
        // 目标版本优先用本次请求带来的版本（面板显示的那个），探测缓存只在没有时
        // 兜底：缓存没命中会让 `latest` 为空，用户点升级就只剩一句「没有变化」。
        let latest = expected
            .filter(|expected| *expected != detail && is_registry_version(expected))
            .map(str::to_string)
            .or_else(|| {
                known_latest().filter(|latest| latest != &detail && is_registry_version(latest))
            });
        log::warn!(
            "dsh plugin update made no change for {id}, still at {detail}, newest {latest:?}"
        );
        return UpdateVerifyStep::Hold { detail, latest };
    }
    UpdateVerifyStep::Entry
}

/// [`update_verify_step`] 的判定结果。
pub(super) enum UpdateVerifyStep {
    /// 指纹没动、请求的目标版本也没达成：这次升级没落地，按 [`UPDATE_HOLD_PREFIX`]
    /// 载荷上报（`retryable` 由调用方按豁免清单补判）。
    Hold {
        /// 当前实际版本（lock 读不出时回落到升级前的指纹版本）。
        detail: String,
        /// 可授权的目标版本（非 registry 形状时为 `None`）。
        latest: Option<String>,
    },
    /// 请求的目标版本已达成，或指纹确实变了：继续核验声明入口。
    Entry,
}

