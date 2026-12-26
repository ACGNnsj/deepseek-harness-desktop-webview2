use super::*;

/// 串行化内置插件核对/安装：auto_start（Rust 侧 start→launch）与前端 boot 流程
/// （新增的 boot 期 ensure 命令）可能并发触发，而安装会启动 `dsh plugin add`
/// 子进程——两个 pnpm 抢同一档案目录会互相打断。若另一路正在执行，这里等它
/// 完成后再核对（幂等：上次已装好则本轮全部 no-op）。
pub(super) const ENSURE_ABSOLUTE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
pub(super) const ENSURE_CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const ENSURE_OWNER_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const ENSURE_OWNER_DRAIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
/// 复用「刚刚成功过」的核对结论的时间窗（issue #766）。
///
/// 一次启动里两路调用的间隔是秒级，30s 足够覆盖；超过窗口一律重新核对，避免长
/// 时间缓存掩盖窗口外的磁盘变化（例如手工删掉某个内置插件的 node_modules）。
pub(super) const ENSURE_REUSE_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

/// 最近一次成功核对的输入指纹与完成时刻（issue #766）。
///
/// 一次启动里 `ensure` 会被调用两次：Rust 侧 auto_start（`workflow::start` →
/// `launch`）与前端 boot 的 `ensure_internal_plugins` 命令，两者间隔只有几百
/// 毫秒～几秒，输入（档案清单 + 核心版本 + 内置插件集合）完全一致，第二路必然
/// 整轮 no-op，却仍要重跑清单解析、失效链接清理、可写性预检与 loader 状态修复。
/// 记下成功结论后，第二路直接复用。
///
/// 只记成功：失败/取消绝不入缓存——两路中任何一路失败，另一路仍会完整重跑并把
/// 真实错误暴露给前端。指纹含档案清单内容，安装/卸载/去重都会让它自然失效。
#[derive(Clone)]
pub(super) struct EnsureReceipt {
    pub(super) fingerprint: u64,
    pub(super) completed_at: std::time::Instant,
}

#[derive(Clone)]
pub(super) struct EnsureFlight {
    pub(super) id: u64,
    pub(super) owner: ProcessOwner,
    pub(super) state: EnsureFlightState,
    pub(super) result: tokio::sync::watch::Receiver<Option<Result<(), String>>>,
    pub(super) cancel: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EnsureFlightState {
    Running,
    Cancelling,
    CleanupFailed(String),
}

pub(super) enum EnsureSubscription {
    Running(tokio::sync::watch::Receiver<Option<Result<(), String>>>),
    Cancelling(tokio::sync::watch::Receiver<Option<Result<(), String>>>),
    CleanupFailed(String),
}

#[derive(Default)]
pub(crate) struct EnsureCoordinator {
    pub(super) next_id: u64,
    pub(super) active: Option<EnsureFlight>,
    pub(super) receipt: Option<EnsureReceipt>,
}

impl EnsureCoordinator {
    /// 输入未变、且上次成功核对仍在窗口内：本次调用无需再做任何事。
    pub(super) fn reuse(&self, fingerprint: u64) -> bool {
        self.receipt.as_ref().is_some_and(|receipt| {
            receipt.fingerprint == fingerprint
                && receipt.completed_at.elapsed() <= ENSURE_REUSE_WINDOW
        })
    }

    pub(super) fn record(&mut self, fingerprint: u64) {
        self.receipt = Some(EnsureReceipt {
            fingerprint,
            completed_at: std::time::Instant::now(),
        });
    }

