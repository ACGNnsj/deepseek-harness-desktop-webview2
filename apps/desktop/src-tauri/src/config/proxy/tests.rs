use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn read_headers(stream: &mut tokio::net::TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 4096);
        bytes.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(bytes).unwrap()
}

#[test]
fn accepts_supported_proxy_schemes_and_empty_inheritance() {
    for value in [
        "http://localhost:7897",
        "https://proxy.example:8443",
        "socks5://127.0.0.1:1080",
        "socks5h://[::1]:1080",
        "http://user:secret@proxy.example:8080",
    ] {
        assert!(normalize_proxy_url(value).is_ok(), "{value}");
    }
    assert_eq!(normalize_proxy_url("  ").unwrap(), "");
    assert_eq!(
        normalize_proxy_url(" http://localhost:7897 ").unwrap(),
        "http://localhost:7897/"
    );
}

#[test]
fn rejects_invalid_proxy_addresses_without_echoing_credentials() {
    for value in [
        "localhost:7897",
        "http:proxy.example",
        "ftp://proxy.example",
        "http://",
        "http://proxy.example:0",
        "http://proxy.example:65536",
        "http://proxy.example/path",
        "http://proxy.example?q=1",
        "http://proxy.example#fragment",
        "http://user:secret@proxy.example/path",
        "http://proxy. example",
    ] {
        let error = normalize_proxy_url(value).unwrap_err();
        assert!(error.starts_with("PROXY_INVALID:"));
        assert!(!error.contains("secret"));
    }
}

#[tokio::test]
async fn external_http_request_reaches_the_configured_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nproxied",
            )
            .await
            .unwrap();
        request
    });
    let client = client_builder(&format!("http://{address}"))
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get("http://dsh-proxy-test.invalid/resource")
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "proxied");
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
            .await
            .unwrap()
            .unwrap()
            .starts_with("GET http://dsh-proxy-test.invalid/resource HTTP/1.1\r\n")
    );
}

#[tokio::test]
async fn loopback_request_bypasses_an_unreachable_explicit_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect",
            )
            .await
            .unwrap();
    });
    let client = client_builder("http://127.0.0.1:1")
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get(format!("http://{address}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "direct");
    server.await.unwrap();
}

#[tokio::test]
async fn https_request_uses_connect_with_proxy_authentication() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        request
    });
    let client = client_builder(&format!("http://user:secret@{address}"))
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    assert!(client
        .get("https://dsh-proxy-test.invalid/resource")
        .send()
        .await
        .is_err());
    let request = tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
        .await
        .unwrap()
        .unwrap();
    assert!(request.starts_with("CONNECT dsh-proxy-test.invalid:443 HTTP/1.1\r\n"));
    assert!(request
        .to_ascii_lowercase()
        .contains("proxy-authorization: basic dxnlcjpzzwnyzxq=\r\n"));
}

