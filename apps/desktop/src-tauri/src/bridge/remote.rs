use crate::{AppHandle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tauri::{ Manager};

const REMOTE_CORE_READ_TIMEOUT_SECS: u64 = 60;

const REMOTE_ENDPOINTS: &[&str] = &[
    "GET /api/tauri/remote/machines",
    "POST /api/tauri/remote/machines",
    "DELETE /api/tauri/remote/machines",
    "POST /api/tauri/remote/machines/connect",
    "POST /api/tauri/remote/machines/disconnect",
    "GET /api/tauri/remote/machines/events",
    "POST /api/tauri/remote/machines/install",
    "POST /api/tauri/remote/machines/restart",
    "POST /api/tauri/remote/machines/test",
    "GET /api/tauri/remote/core/current",
    "GET /api/tauri/remote/core/instance",
    "GET /api/tauri/remote/core/profiles",
    "GET /api/tauri/remote/core/tasks/events",
    "GET /api/tauri/remote/core/versions",
    "POST /api/tauri/remote/core/install",
    "GET /api/tauri/remote/session/role",
    "GET /api/tauri/remote/settings",
    "POST /api/tauri/remote/settings",
    "POST /api/tauri/remote/sync/apply",
    "GET /api/tauri/remote/sync/preview",
    "GET /api/tauri/remote/access",
    "POST /api/tauri/remote/access",
    "POST /api/tauri/remote/access/tunnel",
    "DELETE /api/tauri/remote/access/tunnel",
];

fn remote_method(method: &str) -> Result<(reqwest::Method, &str), String> {
    if !REMOTE_ENDPOINTS.contains(&method) {
        return Err(format!("REMOTE_METHOD_INVALID: {method}"));
    }
    let (verb, path) = method
        .split_once(' ')
        .ok_or_else(|| format!("REMOTE_METHOD_INVALID: {method}"))?;
    let verb = verb
        .parse()
        .map_err(|_| format!("REMOTE_METHOD_INVALID: {method}"))?;
    Ok((verb, path))
}

fn remote_timeout(method: &reqwest::Method, path: &str) -> Duration {
    if method == reqwest::Method::GET
        && matches!(
            path,
            "/api/tauri/remote/core/current" | "/api/tauri/remote/core/versions"
            | "/api/tauri/remote/core/instance"
        )
    {
        Duration::from_secs(REMOTE_CORE_READ_TIMEOUT_SECS)
    } else if method == reqwest::Method::GET {
        Duration::from_secs(10)
    } else if path == "/api/tauri/remote/core/install" {
        // 下载在插件侧异步执行，这里只等受理，超时不该把已经开始的下载判成失败。
        Duration::from_secs(30)
    } else {
        Duration::from_secs(600)
    }
}

fn machine_tunnel_url(machines: &Value, machine_id: &str) -> Result<tauri::Url, String> {
    // 与机器列表同口径：ssh config 里发现的机器（discovered）同样可连接。issue #1488
    let machine = ["items", "discovered"]
        .into_iter()
        .filter_map(|list| machines.get(list).and_then(Value::as_array))
        .flatten()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(machine_id))
        .ok_or_else(|| "REMOTE_MACHINE_NOT_FOUND".to_string())?;
    if machine.get("state").and_then(Value::as_str) != Some("connected") {
        return Err("REMOTE_MACHINE_NOT_CONNECTED".into());
    }
    let url = machine.get("tunnelBaseUrl").and_then(Value::as_str)
        .ok_or_else(|| "REMOTE_MACHINE_NOT_CONNECTED".to_string())?;
    validate_loopback_http_url(url)
}

#[cfg(test)]
async fn remote_request(
    port: u16,
    method: reqwest::Method,
    path: &str,
    payload: Option<Value>,
) -> Result<Value, String> {
    remote_request_authenticated(port, method, path, payload, None).await
}