    pub(super) fn subscribe(&self) -> Option<EnsureSubscription> {
        self.active.as_ref().map(|flight| match &flight.state {
            EnsureFlightState::Running => EnsureSubscription::Running(flight.result.clone()),
            EnsureFlightState::Cancelling => EnsureSubscription::Cancelling(flight.result.clone()),
            EnsureFlightState::CleanupFailed(reason) => {
                EnsureSubscription::CleanupFailed(reason.clone())
            }
        })
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn start(
        &mut self,
    ) -> (
        u64,
        ProcessOwner,
        tokio::sync::watch::Sender<Option<Result<(), String>>>,
        tokio::sync::watch::Receiver<Option<Result<(), String>>>,
        tokio::sync::watch::Sender<bool>,
        tokio::sync::watch::Receiver<bool>,
    ) {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let owner = new_process_owner();
        let (result_tx, result_rx) = tokio::sync::watch::channel(None);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        self.active = Some(EnsureFlight {
            id,
            owner,
            state: EnsureFlightState::Running,
            result: result_rx.clone(),
            cancel: cancel_tx.clone(),
        });
        (id, owner, result_tx, result_rx, cancel_tx, cancel_rx)
    }

    pub(super) fn finish(&mut self, id: u64) {
        if self.active.as_ref().is_some_and(|flight| flight.id == id) {
            self.active = None;
        }
    }

    pub(super) fn begin_cancel(&mut self) -> Option<tokio::sync::watch::Receiver<Option<Result<(), String>>>> {
        let active = self.active.as_mut()?;
        if !matches!(&active.state, EnsureFlightState::CleanupFailed(_)) {
            active.state = EnsureFlightState::Cancelling;
            let _ = active.cancel.send(true);
        }
        Some(active.result.clone())
    }

    pub(super) fn mark_cleanup_failed(&mut self, id: u64, reason: String) {
        if let Some(active) = self.active.as_mut().filter(|flight| flight.id == id) {
            active.state = EnsureFlightState::CleanupFailed(reason);
        }
    }
}

pub(super) fn ensure_lock(
    services: &crate::app_services::PluginServices,
    profile: &str,
) -> std::sync::Arc<tokio::sync::Mutex<EnsureCoordinator>> {
    services
        .ensure_coordinators
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(profile.to_string())
        .or_default()
        .clone()
}


/// 核对输入指纹：档案路径 + loader 状态修复的全部输入 + 核心版本 + 内置插件的安装规格。
///
/// 只用于判断「这次调用与上次成功的那次是不是同一份输入」，因此取的都是廉价且必然
/// 随状态变化而变化的量。除了档案清单，还必须带上 `repair_loader_state` 会读写的另三个
/// 文件（档案根 `cordis.yml` 与两层 patch 层）：只盯 `package.json` 的话，patch 被改或
/// 根被写脏时指纹不变，复用就会连修复一起跳过，把脏状态留在档案里。内置插件按元组排序
/// 后整体喂入，避免清单条目顺序抖动造成假失效。
pub(super) fn ensure_fingerprint(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    internal: &[PreinstallPluginInfo],
) -> u64 {
    use std::hash::{Hash, Hasher};

    let profile = profile_dir(app_handle, ctx.profile());
    let dsh_home = config::get_dsh_data_path(app_handle);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    profile.to_string_lossy().as_ref().hash(&mut hasher);
    std::fs::read(profile.join("package.json"))
        .unwrap_or_default()
        .hash(&mut hasher);
    std::fs::read(profile.join("cordis.yml"))
        .unwrap_or_default()
        .hash(&mut hasher);
    for patch_path in super::super::patch_layer_paths(&profile, &dsh_home) {
        std::fs::read(patch_path)
            .unwrap_or_default()
            .hash(&mut hasher);
    }
    crate::service::core::active_version(app_handle).hash(&mut hasher);
    let mut specs: Vec<(&str, &str, &str)> = internal
        .iter()
        .map(|preset| {
            (
                preset.id.as_str(),
                preset.spec.as_str(),
                installed_name(preset),
            )
        })
        .collect();
    specs.sort_unstable();
    specs.hash(&mut hasher);
    hasher.finish()
}

pub(crate) async fn ensure(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
) -> Result<(), String> {
    let lock = ensure_lock(&ensure_services(&app_handle).plugin, ctx.profile());
    let presets = load_presets(app_handle);
    let core_version = crate::service::core::active_version(app_handle);
    let internal: Vec<_> = presets
        .into_iter()
        .filter(|p| p.internal && !p.unsupported_on(core_version.as_deref()))
        .collect();
    if crate::service::workflow::has_owned_process(ctx) {
        if config::manifest::read(app_handle).is_none() {
            return Err("INTERNAL_PLUGIN_RESTART_REQUIRED: 内置插件清单不可读；请恢复应用资源后通过正常启动重试。".into());
        }
        let refs: Vec<_> = internal.iter().collect();
        let profile = profile_dir(app_handle, ctx.profile());
        let managed_roots = managed_internal_roots(app_handle);
        let check = prepare_internal_plugins(
            &profile,
            &config::get_dsh_data_path(app_handle),
            &refs,
            &managed_roots,
            false,
            |entry: &str| {
                emit_phase(
                    ctx, app_handle,
                    "progress",
                    InternalPluginPhaseDetail::Checking,
                    0,
                    refs.len(),
                    Some(entry),
                );
            },
            |id| bundled_plugin_dir(app_handle, id),
        )?;
        return require_running_plugins_ready(&profile, &check);
    }
    // 同一次启动的两路调用：后到的一路输入未变、且前一路刚成功，直接复用结论，
    // 连下面的失效链接清理、可写性预检与 loader 状态修复一起跳过（issue #766）。
    let fingerprint = ensure_fingerprint(ctx, app_handle, &internal);
    let reused = if internal.is_empty() {
        false
    } else {
        lock.lock().await.reuse(fingerprint)
    };
    if reused {
        log::debug!(
            "Internal plugin check already succeeded for the current profile state, skipping"
        );
        return Ok(());
    }
    let outcome =
        receive_current_or_next_flight(|| subscribe_or_start(ctx, app_handle, &internal)).await;
    if outcome.is_ok() {
        // 记「完成后的」指纹：本轮自己写回的状态（去重/修复/安装）就是已被核对过的
        // 状态，后到的那一路按同一状态算指纹即可命中，不会白跑第二轮。
        lock.lock()
            .await
            .record(ensure_fingerprint(ctx, app_handle, &internal));
    }
    outcome
}

pub(super) async fn subscribe_or_start(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    internal: &[PreinstallPluginInfo],
) -> EnsureSubscription {
    let lock = ensure_lock(&ensure_services(&app_handle).plugin, ctx.profile());
    let mut coordinator = lock.lock().await;
    match coordinator.subscribe() {
        Some(subscription) => subscription,
        None => {
            let (id, owner, result_tx, result_rx, cancel_tx, cancel_rx) = coordinator.start();
            let app_handle = app_handle.clone();
            let internal = internal.to_vec();
            let lock = lock.clone();
            let ctx = ctx.clone();
            tauri::async_runtime::spawn(async move {
                let mut outcome =
                    run_ensure_operation(&ctx, &app_handle, &internal, owner, cancel_tx, cancel_rx)
                        .await;
                    // 强杀返回不等于持有句柄的 wait 已完成；必须等精确 owner 的 PID
                    // 守卫随 wait 退出，才能发布结果并允许 Retry 创建下一次 flight。

                    if !wait_for_owner_release(&ensure_services(&app_handle).plugin, owner,
                        ENSURE_OWNER_DRAIN_TIMEOUT).await {
                        let reason = format!(
                            "INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT: plugin process owner {owner:?} remained active for {} seconds",
                            ENSURE_OWNER_DRAIN_TIMEOUT.as_secs()
                        );
                        log::error!("{reason}");
                        outcome = Err(reason.clone());
                        let _ = result_tx.send(Some(outcome));
                        lock.lock().await.mark_cleanup_failed(id, reason);
                        // 保留 cleanup-failed flight 与唯一 owner；进程锁仍由 wait 线程持有。
                        // 若系统最终完成 reap，再释放 flight 允许后续 Retry。
                        while super::super::process::active_plugin_pid(&ensure_services(&
                            app_handle).plugin, owner).is_some() {
                            tokio::time::sleep(ENSURE_OWNER_DRAIN_INTERVAL).await;
                        }
                        lock.lock().await.finish(id);
                        return;
                    }
                    lock.lock().await.finish(id);
                    let _ = result_tx.send(Some(outcome));
            });
            EnsureSubscription::Running(result_rx)
        }
    }
}

pub(super) async fn receive_current_or_next_flight<F, Fut>(mut acquire: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = EnsureSubscription>,
{
    loop {
        let subscription = acquire().await;
        match subscription {
            EnsureSubscription::Running(mut result) => {
                return receive_flight_result(&mut result).await?;
            }
            EnsureSubscription::Cancelling(mut result) => {
                // Retry 不继承已取消 flight 的结果；等它完成清理并从 coordinator
                // 移除后回到循环，创建且只创建一个全新的 flight。
                let _ = receive_flight_result(&mut result).await?;
            }
            EnsureSubscription::CleanupFailed(reason) => return Err(reason),
        }
    }
}

pub(super) async fn wait_for_owner_release(
    services: &PluginServices,
    owner: super::super::process::ProcessOwner,
    timeout: std::time::Duration,
) -> bool {
    wait_for_release_with(
        || super::super::process::active_plugin_pid(services, owner).is_some(),
        timeout,
        ENSURE_OWNER_DRAIN_INTERVAL,
    )
    .await
}

pub(super) async fn wait_for_release_with<F>(
    mut is_active: F,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> bool
where
    F: FnMut() -> bool,
{
    let started = tokio::time::Instant::now();
    loop {
        if !is_active() {
            return true;
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return false;
        }
        tokio::time::sleep(interval.min(timeout - elapsed)).await;
    }
}

pub(super) async fn receive_flight_result(
    result: &mut tokio::sync::watch::Receiver<Option<Result<(), String>>>,
) -> Result<Result<(), String>, String> {
    loop {
        if let Some(outcome) = result.borrow().clone() {
            return Ok(outcome);
        }
        result.changed().await.map_err(|_| {
            "INTERNAL_PLUGIN_ENSURE_DROPPED: install task ended without result".to_string()
        })?;
    }
}

/// 取消共享的内置插件安装并等待拥有者完成清理，确保 Retry 不会叠加新进程。
pub(crate) async fn cancel(app_handle: &AppHandle, ctx: &ProfileCtx) -> Result<(), String> {
    let mut result = {
        let lock = ensure_lock(&ensure_services(&app_handle).plugin, ctx.profile());
        let mut coordinator = lock.lock().await;
        let Some(active) = &coordinator.active else {
            return Ok(());
        };
        log::info!(
            "cancelling internal plugin ensure flight owned by {:?}",
            active.owner
        );
        coordinator
            .begin_cancel()
            .expect("active flight must remain present while coordinator lock is held")
    };
    match receive_flight_result(&mut result).await? {
        Err(reason) if reason.starts_with("INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT:") => Err(reason),
        _ => Ok(()),
    }
}

pub(super) async fn run_ensure_operation(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    internal: &[PreinstallPluginInfo],
    owner: ProcessOwner,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let total = internal.len();
    emit_phase(
        ctx, app_handle,
        "loading",
        InternalPluginPhaseDetail::Waiting,
        0,
        total,
        None,
    );
    let refs: Vec<_> = internal.iter().collect();
    let operation = ensure_inner(ctx, app_handle, &refs, cancel.clone(), owner);
    wait_for_ensure_operation(
        &ensure_services(&app_handle).plugin,
        operation,
        total,
        owner,
        cancel_tx,
        cancel,
        |phase, detail, completed| {
            emit_phase(ctx, app_handle, phase, detail, completed, total, None)
        },
    )
    .await
}

pub(super) async fn wait_for_ensure_operation(
    services: &PluginServices,
    operation: impl Future<Output = Result<(), String>>,
    total: usize,
    owner: ProcessOwner,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    mut emit: impl FnMut(&'static str, InternalPluginPhaseDetail, usize),
) -> Result<(), String> {
    tokio::pin!(operation);
    let deadline = tokio::time::sleep(ENSURE_ABSOLUTE_TIMEOUT);
    tokio::pin!(deadline);
    let period = std::time::Duration::from_secs(5);
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            outcome = &mut operation => {
                if outcome.as_ref().is_err_and(|reason| reason.starts_with("INTERNAL_PLUGIN_INSTALL_CANCELLED:")) {
                    emit("done", InternalPluginPhaseDetail::Cancelled, 0);
                } else {
                    emit("done", InternalPluginPhaseDetail::Done, total);
                }
                return outcome;
            }
            _ = &mut deadline => {
                let reason = "INTERNAL_PLUGIN_INSTALL_TIMEOUT: plugin install exceeded 600 seconds";
                log::error!("{reason}");
                let _ = cancel_tx.send(true);
                terminate_owned_install(services, owner).await;
                if tokio::time::timeout(ENSURE_CLEANUP_TIMEOUT, &mut operation).await.is_err() {
                    log::error!("INTERNAL_PLUGIN_CLEANUP_TIMEOUT: plugin process did not exit after forced termination");
                }
                emit("done", InternalPluginPhaseDetail::Timeout, 0);
                return Err(reason.to_string());
            }
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    let reason = "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled";
                    log::warn!("{reason}");
                    terminate_owned_install(services, owner).await;
                    if tokio::time::timeout(ENSURE_CLEANUP_TIMEOUT, &mut operation).await.is_err() {
                        log::error!("INTERNAL_PLUGIN_CLEANUP_TIMEOUT: plugin process did not exit after forced termination");
                    }
                    emit("done", InternalPluginPhaseDetail::Cancelled, 0);
                    return Err(reason.to_string());
                }
            }
            _ = heartbeat.tick() => {
                emit("progress", InternalPluginPhaseDetail::Heartbeat, 0);
            }
        }
    }
}
