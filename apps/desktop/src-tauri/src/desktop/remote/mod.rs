mod capability;
mod rpc;
#[cfg(test)]
mod tests;

use crate::app_services::ensure_services;
use crate::bridge::error::IpcError;
use crate::AppHandle;
use serde_json::Value;
use tauri::Manager;

pub(crate) fn validate_machine_id(machine_id: &str) -> Result<(), String> {
    if machine_id.trim().is_empty() {
        return Err("REMOTE_WINDOW_FAILED: machineId must not be empty".into());
    }
    Ok(())
}

/// 代理桌面窗口发往本机远程插件的白名单 HTTP 请求，并附带当前 profile 的鉴权 Cookie。
pub async fn call(
    window: &crate::Window,
    app_handle: &AppHandle,
    method: &str,
    payload: Option<Value>,
) -> Result<Value, IpcError> {
    let (method, path) = rpc::remote_method(method)?;
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(app_handle, window.label());
    let port = ctx.port(app_handle);
    let host = crate::service::workflow::auth::authenticated_host(&ctx, port).await?;
    rpc::remote_request_authenticated(port, method, path, payload, Some(host.cookie_header()))
        .await
        .map_err(IpcError::from_legacy)
}

/// 在单窗口导航票据闸门内切换远端隧道文档与本机 Harness 文档，并按目标 origin 注入最小权限 capability。
pub async fn navigate_harness(
    app: AppHandle,
    webview: crate::Webview,
    machine_id: Option<String>,
    seq: Option<u64>,
) -> Result<(), IpcError> {
    crate::desktop::window::require_shell(&webview)?;
    let label = webview.window().label().to_owned();
    let registry = crate::desktop::window_session::ensure_registry(&app);
    let Some(ticket) = registry.register_remote_navigation(&label, seq) else {
        return Ok(());
    };
    let _gate = ticket.gate.lock().await;
    if !registry.is_current_remote_navigation(&label, &ticket) {
        return Ok(());
    }
    if let Some(machine_id) = machine_id {
        let machines = call(
            &webview.window(),
            &app,
            "GET /api/tauri/remote/machines",
            None,
        )
        .await;
        // 等待期间用户可能已切走或窗口已重建：旧请求不再写远端壳层状态，也不导航到旧隧道。
        if !registry.is_current_remote_navigation(&label, &ticket) {
            return Ok(());
        }
        let machines = machines?;
        let url = rpc::machine_tunnel_url(&machines, &machine_id)?;
        let origin = url.origin().ascii_serialization();
        let capability = capability::build_remote_shell_capability(&label, webview.label(), &url)?;
        app.add_capability(capability.to_string())
            .map_err(|error| error.to_string())?;
        if !crate::desktop::window::set_remote_shell_if_current(
            &app,
            &label,
            ticket.session_id,
            Some(crate::desktop::window::RemoteShellState {
                machine_id,
                trusted_origin: origin,
            }),
        ) {
            return Ok(());
        }
        webview
            .navigate(url)
            .map_err(|error| IpcError::from(error.to_string()))
    } else {
        // 已在本机且本条已是该窗口最新票据：过闸时更早的在途请求都已结束或被 is_current
        // 拦下，重 host 只会无谓刷新页面，直接跳过；若某条远端导航先持闸完成，它会先
        // 写入 Some，这里仍会正常切回本机。是否已在本机由后端在闸门内判定，避免前端
        // 预查 remote_shell_state 时在途导航尚未落状态而漏掉回切。
        if crate::desktop::window::remote_shell_state(&app, &label).is_none() {
            return Ok(());
        }
        let ctx = crate::service::workflow::instances::ProfileCtx::for_window(&app, &label);
        let port = ctx.port(&app);
        let url = crate::config::get_dsh_service_url(port);
        if webview
            .label()
            .starts_with(capability::REMOTE_WINDOW_LABEL_PREFIX)
        {
            if let Ok(parsed) = tauri::Url::parse(&url) {
                let capability =
                    capability::build_local_shell_capability(&label, webview.label(), &parsed)?;
                app.add_capability(capability.to_string())
                    .map_err(|error| error.to_string())?;
            }
        }
        // 认证等待期间若已有更新导航登记，旧请求不导航、也不清掉新请求写入的远端状态。
        let still_current = || registry.is_current_remote_navigation(&label, &ticket);
        let navigated = crate::desktop::window::host_harness_document_unless(
            &app,
            webview,
            url,
            still_current,
            Some(ticket.session_id),
        )
        .await?;
        if !navigated {
            return Ok(());
        }
        // 页面已落到本机：认证期间即使登记了更新的请求，只要仍是同一窗口实例（session_id 未变），
        // 新请求还在闸门后排队、尚未写状态，这里必须清掉远端壳层状态并推送本机状态；
        // 否则新请求后续查隧道失败时，文档在本机而状态仍指向旧远端。窗口销毁或同 label
        // 重建会换掉 session_id，旧请求不碰新实例的状态。
        if registry.is_current(&label, ticket.session_id) {
            crate::desktop::window::set_remote_shell_if_current(
                &app,
                &label,
                ticket.session_id,
                None,
            );
        }
        Ok(())
    }
}

/// 打开（已开则聚焦）当前档案的远端窗口，创建失败时回滚窗口与 profile 的绑定。
pub async fn open_window(
    window: crate::Window,
    app_handle: AppHandle,
    machine_id: String,
) -> Result<(), IpcError> {
    validate_machine_id(&machine_id)?;
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let label = capability::profile_window_label(&profile, &machine_id);
    if let Some(existing) = app_handle.get_window(&label) {
        let _ = existing.set_focus();
        return Ok(());
    }
    let services = ensure_services(&app_handle);
    let _transition =
        crate::service::workflow::acquire_core_transition(&services.workflow).await?;
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let label = capability::profile_window_label(&profile, &machine_id);
    // 已有窗口：聚焦即可（再次「打开」同一机器的语义）。
    if let Some(existing) = app_handle.get_window(&label) {
        let _ = existing.set_focus();
        return Ok(());
    }
    let title = format!("DSH Remote · {machine_id}");
    crate::service::workflow::instances::bind_window(&label, &profile);
    let mut route = tauri::Url::parse("http://localhost/").expect("static URL");
    route
        .query_pairs_mut()
        .append_pair("remoteMachineId", &machine_id);
    let path = format!("index.html#{}", route.query().unwrap_or_default());
    crate::desktop::builder::build_shell_window(
        &app_handle,
        label.clone(),
        &title,
        path.into(),
        None,
    )
    .map(|_| ())
    .inspect_err(|_| {
        crate::service::workflow::instances::release_window(&label);
    })
    .map_err(|err| IpcError::from(format!("REMOTE_WINDOW_FAILED: {err}")))
}