/// 真实跑一次 node，确认开关拼写被运行时接受且真的生效：拼错会让 node 直接以
/// "bad option" 退出，而生效时默认信任库会并入系统 CA 列表（默认信任库由 Node
/// 内建 CA 列表与系统信任库合并而成）。
#[test]
fn the_system_ca_switch_is_accepted_and_widens_the_trust_store() {
    fn node_on_path() -> Option<std::path::PathBuf> {
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
    }
    fn count(node: &std::path::Path, expression: &str, node_options: Option<&str>) -> usize {
        let mut command = std::process::Command::new(node);
        command.arg("-p").arg(expression);
        // NODE_USE_SYSTEM_CA turns the same switch on by itself, so both
        // samples must start without it: only the computed options decide.
        command.env_remove("NODE_USE_SYSTEM_CA");
        match node_options {
            Some(value) => {
                command.env("NODE_OPTIONS", value);
            }
            None => {
                command.env_remove("NODE_OPTIONS");
            }
        }
        let output = command.output().expect("run node");
        assert!(
            output.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .expect("node printed a count")
    }
    let Some(node) = node_on_path() else {
        return;
    };
    // 运行时太旧不认这个开关时跳过：那种环境本来就用自带 CA 列表。
    let Ok(options) = node_system_ca_options(&RuntimeCaches::default(), &node, None) else {
        return;
    };
    let default = "require('tls').getCACertificates('default').length";
    let system = "require('tls').getCACertificates('system').length";
    let without = count(&node, default, None);
    let with = count(&node, default, Some(&options));
    assert!(with >= without);
    let system_count = count(&node, system, None);
    if system_count > 0 {
        assert!(
            with > without,
            "the system CA store must be merged: with={with} without={without} system={system_count}"
        );
    }
}

/// 门槛只保证“运行时不会因为不认这个开关而起不来”（防炸），**不保证**给了开关就有效果：
/// 认得开关与开关在本平台生效是两件事（Node 23.8 认得，但 Linux 上是空开关）。
#[test]
fn node_system_ca_flag_is_only_offered_to_runtimes_that_know_it() {
    for (version, supported) in [
        ("22.15.0", true),
        ("22.19.0", true),
        ("22.14.9", false),
        ("23.9.0", true),
        ("23.9.1", true),
        ("24.21.0", true),
        ("v24.21.0", true),
        ("20.11.0", false),
        ("garbage", false),
        ("24", false),
    ] {
        assert_eq!(node_supports_system_ca(version), supported, "{version}");
    }
    // 23.5–23.7 根本没有这个开关：不认识就会让 Node 以 "bad option" 退出。
    for version in ["23.5.0", "23.6.2", "23.7.0"] {
        assert!(!node_supports_system_ca(version), "{version}");
    }
    // 23.8 只接了 Windows 与 macOS，其余平台要到 23.9。
    let expected = cfg!(windows) || cfg!(target_os = "macos");
    assert_eq!(node_supports_system_ca("23.8.0"), expected);
}

#[test]
fn node_options_add_the_system_ca_flag_once() {
    assert_eq!(node_options_with_system_ca(""), "--use-system-ca");
    assert_eq!(
        node_options_with_system_ca("--require ./hook.js"),
        "--require ./hook.js --use-system-ca"
    );
    assert_eq!(
        node_options_with_system_ca("--use-system-ca --require ./hook.js"),
        "--use-system-ca --require ./hook.js"
    );
}

#[tokio::test]
async fn explicit_proxy_still_honours_cidr_entries_from_the_bypass_list() {
    // 本地代理监听：任何经过它的请求都会拿到 502，而绕过代理的请求直连目标。
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    // 192.0.2.0/24 是 TEST-NET-1，不可路由：绕过代理时必然连接失败。
    let client = client_builder_with_bypass(
        &format!("http://{address}"),
        "localhost,127.0.0.0/8,192.0.2.0/24",
    )
    .unwrap()
    .timeout(std::time::Duration::from_secs(3))
    .build()
    .unwrap();
    assert!(
        client
            .get("http://192.0.2.1/resource")
            .send()
            .await
            .is_err(),
        "a CIDR bypass entry must keep the request off the proxy"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
            .await
            .is_err(),
        "the proxy must not see a bypassed request"
    );
}

/// 用户自己写的例外条目必须让桌面自己的请求离开代理。
///
/// 目标主机名不可解析，直连时必然失败（或被解析器劫持成别的页面，都与本用例
/// 无关）；本用例只断言代理没有看到这次请求——这正是「用户例外对桌面自己的
/// 请求生效」这件事本身。用的是前导点的写法（用户最常写的形式）：归一后
/// `reqwest` 认的是「顶级域 + 子域」，与核心、curl 一致。
#[tokio::test]
async fn a_user_bypass_entry_keeps_the_desktop_request_off_the_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    let bypass = rust_no_proxy_from(".dsh-proxy-test.invalid");
    let client = client_builder_with_bypass(&format!("http://{address}"), &bypass)
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let _ = client
        .get("http://sub.dsh-proxy-test.invalid/resource")
        .send()
        .await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
            .await
            .is_err(),
        "the proxy must not see a request the user excluded"
    );
}

