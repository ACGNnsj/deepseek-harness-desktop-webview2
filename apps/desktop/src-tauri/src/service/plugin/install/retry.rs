use tauri_specta::Event as _;
use super::single::single_plugin_args;
use super::*;

pub(super) fn capped_backoff(retry: usize, base_secs: u64, cap_secs: u64) -> std::time::Duration {
    std::time::Duration::from_secs(
        base_secs
            .checked_shl(retry.saturating_sub(1) as u32)
            .unwrap_or(cap_secs)
            .min(cap_secs),
    )
}

pub(super) fn transient_fs_retry_delay(retry: usize) -> std::time::Duration {
    capped_backoff(retry, TRANSIENT_FS_RETRY_DELAY.as_secs(), 64)
}

/// lockfile supply-chain 校验因 registry 元数据拉不到而误判违规时的重试上限
/// （见 [`policy_verification_network_failure`]）。实测 registry 短暂不可用能让
/// 「已发布三周的 entry」连续失败数分钟：pnpm 自己重试两轮后放弃，这里再按退避
/// 把窗口拉到约一分钟以覆盖这类抖动；不设更大上限是因为每次重试都要重跑整条
/// `dsh plugin add`。
pub(super) const POLICY_VERIFICATION_RETRIES: usize = 4;

/// 该重试的首次延迟；后续延迟按指数增长，最多 30 秒。
pub(super) const POLICY_VERIFICATION_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) fn policy_verification_retry_delay(retry: usize) -> std::time::Duration {
    capped_backoff(retry, POLICY_VERIFICATION_RETRY_DELAY.as_secs(), 30)
}

/// 授予被核心拒绝的插件精确版本豁免：逐条执行 `dsh plugin --profile <档案>
/// allow-version <包名@版本> --dsh-version <运行时> --accept-risk`，写 profile 的
/// `compatibility.json`（不改依赖、bundles 与 patch 层）。
///
/// 授权由用户在风险提示中逐项确认后触发，`--accept-risk` 是这条命令的强制前提；
/// 豁免只对**精确的包名@版本 + 运行时版本**生效，插件或 DSH 升级后都不继承，
/// 因此授权后必须重跑安装由 dsh 自己复核，不能假定一定通过。
///
/// 不走 `ensure_pnpm`/停服：dsh 在 `allow-version` 分支里根本不进入 pnpm，
/// 也不碰 `node_modules`，无需 pnpm 就绪或重启服务。
pub async fn allow_version_exemptions(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    versions: &[IncompatibleVersion],
) -> Result<(), String> {
    if versions.is_empty() {
        return Err("PLUGIN_EXEMPTION_EMPTY: no plugin version exemption to grant".to_string());
    }
    let _operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    let window = crate::utils::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;
    let node = crate::service::workflow::node_executable(app_handle)?;
    let dsh_bin = core::active_dsh_binary(app_handle);
    if !node.exists() {
        return Err("NODE_NOT_FOUND: Node.js runtime missing".to_string());
    }
    if !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs, &dsh_bin) {
        return Err("HARNESS_NOT_FOUND: dsh CLI missing".to_string());
    }

    // 豁免分支不进 pnpm（见函数文档），这里不做 pnpm 就绪探测：探测失败不该
    // 让一条本不需要 pnpm 的授权落不了地。
    let envs = build_plugin_envs(ctx, app_handle, false, true)?;
    let cwd = crate::service::core::active_core_dir(app_handle);
    let profile = ctx.profile().to_owned();
    let owner = new_process_owner();
    let mut failures: Vec<String> = Vec::new();
    for entry in versions {
        let mut args = plugin_cli_prefix(app_handle, &dsh_bin, &node)?;
        args.push(dsh_bin.as_os_str().to_os_string());
        args.extend(single_plugin_args(
            &profile,
            "allow-version",
            &[
                format!("{}@{}", entry.name, entry.version),
                "--dsh-version".to_string(),
                entry.runtime_version.clone(),
                "--accept-risk".to_string(),
            ],
        ));
        log::info!(
            "Granting plugin version exemption {}@{} for DSH {}",
            entry.name,
            entry.version,
            entry.runtime_version
        );
        let (exit_code, output) =
            run_plugin_process(&node, &args, &cwd, &envs, &window, owner).await?;
        if exit_code != 0 {
            let detail = pick_error_message(&output, None);
            log::error!(
                "granting plugin version exemption {}@{} failed with exit code {exit_code}: {detail}",
                entry.name,
                entry.version
            );
            failures.push(format!(
                "{}@{}: dsh plugin exited with code {exit_code}{}",
                entry.name,
                entry.version,
                diagnostic_suffix(&detail)
            ));
        }
    }
    // 逐条执行而不是遇错即停：一个条目失败（版本漂移、compatibility.json 损坏）
    // 不该让用户已勾选的其它条目也不被授权；错误跨条目聚合后一次性返回。
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("PLUGIN_EXEMPTION_FAILED: {}", failures.join("; ")))
    }
}

