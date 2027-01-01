use std::time::Duration;

use serde_json::Value;

const REMOTE_CORE_READ_TIMEOUT_SECS: u64 = 60;

pub(super) const REMOTE_ENDPOINTS: &[&str] = &[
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

pub(super) fn remote_method(method: &str) -> Result<(reqwest::Method, &str), String> {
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

pub(super) fn remote_timeout(method: &reqwest::Method, path: &str) -> Duration {
    if method == reqwest::Method::GET
        && matches!(
            path,
            "/api/tauri/remote/core/current"
                | "/api/tauri/remote/core/versions"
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

/// 校验隧道 URL：仅接受 `127.0.0.1` host 的明文 http（隧道由引擎建在
/// `127.0.0.1:<port>`，见插件 `RemoteLink`；与 capability `remote.urls`
/// `http://127.0.0.1:*` 精确对齐——`localhost`/`[::1]` 过守卫却命不中
/// capability，弹窗会静默退化为无 IPC 的纯 web，故在命令侧一并拒绝）。
pub(super) fn validate_loopback_http_url(raw: &str) -> Result<tauri::Url, String> {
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
    if url.port().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("REMOTE_URL_INVALID: expected a plain tunnel origin".into());
    }
    Ok(url)
}

pub(super) fn machine_tunnel_url(machines: &Value, machine_id: &str) -> Result<tauri::Url, String> {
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
    let url = machine
        .get("tunnelBaseUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| "REMOTE_MACHINE_NOT_CONNECTED".to_string())?;
    validate_loopback_http_url(url)
}

#[cfg(test)]
pub(super) async fn remote_request(
    port: u16,
    method: reqwest::Method,
    path: &str,
    payload: Option<Value>,
) -> Result<Value, String> {
    remote_request_authenticated(port, method, path, payload, None).await
}

fn remote_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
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

pub(super) async fn remote_request_authenticated(
    port: u16,
    method: reqwest::Method,
    path: &str,
    payload: Option<Value>,
    cookie: Option<&str>,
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