#[tokio::test]
async fn a_star_bypass_entry_turns_the_configured_proxy_off() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect")
            .await
            .unwrap();
    });
    let client = client_builder_with_bypass(&format!("http://{address}"), "*")
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get(format!("http://{address}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "direct");
    server.await.unwrap();
}

#[test]
fn the_rust_bypass_list_carries_the_loopback_baseline_and_the_user_entries() {
    let list = rust_no_proxy_from(" .corp.example ,localhost,, 10.0.0.0/8 ");
    let entries = list.split(',').collect::<Vec<_>>();
    for entry in [
        "localhost",
        ".localhost",
        "127.0.0.1",
        "127.0.0.0/8",
        "::1",
        "[::1]",
    ] {
        assert!(entries.contains(&entry), "missing {entry}");
    }
    assert!(entries.contains(&"corp.example"));
    assert!(entries.contains(&".corp.example"));
    assert!(entries.contains(&"10.0.0.0/8"));
    assert_eq!(
        entries
            .iter()
            .filter(|entry| **entry == "localhost")
            .count(),
        1
    );
    assert!(!entries.contains(&""));
}

#[test]
fn a_star_entry_disables_the_proxy_for_every_request() {
    assert!(no_proxy_disables_proxy("*,localhost"));
    assert!(!no_proxy_disables_proxy("localhost,127.0.0.0/8"));
}

#[test]
fn proxy_child_env_exports_policy_names_for_usable_urls_only() {
    assert!(proxy_child_env("").is_empty());
    assert!(proxy_child_env("   ").is_empty());
    assert!(proxy_child_env("socks4://127.0.0.1:1080").is_empty());
    assert!(proxy_child_env("http://127.0.0.1:7897/path").is_empty());

    let envs = proxy_child_env(" http://user:secret@127.0.0.1:7897 ");
    let mut keys = envs.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    assert_eq!(keys, vec!["http_proxy", "https_proxy", "no_proxy"]);
    assert_eq!(envs["http_proxy"], "http://user:secret@127.0.0.1:7897/");
    assert_eq!(envs["https_proxy"], envs["http_proxy"]);
}

#[test]
fn proxy_child_env_bypasses_loopback_with_bare_hosts() {
    let envs = proxy_child_env("socks5h://127.0.0.1:1080");
    assert!(envs["http_proxy"].starts_with("socks5h://127.0.0.1:1080"));
    let entries = envs["no_proxy"].split(',').collect::<Vec<_>>();
    for entry in [
        "localhost",
        ".localhost",
        "127.0.0.1",
        "127.0.0.0/8",
        "::1",
        "[::1]",
    ] {
        assert!(entries.contains(&entry), "missing {entry}");
    }
    assert!(!envs.contains_key("all_proxy"));
    assert!(!envs.contains_key("NODE_USE_ENV_PROXY"));
}

#[test]
fn inherited_proxy_startup_preserves_remote_routes_and_bypasses_loopback() {
    for mode in ["absent", "proxy"] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "config::proxy::tests::inherited_proxy_startup_child",
            "--nocapture",
        ]);
        for key in [
            "http_proxy",
            "HTTP_PROXY",
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "no_proxy",
            "NO_PROXY",
        ] {
            command.env_remove(key);
        }
        command.env("DSH_TEST_INHERITED_PROXY", mode);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("INHERITED_PROXY_VERIFIED"));
    }
}