fn remote_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| format!("REMOTE_REQUEST_FAILED: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn remote_request_authenticated(
    port: u16, method: reqwest::Method, path: &str, payload: Option<Value>, cookie: Option<&str>,
) -> Result<Value, String> {
    let is_get = method == reqwest::Method::GET;
    let timeout = remote_timeout(&method, path);
    let client = remote_http_client()?;
    let mut request = client
        .request(
            method,
            format!("{}{path}", crate::config::get_dsh_service_url(port)),
        )
        .timeout(timeout);
    if let Some(cookie) = cookie {
        request = request.header(reqwest::header::COOKIE, cookie);
    }
    if let Some(payload) = payload.filter(|value| !value.is_null()) {
        if is_get {
            let params = payload.as_object().ok_or_else(|| {
                "REMOTE_PAYLOAD_INVALID: GET payload must be a query object".to_string()
            })?;
            let mut query = Vec::new();
            for (key, value) in params {
                let value = match value {
                    Value::Null => continue,
                    Value::String(value) => value.clone(),
                    Value::Bool(_) | Value::Number(_) => value.to_string(),
                    _ => {
                        return Err(format!(
                            "REMOTE_PAYLOAD_INVALID: query parameter {key} must be primitive"
                        ));
                    }
                };
                query.push((key, value));
            }
            request = request.query(&query);
        } else {
            request = request.json(&payload);
        }
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("REMOTE_REQUEST_FAILED: {error}"))?;
    let status = response.status();
    if matches!(status.as_u16(), 404 | 405) {
        return Err(format!("REMOTE_API_MISSING: {}", status.as_u16()));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("REMOTE_REQUEST_FAILED: {error}"))?;
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .or_else(|| value.get("message").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(format!("REMOTE_REQUEST_FAILED: {message}"));
    }
    Ok(value)
}

#[tauri::command]
pub async fn remote(
    window: crate::Window,
    app_handle: AppHandle,
    method: String,
    payload: Option<Value>,
) -> Result<Value, String> {
    let (method, path) = remote_method(&method)?;
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let port = crate::service::workflow::instances::scope_sync(profile.clone(), || {
        crate::service::workflow::instances::port(&app_handle)
    });
    let host = crate::service::workflow::instances::scope(profile,
        crate::service::workflow::auth::authenticated_host(&app_handle, port),
    ).await?;
    remote_request_authenticated(port, method, path, payload, Some(host.cookie_header())).await
}

#[tauri::command]
pub fn get_remote_shell_state(webview: crate::Webview) -> Result<Option<crate::desktop::window::RemoteShellState>, String> {
    crate::desktop::window::require_shell(&webview)?;
    Ok(crate::desktop::window::remote_shell_state(webview.app_handle(), webview.window().label()))
}

/// 远端/本地文档导航的序号与按窗口串行闸门。
///
/// 远端分支要先联网查隧道地址、本地分支要异步认证，连续「切远端 A → 返回本地」
/// 时两条命令会交错：晚到的旧导航会把页面拉回远端。前端每次导航带单调递增 `seq`，
/// 入口先登记该窗口最新序号并丢弃更早的请求；同一窗口的导航经各自 `gate` 串行执行，
/// 过闸后再核对一次是否仍是最新，旧请求不再写 remote_shell_state、不导航。闸门按窗口
/// 隔离：一个窗口卡在认证上不会挡住其它窗口切远端或回本机。
#[derive(Default)]
pub(crate) struct RemoteNavigation {
    windows: Mutex<HashMap<String, WindowNavigation>>,
}

