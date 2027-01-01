use serde_json::Value;

/// 弹窗窗口 label 前缀（与 capability 的 `remote-*` glob 对应）。
pub(super) const REMOTE_WINDOW_LABEL_PREFIX: &str = "remote-";

fn build_shell_capability_base(
    identifier: String,
    webview_label: &str,
    url: &tauri::Url,
) -> Result<Value, String> {
    let origin = url.origin().ascii_serialization();
    let mut capability: Value =
        serde_json::from_str(include_str!("../../../capabilities/hosted-shell.json"))
            .map_err(|error| error.to_string())?;
    capability["identifier"] = identifier.into();
    capability["webviews"] = serde_json::json!([webview_label]);
    capability["remote"] = serde_json::json!({"urls": [format!("{origin}/*")]});
    Ok(capability)
}

/// 为远端隧道 webview 构造最小权限动态 capability：仅绑定该 webview 与具体隧道 origin，
/// 剥离本地高危命令集（`allow-shell-commands`）及本地目录暴露权限（`opener:allow-reveal-item-in-dir`）。
pub(super) fn build_remote_shell_capability(
    label: &str,
    webview_label: &str,
    url: &tauri::Url,
) -> Result<Value, String> {
    let port = url.port().ok_or("REMOTE_URL_INVALID")?;
    let mut capability =
        build_shell_capability_base(format!("remote-shell-{label}-{port}"), webview_label, url)?;
    if let Some(permissions) = capability["permissions"].as_array_mut() {
        permissions.retain(|entry| {
            !matches!(
                entry.as_str(),
                Some("allow-shell-commands" | "opener:default" | "opener:allow-reveal-item-in-dir")
            )
        });
        permissions.insert(0, serde_json::json!("allow-remote-shell-commands"));
    }
    Ok(capability)
}

/// 为切回本机 DSH 服务的 `remote-*` 弹窗授予该本机精确 origin 的完整壳层 capability，
/// 避免弹窗回切后丢失壳层 IPC，同时不恢复静态通配回环授权。
pub(super) fn build_local_shell_capability(
    label: &str,
    webview_label: &str,
    url: &tauri::Url,
) -> Result<Value, String> {
    let port = url.port().ok_or("LOCAL_URL_INVALID")?;
    build_shell_capability_base(format!("local-shell-{label}-{port}"), webview_label, url)
}

/// 窗口 label 里仅允许的字符（Tauri label 字符集：字母数字与 `- _ / :`），
/// 其余字符一律折叠为 `-`，避免任意 machineId 注入非法 label。
pub(super) fn sanitize_label_part(raw: &str) -> String {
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

pub(super) fn profile_window_label(profile: &str, machine_id: &str) -> String {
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
