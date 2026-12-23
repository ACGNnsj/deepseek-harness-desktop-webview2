use crate::service::workflow::{
    status::{self, Status},
    utils,
};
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
        for profile in crate::service::workflow::instances::profiles() {
            let watch_profile = profile.clone();
            crate::service::workflow::instances::scope(profile, async {
                let port = crate::service::workflow::instances::port(&app_handle);
                let probe_running = crate::service::workflow::has_owned_process()
                    && utils::is_dsh_running(port).await;
                log::trace!("DSH status check: dsh_running={}", probe_running);
                // 探测 await 期间可能已被安装/停服流程改写状态：不沿用 await 前的
                // 快照，改用原子比较替换；Installing 归安装流程所有，绝不覆盖。
                if probe_running
                    && crate::service::workflow::has_owned_process()
                    && status::transition_if(
                        |current| *current != Status::Running && *current != Status::Installing,
                        Status::Running,
                    )
                {
                    status::emit_status(&app_handle);
                }
                if !crate::service::workflow::has_owned_process()
                    && status::transition_if(|current| *current == Status::Running, Status::Stopped)
                {
                    log::warn!(
                        "DSH status check: no owned process yet status Running; resetting to Stopped"
                    );
                    status::emit_status(&app_handle);
                }

                let watch_handle = app_handle.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    crate::service::workflow::instances::scope_sync(watch_profile, || {
                        crate::service::plugin::watch::check_and_emit(&watch_handle);
                    });
                })
                .await;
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