struct WindowNavigation {
    latest: u64,
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl RemoteNavigation {
    /// 窗口销毁：移除该 label 的导航条目；在途旧请求因 is_latest 查不到条目而自动作废。
    fn forget(&self, label: &str) {
        let mut windows = self.windows.lock().unwrap_or_else(|error| error.into_inner());
        windows.remove(label);
    }
}

impl WindowNavigation {
    fn new() -> Self {
        Self {
            latest: 0,
            gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

/// 登记某窗口本次导航的序号，返回票据与该窗口的闸门；None 表示已有更晚的请求登记过。
fn register_navigation(
    navigation: &RemoteNavigation,
    label: &str,
    seq: Option<u64>,
) -> Option<(u64, Arc<tokio::sync::Mutex<()>>)> {
    let mut windows = navigation.windows.lock().unwrap_or_else(|error| error.into_inner());
    let window = windows.entry(label.to_owned()).or_insert_with(WindowNavigation::new);
    let ticket = match seq {
        Some(seq) => {
            if seq < window.latest {
                return None;
            }
            window.latest = seq;
            seq
        }
        // 未带序号的旧调用方按「此刻最新」处理：水位 +1；之后前端更大的真实序号仍可覆盖。
        None => {
            window.latest += 1;
            window.latest
        }
    };
    Some((ticket, Arc::clone(&window.gate)))
}

/// 票据仍是最新且属于调用方所在窗口实例：数值相同且闸门是同一个 `Arc`。
/// 窗口销毁后同 label 重建会换闸门；无 `seq` 的旧调用在新实例上会复用票据号，仅比数值会误放行。
fn is_current_navigation(
    navigation: &RemoteNavigation,
    label: &str,
    ticket: u64,
    gate: &Arc<tokio::sync::Mutex<()>>,
) -> bool {
    let windows = navigation.windows.lock().unwrap_or_else(|error| error.into_inner());
    windows
        .get(label)
        .is_some_and(|window| window.latest == ticket && Arc::ptr_eq(&window.gate, gate))
}

/// 同一窗口实例判定：条目仍存在且闸门是同一个 `Arc`。窗口销毁或同 label 重建后闸门会换掉。
fn is_same_window_navigation(
    navigation: &RemoteNavigation,
    label: &str,
    gate: &Arc<tokio::sync::Mutex<()>>,
) -> bool {
    let windows = navigation.windows.lock().unwrap_or_else(|error| error.into_inner());
    windows
        .get(label)
        .is_some_and(|window| Arc::ptr_eq(&window.gate, gate))
}

/// 窗口销毁时清掉该 label 的导航水位与闸门，避免反复开关窗口累积过期条目。
pub(crate) fn forget_remote_navigation(app: &AppHandle, label: &str) {
    if let Some(navigation) = app.try_state::<RemoteNavigation>() {
        navigation.forget(label);
    }
}

#[tauri::command]
pub async fn navigate_remote_harness(
    app: AppHandle,
    webview: crate::Webview,
    machine_id: Option<String>,
    seq: Option<u64>,
) -> Result<(), String> {
    crate::desktop::window::require_shell(&webview)?;
    let label = webview.window().label().to_owned();
    app.manage(RemoteNavigation::default());
    let navigation = app.state::<RemoteNavigation>();
    let Some((ticket, gate)) = register_navigation(&navigation, &label, seq) else {
        return Ok(());
    };
    let _gate = gate.lock().await;
    if !is_current_navigation(&navigation, &label, ticket, &gate) {
        return Ok(());
    }
    if let Some(machine_id) = machine_id {
        let machines = remote(webview.window(), app.clone(), "GET /api/tauri/remote/machines".into(), None).await;
        // 等待期间用户可能已切走或窗口已重建：旧请求不再写 remote_shell_state，也不导航到旧隧道。
        if !is_current_navigation(&navigation, &label, ticket, &gate) {
            return Ok(());
        }
        let machines = machines?;
        let url = machine_tunnel_url(&machines, &machine_id)?;
        let origin = url.origin().ascii_serialization();
        let mut capability: Value = serde_json::from_str(include_str!("../../capabilities/hosted-shell.json")).map_err(|error| error.to_string())?;
        capability["identifier"] = format!("remote-shell-{label}-{}", url.port().ok_or("REMOTE_URL_INVALID")?).into();
        capability["webviews"] = serde_json::json!([webview.label()]);
        capability["remote"] = serde_json::json!({"urls": [format!("{origin}/*")]});
        app.add_capability(capability.to_string()).map_err(|error| error.to_string())?;
        crate::desktop::window::set_remote_shell(&app, &label, Some(crate::desktop::window::RemoteShellState { machine_id, trusted_origin: origin }));
        webview.navigate(url).map_err(|error| error.to_string())
    } else {
        // 已在本机且本条已是该窗口最新票据：过闸时更早的在途请求都已结束或被 is_current
        // 拦下，重 host 只会无谓刷新页面，直接跳过；若某条远端导航先持闸完成，它会先
        // 写入 Some，这里仍会正常切回本机。是否已在本机由后端在闸门内判定，避免前端
        // 预查 remote_shell_state 时在途导航尚未落状态而漏掉回切。
        if crate::desktop::window::remote_shell_state(&app, &label).is_none() {
            return Ok(());
        }
        let profile = crate::service::workflow::instances::window_profile(&app, &label);
        let port = crate::service::workflow::instances::scope_sync(profile, || crate::service::workflow::instances::port(&app));
        let url = crate::config::get_dsh_service_url(port);
        // 认证等待期间若已有更新导航登记，旧请求不导航、也不清掉新请求写入的远端状态。
        let still_current = || is_current_navigation(&navigation, &label, ticket, &gate);
        let navigated = crate::desktop::window::host_harness_document_unless(&app, webview, url, still_current).await?;
        if !navigated {
            return Ok(());
        }
        // 页面已落到本机：认证期间即使登记了更新的请求，只要仍是同一窗口实例（同一闸门），
        // 新请求还在闸门后排队、尚未写状态，这里必须清掉 remote_shell_state 并推送本机状态；
        // 否则新请求后续查隧道失败时，文档在本机而状态仍指向旧远端。窗口销毁或同 label
        // 重建会换掉闸门，旧请求不碰新实例的状态。
        if is_same_window_navigation(&navigation, &label, &gate) {
            crate::desktop::window::set_remote_shell(&app, &label, None);
        }
        Ok(())
    }
}

/// 弹窗窗口 label 前缀（与 capability 的 `remote-*` glob 对应）。
const REMOTE_WINDOW_LABEL_PREFIX: &str = "remote-";

/// 窗口 label 里仅允许的字符（Tauri label 字符集：字母数字与 `- _ / :`），
/// 其余字符一律折叠为 `-`，避免任意 machineId 注入非法 label。
fn sanitize_label_part(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | ':') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// 校验隧道 URL：仅接受 `127.0.0.1` host 的明文 http（隧道由引擎建在
/// `127.0.0.1:<port>`，见插件 `RemoteLink`；与 capability `remote.urls`
/// `http://127.0.0.1:*` 精确对齐——`localhost`/`[::1]` 过守卫却命不中
/// capability，弹窗会静默退化为无 IPC 的纯 web，故在命令侧一并拒绝）。
fn validate_loopback_http_url(raw: &str) -> Result<tauri::Url, String> {
    let url: tauri::Url = raw
        .parse()
        .map_err(|err| format!("REMOTE_URL_INVALID: {err}"))?;
    if url.scheme() != "http" {
        return Err(format!(
            "REMOTE_URL_INVALID: scheme must be http, got {:?}",
            url.scheme()
        ));
    }
    if url.host_str() != Some("127.0.0.1") {
        return Err(format!(
            "REMOTE_URL_INVALID: only http://127.0.0.1:<port> tunnel URLs are allowed, got {:?}",
            url.host_str()
        ));
    }
    if url.port().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() || url.path() != "/" {
        return Err("REMOTE_URL_INVALID: expected a plain tunnel origin".into());
    }
    Ok(url)
}

#[tauri::command]
pub fn remote_bridge_ping() -> String {
    "ok".to_string()
}

fn profile_window_label(profile: &str, machine_id: &str) -> String {
    let profile: String = profile
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{REMOTE_WINDOW_LABEL_PREFIX}{profile}--{}",
        sanitize_label_part(machine_id)
    )
}

/// 打开（已开则聚焦）当前档案的远端窗口。
///
#[tauri::command]
pub async fn remote_open_window(
    window: crate::Window,
    app_handle: AppHandle,
    machine_id: String,
) -> Result<(), String> {
    if machine_id.trim().is_empty() {
        return Err("REMOTE_WINDOW_FAILED: machineId must not be empty".into());
    }
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let label = profile_window_label(&profile, &machine_id);
    if let Some(existing) = app_handle.get_window(&label) {
        let _ = existing.set_focus();
        return Ok(());
    }
    let _transition = crate::service::workflow::acquire_core_transition().await?;
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    let label = profile_window_label(&profile, &machine_id);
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
    .map_err(|err| format!("REMOTE_WINDOW_FAILED: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{machine_tunnel_url, remote_method, remote_request, remote_timeout, sanitize_label_part, validate_loopback_http_url, REMOTE_ENDPOINTS};
    use serde_json::{json, Value};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const GENERATED_REMOTE_ENDPOINTS: &str = include_str!("../../../../../packages/builtin-plugin-remote/src/shared/remote-endpoints.json");

    #[test]
    fn remote_navigation_uses_only_the_connected_machine_row() {
        let machines = json!({
            "items": [
                {"id": "m1", "state": "connected", "tunnelBaseUrl": "http://127.0.0.1:43123"},
                {"id": "m2", "state": "reconnecting", "tunnelBaseUrl": "http://127.0.0.1:43124"},
                {"id": "m3", "state": "connected", "tunnelBaseUrl": "http://example.com"}
            ]
        });
        assert_eq!(machine_tunnel_url(&machines, "m1").unwrap().as_str(), "http://127.0.0.1:43123/");
        assert_eq!(machine_tunnel_url(&machines, "m2").unwrap_err(), "REMOTE_MACHINE_NOT_CONNECTED");
        assert_eq!(machine_tunnel_url(&machines, "m4").unwrap_err(), "REMOTE_MACHINE_NOT_FOUND");
        assert!(machine_tunnel_url(&machines, "m3").unwrap_err().starts_with("REMOTE_URL_INVALID:"));
    }

    #[test]
    fn remote_navigation_resolves_discovered_machines_like_the_machine_list() {
        let machines = json!({
            "items": [
                {"id": "manual", "state": "connected", "tunnelBaseUrl": "http://127.0.0.1:43123"}
            ],
            "discovered": [
                {"id": "ssh-host", "state": "connected", "tunnelBaseUrl": "http://127.0.0.1:43124"},
                {"id": "ssh-offline", "state": "disconnected"},
                {"id": "ssh-tunnel-missing", "state": "connected"}
            ]
        });
        assert_eq!(
            machine_tunnel_url(&machines, "ssh-host").unwrap().as_str(),
            "http://127.0.0.1:43124/"
        );
        assert_eq!(
            machine_tunnel_url(&machines, "ssh-offline").unwrap_err(),
            "REMOTE_MACHINE_NOT_CONNECTED"
        );
        assert_eq!(
            machine_tunnel_url(&machines, "ssh-tunnel-missing").unwrap_err(),
            "REMOTE_MACHINE_NOT_CONNECTED"
        );
        assert_eq!(
            machine_tunnel_url(&machines, "manual").unwrap().as_str(),
            "http://127.0.0.1:43123/"
        );
    }

    #[test]
    fn remote_windows_are_isolated_by_profile() {
        assert_ne!(
            super::profile_window_label("a", "machine"),
            super::profile_window_label("b", "machine")
        );
        assert_eq!(
            super::profile_window_label("a", "machine"),
            super::profile_window_label("a", "machine")
        );
        assert_ne!(
            super::profile_window_label("a-b", "machine"),
            super::profile_window_label("a_b", "machine")
        );
    }

    async fn response_server(
        status: &str,
        headers: &str,
        body: &str,
    ) -> (u16, tokio::task::JoinHandle<(String, Vec<u8>)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        );
        let server = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut body = vec![0; length];
                socket.read_exact(&mut body).await.unwrap();
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
                (headers, body)
            })
            .await
            .expect("isolated loopback server must finish within three seconds")
        });
        (port, server)
    }

