use super::capability::{
    build_local_shell_capability, build_remote_shell_capability, profile_window_label,
    sanitize_label_part,
};
use super::rpc::{
    machine_tunnel_url, remote_method, remote_request, remote_timeout, validate_loopback_http_url,
    REMOTE_ENDPOINTS,
};
use super::validate_machine_id;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const GENERATED_REMOTE_ENDPOINTS: &str =
    include_str!("../../../../../../packages/builtin-plugin-remote/src/shared/remote-endpoints.json");

#[test]
fn remote_navigation_uses_only_the_connected_machine_row() {
    let machines = json!({
        "items": [
            {"id": "m1", "state": "connected", "tunnelBaseUrl": "http://127.0.0.1:43123"},
            {"id": "m2", "state": "reconnecting", "tunnelBaseUrl": "http://127.0.0.1:43124"},
            {"id": "m3", "state": "connected", "tunnelBaseUrl": "http://example.com"}
        ]
    });
    assert_eq!(
        machine_tunnel_url(&machines, "m1").unwrap().as_str(),
        "http://127.0.0.1:43123/"
    );
    assert_eq!(
        machine_tunnel_url(&machines, "m2").unwrap_err(),
        "REMOTE_MACHINE_NOT_CONNECTED"
    );
    assert_eq!(
        machine_tunnel_url(&machines, "m4").unwrap_err(),
        "REMOTE_MACHINE_NOT_FOUND"
    );
    assert!(machine_tunnel_url(&machines, "m3")
        .unwrap_err()
        .starts_with("REMOTE_URL_INVALID:"));
}

#[test]
fn remote_shell_capability_strips_local_shell_and_reveal_permissions() {
    let url = validate_loopback_http_url("http://127.0.0.1:43123/").unwrap();
    let cap = build_remote_shell_capability("remote-1", "remote-1", &url).unwrap();
    assert_eq!(cap["identifier"], "remote-shell-remote-1-43123");
    assert_eq!(cap["webviews"], json!(["remote-1"]));
    assert_eq!(cap["remote"]["urls"], json!(["http://127.0.0.1:43123/*"]));
    let perms = cap["permissions"].as_array().unwrap();
    assert!(perms
        .iter()
        .any(|p| p.as_str() == Some("allow-remote-shell-commands")));
    assert!(!perms
        .iter()
        .any(|p| p.as_str() == Some("allow-shell-commands")));
    assert!(!perms.iter().any(|p| p.as_str() == Some("opener:default")));
    assert!(!perms
        .iter()
        .any(|p| p.as_str() == Some("opener:allow-reveal-item-in-dir")));

    let local_url = tauri::Url::parse("http://127.0.0.1:43124/").unwrap();
    let local_cap = build_local_shell_capability("remote-1", "remote-1", &local_url).unwrap();
    assert_eq!(local_cap["identifier"], "local-shell-remote-1-43124");
    assert_eq!(
        local_cap["remote"]["urls"],
        json!(["http://127.0.0.1:43124/*"])
    );
    assert!(local_cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p.as_str() == Some("allow-shell-commands")));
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
        profile_window_label("a", "machine"),
        profile_window_label("b", "machine")
    );
    assert_eq!(
        profile_window_label("a", "machine"),
        profile_window_label("a", "machine")
    );
    assert_ne!(
        profile_window_label("a-b", "machine"),
        profile_window_label("a_b", "machine")
    );
}

#[test]
fn empty_machine_id_is_rejected_before_opening_window() {
    for raw in ["", "   ", "\t\n"] {
        assert_eq!(
            validate_machine_id(raw).unwrap_err(),
            "REMOTE_WINDOW_FAILED: machineId must not be empty"
        );
    }
    assert!(validate_machine_id("machine-1").is_ok());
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
    let mut expected = REMOTE_ENDPOINTS
        .iter()
        .map(|method| (*method).to_string())
        .collect::<Vec<_>>();
    generated.sort();
    expected.sort();
    assert_eq!(generated, expected);
}

#[test]
fn remote_core_reads_allow_for_ssh_and_release_lookup_latency() {
    for path in [
        "/api/tauri/remote/core/current",
        "/api/tauri/remote/core/versions",
    ] {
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