#[tokio::test]
async fn inherited_proxy_startup_child() {
    let Ok(mode) = std::env::var("DSH_TEST_INHERITED_PROXY") else {
        return;
    };
    if mode == "absent" {
        prepare_inherited_proxy();
        assert!(std::env::var_os("no_proxy").is_none());
        assert!(std::env::var_os("NO_PROXY").is_none());
        println!("INHERITED_PROXY_VERIFIED");
        return;
    }
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = direct.local_addr().unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    unsafe { std::env::set_var("http_proxy", &proxy_url); }
    unsafe { std::env::set_var("https_proxy", &proxy_url); }
    unsafe { std::env::set_var("no_proxy", "corp.example"); }
    let recording_proxy = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..4 {
            let (mut stream, _) = proxy.accept().await.unwrap();
            requests.push(read_headers(&mut stream).await);
            stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        }
        requests
    });
    let local_server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = direct.accept().await.unwrap();
            let request = read_headers(&mut stream).await;
            if request.starts_with("GET /ws ") {
                assert!(request
                    .to_ascii_lowercase()
                    .contains("upgrade: websocket\r\n"));
                stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n").await.unwrap();
                let mut ping = [0; 6];
                stream.read_exact(&mut ping).await.unwrap();
                assert_eq!(ping, [0x89, 0x80, 1, 2, 3, 4]);
                stream.write_all(&[0x8a, 0]).await.unwrap();
            } else {
                assert!(request.starts_with("GET /health "));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect").await.unwrap();
            }
        }
    });
    let client = || {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
    };
    let websocket = |client: &reqwest::Client| {
        client
            .get(format!("http://{address}/ws"))
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
    };
    let before = client();
    assert_eq!(
        before
            .get(format!("http://{address}/health"))
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
    assert_eq!(websocket(&before).send().await.unwrap().status(), 502);
    prepare_inherited_proxy();
    assert_eq!(std::env::var("http_proxy").unwrap(), proxy_url);
    assert_eq!(std::env::var("https_proxy").unwrap(), proxy_url);
    for key in ["no_proxy", "NO_PROXY"] {
        assert!(std::env::var(key)
            .unwrap()
            .split(',')
            .any(|entry| entry == "corp.example"));
    }
    let after = client();
    assert_eq!(
        after
            .get(format!("http://{address}/health"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "direct"
    );
    let response = websocket(&after).send().await.unwrap();
    assert_eq!(
        response.status(),
        101,
        "loopback WebSocket handshake must bypass the inherited proxy"
    );
    let mut socket = response.upgrade().await.unwrap();
    socket.write_all(&[0x89, 0x80, 1, 2, 3, 4]).await.unwrap();
    let mut pong = [0; 2];
    tokio::time::timeout(Duration::from_secs(3), socket.read_exact(&mut pong))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pong, [0x8a, 0]);
    assert_eq!(
        after
            .get("http://dsh-proxy-test.invalid/remote")
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
    assert!(after
        .get("https://dsh-proxy-test.invalid/remote")
        .send()
        .await
        .is_err());
    let requests = tokio::time::timeout(Duration::from_secs(3), recording_proxy)
        .await
        .unwrap()
        .unwrap();
    assert!(requests[0].starts_with(&format!("GET http://{address}/health HTTP/1.1\r\n")));
    assert!(requests[1].starts_with(&format!("GET http://{address}/ws HTTP/1.1\r\n")));
    assert!(requests[2].starts_with("GET http://dsh-proxy-test.invalid/remote HTTP/1.1\r\n"));
    assert!(requests[3].starts_with("CONNECT dsh-proxy-test.invalid:443 HTTP/1.1\r\n"));
    tokio::time::timeout(Duration::from_secs(3), local_server)
        .await
        .unwrap()
        .unwrap();
    println!("INHERITED_PROXY_VERIFIED");
}

#[test]
fn merge_no_proxy_appends_inherited_entries_without_duplicates() {
    assert_eq!(merge_no_proxy(""), CHILD_NO_PROXY);

    let merged = merge_no_proxy(" .corp.example ,localhost,, 10.0.0.0/8 ");
    let entries = merged.split(',').collect::<Vec<_>>();
    assert!(entries.contains(&"corp.example"));
    assert!(entries.contains(&".corp.example"));
    assert!(entries.contains(&"10.0.0.0/8"));
    assert_eq!(
        entries
            .iter()
            .filter(|entry| **entry == "localhost")
            .count(),
        1
    );
    assert!(!entries.contains(&"127.0.0.1-127.255.255.255"));
    assert!(!entries.contains(&""));
}

/// 用户条目的写法展开：同一个域名给两种形式，两种形式的并集在每个消费者那里
/// 都是「这个域名和它的所有子域」。
#[test]
fn a_user_entry_is_written_in_both_forms() {
    assert_eq!(
        expand_bypass_entry(".corp.example"),
        vec!["corp.example".to_string(), ".corp.example".to_string()]
    );
    assert_eq!(
        expand_bypass_entry("*.corp.example"),
        vec!["corp.example".to_string(), ".corp.example".to_string()]
    );
    assert_eq!(
        expand_bypass_entry(" corp.example "),
        vec!["corp.example".to_string(), ".corp.example".to_string()]
    );
    assert_eq!(expand_bypass_entry("10.0.0.0/8"), vec!["10.0.0.0/8".to_string()]);
    assert_eq!(expand_bypass_entry("127.0.0.1"), vec!["127.0.0.1".to_string()]);
    assert_eq!(expand_bypass_entry("*"), vec!["*".to_string()]);
    assert!(expand_bypass_entry(".").is_empty());
    assert!(expand_bypass_entry("").is_empty());
}

#[tokio::test]
async fn socks5h_resolves_the_destination_at_the_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 5);
        let count = stream.read_u8().await.unwrap();
        let mut methods = vec![0; count as usize];
        stream.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&0));
        stream.write_all(&[5, 0]).await.unwrap();
        let mut command = [0; 4];
        stream.read_exact(&mut command).await.unwrap();
        assert_eq!(command, [5, 1, 0, 3]);
        let length = stream.read_u8().await.unwrap();
        let mut host = vec![0; length as usize];
        stream.read_exact(&mut host).await.unwrap();
        assert_eq!(host, b"dsh-proxy-test.invalid");
        assert_eq!(stream.read_u16().await.unwrap(), 80);
        stream
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let request = read_headers(&mut stream).await;
        assert!(request.starts_with("GET /resource HTTP/1.1\r\n"));
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nproxied",
            )
            .await
            .unwrap();
    });
    let client = client_builder(&format!("socks5h://{address}"))
        .unwrap()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get("http://dsh-proxy-test.invalid/resource")
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "proxied");
    tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn test_reports_success_through_the_configured_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
        request
    });
    let result = test(
        &format!("http://{address}"),
        "http://dsh-proxy-test.invalid/releases.atom",
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(result.ok);
    assert_eq!(result.reason, None);
    assert_eq!(result.status, Some(200));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
            .await
            .unwrap()
            .unwrap()
            .starts_with("GET http://dsh-proxy-test.invalid/releases.atom HTTP/1.1\r\n")
    );
}

