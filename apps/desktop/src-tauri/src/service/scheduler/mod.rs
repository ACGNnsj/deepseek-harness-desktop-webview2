use crate::service::workflow::{status, utils};
use std::time::Duration;
use crate::AppHandle;
use tokio::time;

pub fn start(app_handle: &AppHandle) {
    log::info!("Starting dsh process monitor");
    let app_handle_clone = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        scheduler_permanent_loop(app_handle_clone).await;
    });
}

async fn scheduler_permanent_loop(app_handle: AppHandle) {
    // 兜底健康检查轮询：1s 偏激进（每轮 spawn 子进程探测、读文件指纹），
    // 降为 5s，应用内状态推送仍即时（event-driven），轮询仅兜底。
    let mut interval = time::interval(Duration::from_secs(5));

    loop {
        for ctx in crate::service::workflow::instances::all_contexts() {
            let port = ctx.port(&app_handle);
            let probe_running = crate::service::workflow::has_owned_process(&ctx)
                && utils::is_dsh_running(&ctx, port).await;
                log::trace!("DSH status check: dsh_running={}", probe_running);
            // 探测 await 期间可能已被安装/停服/认领流程改写状态与进程登记：不沿用
            // await 前的快照，改用「持 process 锁核对 + 状态 CAS」的原子转换；
            // Installing 归安装流程所有，绝不覆盖。
            if probe_running && crate::service::workflow::promote_running_if_owned(&ctx) {
                status::emit_status(&ctx, &app_handle);
            }
            if crate::service::workflow::stop_if_no_owned_process(&ctx) {
                log::warn!(
                    "DSH status check: no owned process yet status Running; resetting to Stopped"
                );
                status::emit_status(&ctx, &app_handle);
            }

            let watch_handle = app_handle.clone();
            let watch_profile = ctx.profile().to_owned();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                // plugin::watch 尚未迁 ctx（PR 3），临时边界 scope_sync。
                crate::service::workflow::instances::scope_sync(watch_profile, || {
                    crate::service::plugin::watch::check_and_emit(&watch_handle);
                });
            })
            .await;
        }
        let theme_handle = app_handle.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            crate::config::check_and_emit_theme(&theme_handle);
        })
        .await;
        interval.tick().await;
    }
}