    #[test]
    fn remote_whitelist_matches_generated_endpoints() {
        let generated: Vec<String> = serde_json::from_str(GENERATED_REMOTE_ENDPOINTS)
            .expect("generated endpoint manifest must be valid JSON");
        for method in &generated {
            let (verb, path) = remote_method(method).expect("generated endpoint must be allowed");
            assert_eq!(format!("{verb} {path}"), method.as_str());
        }
        let mut generated = generated;
        let mut expected = REMOTE_ENDPOINTS.iter().map(|method| (*method).to_string()).collect::<Vec<_>>();
        generated.sort();
        expected.sort();
        assert_eq!(generated, expected);
    }

    #[test]
    fn remote_core_reads_allow_for_ssh_and_release_lookup_latency() {
        for path in ["/api/tauri/remote/core/current", "/api/tauri/remote/core/versions"] {
            assert_eq!(
                remote_timeout(&reqwest::Method::GET, path),
                Duration::from_secs(60)
            );
        }
        assert_eq!(
            remote_timeout(&reqwest::Method::GET, "/api/tauri/remote/machines"),
            Duration::from_secs(10)
        );
        assert_eq!(
            remote_timeout(&reqwest::Method::POST, "/api/tauri/remote/machines/install"),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn remote_core_download_waits_only_for_the_task_to_be_accepted() {
        assert_eq!(
            remote_timeout(&reqwest::Method::POST, "/api/tauri/remote/core/install"),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn remote_whitelist_rejects_unknown_verbs_paths_and_urls() {
        for method in [
            "",
            "GET",
            "get /api/tauri/remote/machines",
            "PUT /api/tauri/remote/machines",
            "GET /api/tauri/remote/machines/connect",
            "POST /api/tauri/remote/machines/events",
            "GET /api/tauri/remote/machines?machineId=m1",
            "GET /api/tauri/remote/machines/../settings",
            "GET /api/tauri/remote/machines/",
            "GET  /api/tauri/remote/machines",
            "GET /api/tauri/remote/machines\n",
            "PUT /api/tauri/remote/access",
            "GET /api/tauri/remote/access/tunnel",
            "POST /api/tauri/remote/access?x=1",
            "GET http://127.0.0.1:3080/api/tauri/remote/machines",
            "GET https://example.com/api/tauri/remote/machines",
            "GET //example.com/api/tauri/remote/machines",
            "GET /api/other",
        ] {
            assert_eq!(
                remote_method(method).unwrap_err(),
                format!("REMOTE_METHOD_INVALID: {method}")
            );
        }
    }

    #[tokio::test]
    async fn remote_get_forwards_encoded_primitive_query_without_body() {
        let (port, server) = response_server("200 OK", "", r#"{"events":[]}"#).await;
        let (verb, path) = remote_method("GET /api/tauri/remote/machines/events").unwrap();
        let result = remote_request(
            port,
            verb,
            path,
            Some(json!({"machineId": "m /&?中", "sinceSeq": 42, "flag": false, "absent": null})),
        )
        .await;
        let (headers, body) = server.await.unwrap();
        assert_eq!(result.unwrap(), json!({"events": []}));
        let target = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap();
        let url = tauri::Url::parse(&format!("http://127.0.0.1{target}")).unwrap();
        assert_eq!(url.path(), "/api/tauri/remote/machines/events");
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            query,
            std::collections::BTreeMap::from([
                ("machineId".to_string(), "m /&?中".to_string()),
                ("sinceSeq".to_string(), "42".to_string()),
                ("flag".to_string(), "false".to_string()),
            ])
        );
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn remote_mutations_forward_json_body_and_preserve_http_verb() {
        for method in [
            "POST /api/tauri/remote/machines/connect",
            "DELETE /api/tauri/remote/machines",
        ] {
            let (port, server) = response_server("200 OK", "", r#"{"ok":true}"#).await;
            let (verb, path) = remote_method(method).unwrap();
            let result = remote_request(port, verb, path, Some(json!({"machineId": "m1"}))).await;
            let (headers, body) = server.await.unwrap();
            assert_eq!(result.unwrap(), json!({"ok": true}));
            assert_eq!(
                headers.lines().next().unwrap(),
                format!("{method} HTTP/1.1")
            );
            assert!(headers
                .to_ascii_lowercase()
                .contains("content-type: application/json\r\n"));
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"machineId": "m1"})
            );
        }
    }

    #[tokio::test]
    async fn remote_absent_or_null_payload_sends_no_query_or_body() {
        for method in [
            "GET /api/tauri/remote/machines",
            "POST /api/tauri/remote/machines/install",
        ] {
            for payload in [None, Some(Value::Null)] {
                let (port, server) = response_server("200 OK", "", "null").await;
                let (verb, path) = remote_method(method).unwrap();
                let result = remote_request(port, verb, path, payload).await;
                let (headers, body) = server.await.unwrap();
                assert_eq!(result.unwrap(), Value::Null);
                assert_eq!(
                    headers.lines().next().unwrap(),
                    format!("{method} HTTP/1.1")
                );
                assert!(body.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn remote_success_tolerates_empty_or_non_json_body() {
        for (status, body) in [
            ("204 No Content", ""),
            ("200 OK", ""),
            ("201 Created", "not JSON"),
        ] {
            let (port, server) = response_server(status, "", body).await;
            let (verb, path) = remote_method("POST /api/tauri/remote/settings").unwrap();
            let result = remote_request(port, verb, path, None).await;
            server.await.unwrap();
            assert_eq!(result.unwrap(), Value::Null);
        }
    }

    #[tokio::test]
    async fn remote_missing_api_is_distinct_from_other_http_failures() {
        for (status, expected) in [("404 Not Found", "404"), ("405 Method Not Allowed", "405")] {
            let (port, server) = response_server(status, "", r#"{"error":"disabled"}"#).await;
            let (verb, path) = remote_method("GET /api/tauri/remote/settings").unwrap();
            let result = remote_request(port, verb, path, None).await;
            server.await.unwrap();
            assert_eq!(
                result.unwrap_err(),
                format!("REMOTE_API_MISSING: {expected}")
            );
        }
    }

    #[tokio::test]
    async fn remote_http_failures_keep_server_error_message_or_status() {
        for (body, expected) in [
            (
                r#"{"error":"SSH refused","message":"ignored"}"#,
                "SSH refused",
            ),
            (r#"{"message":"bootstrap failed"}"#, "bootstrap failed"),
            ("not JSON", "HTTP 500"),
            ("", "HTTP 500"),
        ] {
            let (port, server) = response_server("500 Internal Server Error", "", body).await;
            let (verb, path) = remote_method("POST /api/tauri/remote/machines/test").unwrap();
            let result = remote_request(port, verb, path, None).await;
            server.await.unwrap();
            assert_eq!(
                result.unwrap_err(),
                format!("REMOTE_REQUEST_FAILED: {expected}")
            );
        }
    }

    #[tokio::test]
    async fn remote_unreachable_service_is_not_reported_as_missing_api() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let (verb, path) = remote_method("GET /api/tauri/remote/machines").unwrap();
        let error = remote_request(port, verb, path, None).await.unwrap_err();
        assert!(
            error.starts_with("REMOTE_REQUEST_FAILED:"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn remote_redirects_are_rejected_without_contacting_target() {
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        for location in [
            format!("http://{}/outside", target.local_addr().unwrap()),
            "https://example.invalid/outside".to_string(),
        ] {
            let (port, server) =
                response_server("302 Found", &format!("Location: {location}\r\n"), "").await;
            let (verb, path) = remote_method("GET /api/tauri/remote/machines").unwrap();
            let result = remote_request(port, verb, path, None).await;
            server.await.unwrap();
            assert_eq!(result.unwrap_err(), "REMOTE_REQUEST_FAILED: HTTP 302");
        }
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn remote_invalid_get_payload_is_rejected_before_connecting() {
        let (verb, path) = remote_method("GET /api/tauri/remote/machines/events").unwrap();
        for payload in [json!([]), json!({"machineId": {"nested": true}})] {
            let error = remote_request(0, verb.clone(), path, Some(payload))
                .await
                .unwrap_err();
            assert!(
                error.starts_with("REMOTE_PAYLOAD_INVALID:"),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn label_part_keeps_tauri_charset_and_folds_the_rest() {
        assert_eq!(sanitize_label_part("abc-123"), "abc-123");
        assert_eq!(sanitize_label_part("a_b/c:d"), "a_b/c:d");
        // 空格、点、@ 等非法字符折叠为 '-'，防止注入越权 label
        assert_eq!(sanitize_label_part("a b.c@d"), "a-b-c-d");
        assert_eq!(sanitize_label_part("机器"), "--");
    }

    #[test]
    fn loopback_http_urls_pass_validation() {
        for raw in ["http://127.0.0.1:3080", "http://127.0.0.1:49152/"] {
            let url = validate_loopback_http_url(raw)
                .unwrap_or_else(|err| panic!("{raw} should pass: {err}"));
            assert_eq!(url.scheme(), "http");
        }
    }

    #[test]
    fn non_loopback_or_non_http_urls_are_rejected() {
        for raw in [
            "https://127.0.0.1:3080",  // https 不允许（隧道是明文回环）
            "http://192.168.1.5:3080", // 非回环
            "http://example.com",      // 公网域名
            "http://localhost:3080",   // 命不中 capability remote.urls，命令侧一并拒绝
            "http://[::1]:3080",       // 同上：与 127.0.0.1 精确对齐
            "file:///etc/passwd",      // 非 http scheme
            "not a url",               // 解析失败
            "",                        // 空
        ] {
            let err = validate_loopback_http_url(raw)
                .err()
                .unwrap_or_else(|| panic!("{raw:?} should be rejected"));
            assert!(
                err.starts_with("REMOTE_URL_INVALID:"),
                "error should carry the protocol prefix: {err}"
            );
        }
    }

    #[test]
    fn navigation_tickets_keep_only_latest_seq_per_window() {
        let navigation = super::RemoteNavigation::default();
        let current = |label: &str, ticket: u64, gate| {
            super::is_current_navigation(&navigation, label, ticket, gate)
        };
        let (first, main_gate) = super::register_navigation(&navigation, "main", Some(1)).unwrap();
        assert_eq!(first, 1);
        let (second, second_gate) = super::register_navigation(&navigation, "main", Some(3)).unwrap();
        assert_eq!(second, 3);
        assert!(std::sync::Arc::ptr_eq(&main_gate, &second_gate));
        // 比已登记最新序号旧：直接过期，不进入导航。
        assert_eq!(
            super::register_navigation(&navigation, "main", Some(2)).map(|(ticket, _)| ticket),
            None
        );
        assert!(current("main", 3, &main_gate));
        assert!(!current("main", 1, &main_gate));
        // 不同窗口的序号与闸门各自独立。
        let (_, main_gate_again) =
            super::register_navigation(&navigation, "main", Some(4)).unwrap();
        let (other_ticket, other_gate) =
            super::register_navigation(&navigation, "remote-1", Some(2)).unwrap();
        assert_eq!(other_ticket, 2);
        assert!(!std::sync::Arc::ptr_eq(&main_gate, &other_gate));
        assert!(std::sync::Arc::ptr_eq(&main_gate, &main_gate_again));
        assert!(current("main", 4, &main_gate_again));
        // 闸门身份不符时即便是最新的同号票据也不放行。
        assert!(!current("main", 4, &other_gate));
        assert!(current("remote-1", 2, &other_gate));
        let (fifth, main_gate_fifth) =
            super::register_navigation(&navigation, "main", Some(5)).unwrap();
        assert!(std::sync::Arc::ptr_eq(&main_gate, &main_gate_fifth));
        assert!(current("main", fifth, &main_gate));
        // 不带序号的旧调用方按此刻最新处理，后续更大的真实序号仍可覆盖。
        let (legacy, legacy_gate) = super::register_navigation(&navigation, "main", None).unwrap();
        assert_eq!(legacy, 6);
        assert!(std::sync::Arc::ptr_eq(&main_gate, &legacy_gate));
        assert!(current("main", legacy, &legacy_gate));
        let (seventh, _) = super::register_navigation(&navigation, "main", Some(7)).unwrap();
        assert_eq!(seventh, 7);
        assert_eq!(
            super::register_navigation(&navigation, "main", Some(6)).map(|(ticket, _)| ticket),
            None
        );
        assert!(!current("main", legacy, &legacy_gate));
        assert!(current("main", seventh, &main_gate));
    }

    #[test]
    fn forgetting_window_drops_its_navigation_entry_and_invalidates_inflight_tickets() {
        let navigation = super::RemoteNavigation::default();
        let (ticket, gate) = super::register_navigation(&navigation, "remote-1", Some(10)).unwrap();
        let (other_ticket, other_gate) =
            super::register_navigation(&navigation, "remote-2", Some(1)).unwrap();
        // 同一窗口实例内登记了更新请求：旧票据不再最新，但闸门身份不变。
        let (_, same_gate) = super::register_navigation(&navigation, "remote-1", Some(11)).unwrap();
        assert!(std::sync::Arc::ptr_eq(&gate, &same_gate));
        assert!(!super::is_current_navigation(&navigation, "remote-1", ticket, &gate));
        assert!(super::is_same_window_navigation(&navigation, "remote-1", &gate));
        navigation.forget("remote-1");
        // 已销毁窗口的在途请求不再是最新，也不再属于任何窗口实例。
        assert!(!super::is_current_navigation(&navigation, "remote-1", ticket, &gate));
        assert!(!super::is_same_window_navigation(&navigation, "remote-1", &gate));
        // 其它窗口的条目不受影响。
        assert!(super::is_current_navigation(
            &navigation,
            "remote-2",
            other_ticket,
            &other_gate
        ));
        // 同 label 重新创建（新窗口实例）从空条目开始，拿到新的闸门。
        let (fresh_ticket, fresh_gate) =
            super::register_navigation(&navigation, "remote-1", Some(1)).unwrap();
        assert_eq!(fresh_ticket, 1);
        assert!(!std::sync::Arc::ptr_eq(&gate, &fresh_gate));
        assert!(!super::is_same_window_navigation(&navigation, "remote-1", &gate));
        assert!(super::is_same_window_navigation(&navigation, "remote-1", &fresh_gate));
        assert!(super::is_current_navigation(
            &navigation,
            "remote-1",
            fresh_ticket,
            &fresh_gate
        ));
    }

    #[test]
    fn legacy_seq_old_request_is_stale_after_window_recreation_with_same_ticket_number() {
        let navigation = super::RemoteNavigation::default();
        let (old_ticket, old_gate) = super::register_navigation(&navigation, "main", None).unwrap();
        assert_eq!(old_ticket, 1);
        navigation.forget("main");
        let (new_ticket, new_gate) = super::register_navigation(&navigation, "main", None).unwrap();
        // 无序号调用在新实例上复用票据号 1；仅比数值会误放行旧请求。
        assert_eq!(new_ticket, old_ticket);
        assert!(!std::sync::Arc::ptr_eq(&old_gate, &new_gate));
        assert!(!super::is_current_navigation(
            &navigation,
            "main",
            old_ticket,
            &old_gate
        ));
        assert!(!super::is_same_window_navigation(&navigation, "main", &old_gate));
        assert!(super::is_current_navigation(
            &navigation,
            "main",
            new_ticket,
            &new_gate
        ));
    }
}