pub async fn allow_policy_versions(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    versions: &[PolicyBlockedVersion],
    expected_profile: Option<&str>,
) -> Result<(), String> {
    let _operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    let entries: Vec<String> = versions
        .iter()
        .map(|entry| format!("{}@{}", entry.name, entry.version))
        .collect();
    allow_profile_release_age(ctx.profile(), app_handle, &entries, expected_profile)
}

/// 返回 `(exit_code, 历次尝试的输出拼接, 最后一次尝试的输出)`。
///
/// 两个字符串用途不同：诊断与用户文案要拼接（早期的 allowBuilds 提示也是线索），而
/// **失败分类只能看最后一次尝试**——拼接串里早先一次的网络字样会与最终一次的真实原因
/// 互相「佐证」，把失败归类错（如把真·供应链违规判成网络抖动，见
/// [`policy_verification_network_failure`]）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_plugin_with_allow_build_retry(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    node: &Path,
    args: &[OsString],
    cwd: &Path,
    envs: &HashMap<String, String>,
    window: &Window,
    action: &str,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
    owner: ProcessOwner,
) -> Result<(i32, String, String), String> {
    // 上一次被强杀的安装（取消 / 刷新 / 退出）会在 profile 里留下 dsh 的孤儿写锁，
    // 之后每次安装都要静默等到 deadline。dsh 侧不做恢复，这里按 PID 存活代劳。
    super::super::process::clear_orphan_plugin_writer_lock(
        &super::super::installed::profile_dir(app_handle, ctx.profile()),
    );
    let mut retries = 0usize;
    let mut all_output = String::new();
    let mut last_attempt;
    let exit_code = loop {
        if cancel.is_some_and(|signal| *signal.borrow()) {
            return Err("PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string());
        }
        let (code, captured) = run_plugin_process(node, args, cwd, envs, window, owner).await?;
        if cancel.is_some_and(|signal| *signal.borrow()) {
            return Err("PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string());
        }
        append_command_output(&mut all_output, &captured);
        let new_keys = parse_allowlist_keys(&captured);
        // 本次尝试要么即将 continue 重试、要么即将 break 收尾；两种情况都以后者为准，
        // 所以每次都记下它，最终留在 `last_attempt` 的就是决定退出码的那一次。
        last_attempt = captured;
        // 有可补充的 allowBuilds 键且未达上限 → 写入并重试（无论本次退出码是否为 0，
        // 见上方注释：pnpm 可能在阻断时仍以 0 退出）。
        if !new_keys.is_empty() && retries < MAX_ALLOW_LIST_RETRIES {
            retries += 1;
            add_allow_build_keys(ctx, app_handle, &new_keys)?;
            log::info!("pnpm allowBuilds updated with {new_keys:?}, retrying {action} ({retries})");
            let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!("[pnpm] 已放行插件构建（allowBuilds），重试{action}…"),
                }));
            continue;
        }
        // 到达重试上限仍解析到待放行键：pnpm 的 exit 0 在 allowBuilds 场景不可信，
        // 直接视为失败（即便退出码为 0），交由调用方走失败 / 产物核验分支。
        if !new_keys.is_empty() {
            log::error!(
                "dsh plugin {action}: allowBuilds retry limit reached ({retries}), keys {new_keys:?} unresolved"
            );
            break if code == 0 { 1 } else { code };
        }
        if code != 0 {
            log::error!(
                "dsh plugin {action} failed with exit code {code}; no allowBuilds entries to add"
            );
        }
        break code;
    };
    Ok((exit_code, all_output, last_attempt))
}