#[tokio::test]
async fn test_reports_connect_failure_for_an_unreachable_proxy() {
    let result = test(
        "http://127.0.0.1:1",
        "http://dsh-proxy-test.invalid/releases.atom",
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(!result.ok);
    assert_eq!(result.reason.as_deref(), Some("connect"));
    assert_eq!(result.status, None);
}

#[tokio::test]
async fn test_reports_timeout_when_the_proxy_never_answers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stalled = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    });
    let result = test(
        &format!("http://{address}"),
        "http://dsh-proxy-test.invalid/releases.atom",
        std::time::Duration::from_millis(500),
    )
    .await;
    assert!(!result.ok);
    assert_eq!(result.reason.as_deref(), Some("timeout"));
    stalled.abort();
}

#[tokio::test]
async fn test_reports_unexpected_status_from_the_target() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
    });
    let result = test(
        &format!("http://{address}"),
        "http://dsh-proxy-test.invalid/releases.atom",
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(!result.ok);
    assert_eq!(result.reason.as_deref(), Some("status"));
    assert_eq!(result.status, Some(403));
    tokio::time::timeout(std::time::Duration::from_secs(3), proxy)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn test_reports_invalid_proxy_addresses_without_echoing_credentials() {
    let result = test(
        "http://user:secret@proxy.example/path",
        "http://dsh-proxy-test.invalid/releases.atom",
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(!result.ok);
    assert_eq!(result.reason.as_deref(), Some("invalid"));
    assert!(!format!("{result:?}").contains("secret"));
}

#[tokio::test]
async fn test_treats_an_empty_proxy_as_a_direct_connection() {
    // 空代理 = 直连，目标必须走回环，否则会撞上运营商的 NXDOMAIN 劫持页面。
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let result = test(
        "",
        &format!("http://{address}/releases.atom"),
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(!result.ok, "{result:?}");
    assert!(
        matches!(
            result.reason.as_deref(),
            Some("connect" | "timeout" | "request")
        ),
        "{result:?}"
    );
}

#[test]
fn http_client_cache_key_distinguishes_proxy_and_timeout() {
    let base = HttpClientConfig {
        user_agent: "deepseek-harness-desktop",
        timeout: Some(Duration::from_secs(15)),
        connect_timeout: None,
        read_timeout: None,
    };
    let k1 = HttpClientCacheKey {
        proxy_url: String::new(),
        bypass: "localhost".into(),
        config: base.clone(),
    };
    let k2 = HttpClientCacheKey {
        proxy_url: "http://127.0.0.1:7890/".into(),
        bypass: "localhost".into(),
        config: base.clone(),
    };
    let k3 = HttpClientCacheKey {
        proxy_url: String::new(),
        bypass: "localhost".into(),
        config: HttpClientConfig {
            timeout: Some(Duration::from_secs(5)),
            ..base
        },
    };
    assert_ne!(k1, k2);
    assert_ne!(k1, k3);
}