/// 以带瞬时文件系统错误重试的方式运行 `dsh plugin <action>`（`add` 专用路径）。
///
/// [`run_plugin_with_allow_build_retry`] 只处理 pnpm 的 allowBuilds 门禁重试；这里再包
/// 一层针对「reparse point 刚重建即被回读」的瞬时失败（issue #264）：Windows 下 pnpm
/// 重建内置插件链接后立即读回 `package.json`，libuv 会随机报 `UV_UNKNOWN`（退出码
/// -4094）、输出含 `[UNKNOWN] unknown error, open ...`。一次随机失败就放弃安装，会让
/// `link:` 依赖没有落盘，下次启动又判 `dep_ok=false` 再装 → 启动死循环。
///
/// 识别到瞬时失败后再跑一次完整命令（有界，见 [`TRANSIENT_FS_RETRIES`]），每次重试前
/// 短暂休眠等 reparse point 落定 / 杀软扫完；该失败是概率性的，重试即大概率越过。
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_plugin_install_with_transient_retry(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    node: &Path,
    args: &[OsString],
    cwd: &Path,
    envs: &HashMap<String, String>,
    window: &Window,
    action: &str,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
    owner: ProcessOwner,
) -> Result<(i32, String, String), String> {
    let mut attempt = 0usize;
    let mut policy_attempt = 0usize;
    loop {
        let (exit_code, output, last_attempt) = run_plugin_with_allow_build_retry(
            ctx, app_handle, node, args, cwd, envs, window, action, cancel, owner,
        )
        .await?;
        // 先判网络类：pnpm 把「元数据拉不到」渲染成供应链违规，重跑整条命令最有效。
        // 判定只看最后一次尝试的输出（原因见 run_plugin_with_allow_build_retry 的返回值说明）。
        if exit_code != 0
            && policy_attempt < POLICY_VERIFICATION_RETRIES
            && policy_verification_network_failure(&last_attempt)
        {
            policy_attempt += 1;
            let delay = policy_verification_retry_delay(policy_attempt);
            log::warn!(
                "dsh plugin {action} failed the lockfile supply-chain check because registry \
                 metadata could not be fetched; retrying ({policy_attempt}/{POLICY_VERIFICATION_RETRIES}) \
                 after {delay:?}"
            );
            let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!(
                        "[harness] registry 元数据拉取失败，依赖校验未通过，正在重试（{policy_attempt}/{POLICY_VERIFICATION_RETRIES}）…"
                    ),
                }));
            if sleep_or_cancelled(delay, cancel).await {
                return Err(
                    "PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string()
                );
            }
            continue;
        }
        if should_retry_transient_fs_failure(
            attempt,
            exit_code,
            &last_attempt,
            crate::service::workflow::redirection_trust_enforced(),
        ) {
            attempt += 1;
            let delay = transient_fs_retry_delay(attempt);
            log::warn!(
                "dsh plugin {action} hit a transient filesystem error (exit code {exit_code}); \
                 retrying ({attempt}/{TRANSIENT_FS_RETRIES}) after {delay:?}"
            );
            let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!(
                        "[harness] 插件安装遇到瞬时文件系统错误，正在重试（{attempt}/{TRANSIENT_FS_RETRIES}）…"
                    ),
                }));
            if sleep_or_cancelled(delay, cancel).await {
                return Err(
                    "PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string()
                );
            }
            continue;
        }
        if exit_code != 0
            && attempt < TRANSIENT_FS_RETRIES
            && is_transient_fs_install_failure(exit_code, &last_attempt)
        {
            log::warn!(
                "dsh plugin {action} hit a transient-looking filesystem error while \
                 RedirectionGuard(448) is enforced; not retrying because every retry would \
                 traverse the same untrusted mount point"
            );
        }
        return Ok((exit_code, output, last_attempt));
    }
}

/// 退避等待，且能被 `cancel` 立即打断（返回 true 表示等待期间被取消）。
///
/// 直接 `tokio::time::sleep` 会让取消最多等到退避结束（供应链校验 30s、瞬时文件系统
/// 64s）：用户点了取消，安装却还在转圈。每轮尝试前另有取消检查兜底，这里只负责不让
/// 退避本身成为最长的一段等待。
///
/// 只有值变成 `true` 才算取消：`watch` 的任何一次写入都会唤醒 `changed()`，包括写入
/// `false` 与发送端被 drop（`changed()` 返回 `Err`）——那些情况必须继续等满退避，否则
/// 一次无关的唤醒就能让重试提前发生，退避形同虚设。
pub(super) async fn sleep_or_cancelled(
    delay: std::time::Duration,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> bool {
    let Some(signal) = cancel else {
        tokio::time::sleep(delay).await;
        return false;
    };
    // 两个副本分工：`signal` 只用于等待变更（`changed` 需要 &mut），`probe` 只用于读值，
    // 免得 select 的处理分支里同时借可变与不可变。
    let mut signal = signal.clone();
    let probe = signal.clone();
    if *probe.borrow() {
        return true;
    }
    let timer = tokio::time::sleep(delay);
    tokio::pin!(timer);
    loop {
        tokio::select! {
            _ = &mut timer => return false,
            changed = signal.changed() => {
                if *probe.borrow() {
                    return true;
                }
                if changed.is_err() {
                    // 发送端已 drop：值不可能再变 true，跳出后等满退避如实返回。
                    break;
                }
            }
        }
    }
    timer.await;
    false
}

/// 判断 `dsh plugin` 失败是否为「刚重建的链接被立即回读」的瞬时文件系统错误。
///
/// 特征：退出码 `-4094`（libuv `UV_UNKNOWN`），或输出含 Node 对该错误的通用描述
/// `[UNKNOWN] unknown error`（fs.open 等对 reparse point 的读取）。非 Windows 命中
/// 同名错误也一并重试（幂等无害：重试上限有界，最坏只是多等一小段再如实失败）。
pub(super) fn is_transient_fs_install_failure(exit_code: i32, output: &str) -> bool {
    if exit_code == -4094 {
        return true;
    }
    let lower = output.to_ascii_lowercase();
    lower.contains("[unknown]") || lower.contains("unknown error")
}

/// RedirectionGuard 强制执行下，同一条链接无论重跑多少次都仍是 448，重试只会白等
/// 约两分钟；这类上下文交给启动编排的逃逸重拉处理。
pub(super) fn should_retry_transient_fs_failure(
    attempt: usize,
    exit_code: i32,
    output: &str,
    redirection_guard_enforced: bool,
) -> bool {
    exit_code != 0
        && !redirection_guard_enforced
        && attempt < TRANSIENT_FS_RETRIES
        && is_transient_fs_install_failure(exit_code, output)
}

/// 合并单次命令输出，并在相邻尝试之间补换行，保证后续错误解析不会粘连两段日志。
pub(in crate::service::plugin) fn append_command_output(all_output: &mut String, captured: &str) {
    if captured.is_empty() {
        return;
    }
    if !all_output.is_empty() && !all_output.ends_with('\n') {
        all_output.push('\n');
    }
    all_output.push_str(captured);
}
