use crate::app_services::{RuntimeCaches};
use crate::{AppHandle};
use std::collections::HashMap;
use std::path::Path;

use reqwest::{ClientBuilder, NoProxy, Proxy, Url};
use std::time::{Duration, Instant};
use tauri::{ Runtime};

pub fn normalize_proxy_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    let invalid = || {
        "PROXY_INVALID: use an HTTP, HTTPS, SOCKS5 or SOCKS5H proxy URL without a path, query or fragment".to_string()
    };
    if !value.contains("://") || value.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    let url = Url::parse(value).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
        || url.host_str().is_none()
        || url.port() == Some(0)
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Proxy::all(url.as_str()).map_err(|_| invalid())?;
    Ok(url.to_string())
}

/// 共享 HTTP 客户端的配置维度（作为连接池缓存键的一部分）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HttpClientConfig {
    pub user_agent: &'static str,
    pub timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
    pub read_timeout: Option<Duration>,
}

/// 共享 HTTP 客户端缓存键：按代理地址、绕过列表与客户端超时/UA 参数区分。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HttpClientCacheKey {
    proxy_url: String,
    bypass: String,
    config: HttpClientConfig,
}

const HTTP_CLIENT_CACHE_LIMIT: usize = 16;


/// 返回按 `(proxy_url, no_proxy, config)` 缓存的共享 `reqwest::Client`，
/// 复用底层连接池、HTTP/2 多路复用、TLS 会话与系统根证书加载结果。
pub fn http_client<R: Runtime>(
    app: &AppHandle<R>,
    config: HttpClientConfig,
) -> Result<reqwest::Client, String> {
    let proxy_url = super::get_store_dat_setting(app).proxy_url;
    http_client_for_proxy(app, &proxy_url, config)
}

pub(crate) fn http_client_for_proxy<R: Runtime>(
    app: &AppHandle<R>,
    proxy_url: &str,
    config: HttpClientConfig,
) -> Result<reqwest::Client, String> {
    let normalized = normalize_proxy_url(proxy_url)?;
    let bypass = rust_no_proxy();
    let key = HttpClientCacheKey {
        proxy_url: normalized.clone(),
        bypass: bypass.clone(),
        config: config.clone(),
    };
    let services = crate::app_services::ensure_services(app);
    if let Some(client) = services
        .caches
        .http_clients
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(client);
    }

    let mut builder = client_builder_with_bypass(&normalized, &bypass)?;
    if !config.user_agent.is_empty() {
        builder = builder.user_agent(config.user_agent);
    }
    if let Some(timeout) = config.timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(connect_timeout) = config.connect_timeout {
        builder = builder.connect_timeout(connect_timeout);
    }
    if let Some(read_timeout) = config.read_timeout {
        builder = builder.read_timeout(read_timeout);
    }
    let client = builder.build().map_err(|error| error.to_string())?;

    let mut cache = services
        .caches
        .http_clients
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= HTTP_CLIENT_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(key, client.clone());
    Ok(client)
}

pub(crate) fn client_builder(value: &str) -> Result<ClientBuilder, String> {
    client_builder_with_bypass(value, &rust_no_proxy())
}

/// 带指定绕过列表的客户端构造。
///
/// 绕过列表与下发给核心/子进程的那份同源：同一批回环条目、同一批用户例外
/// （issue #1542 的 no_proxy 对齐）。
///
/// 两侧只承诺同一类写法：**主机名与域名后缀**。其余写法各消费者各认各的，
/// 这里不替它们统一：端口条目只有核心与 undici 认，`reqwest` 不认；CIDR 只有
/// `reqwest` 认，且只对 IP 字面量的目标生效（按主机名访问时匹配不上）；
/// 空白分隔只有核心与 undici 认，`reqwest` 只按逗号切。
fn client_builder_with_bypass(value: &str, bypass: &str) -> Result<ClientBuilder, String> {
    let url = normalize_proxy_url(value)?;
    let builder = reqwest::Client::builder();
    if url.is_empty() {
        return Ok(builder);
    }
    // `NO_PROXY=*` 的语义是「全部直连」：核心侧按此判定，这里必须一样，
    // 否则桌面会照旧把请求发给代理，而核心直连，两侧行为分裂。
    if no_proxy_disables_proxy(bypass) {
        return Ok(builder.no_proxy());
    }
    let proxy = Proxy::all(&url)
        .map_err(|_| "PROXY_INVALID: unsupported proxy URL".to_string())?
        .no_proxy(NoProxy::from_string(bypass));
    Ok(builder.no_proxy().proxy(proxy))
}

/// 代理连通性测试结果（`reason` 是固定的失败分类，不含任何原始错误文本）。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]
pub struct ProxyTestResult {
    pub ok: bool,
    pub reason: Option<String>,
    pub status: Option<u16>,
    pub latency_ms: u64,
}

/// 用给定代理向 `target` 发一次真实请求，只读响应头，用于判断配置是否可用。
pub async fn test(proxy_url: &str, target: &str, timeout: Duration) -> ProxyTestResult {
    let started = Instant::now();
    let failed = |reason: &str, status: Option<u16>| ProxyTestResult {
        ok: false,
        reason: Some(reason.to_string()),
        status,
        latency_ms: started.elapsed().as_millis() as u64,
    };
    let builder = match client_builder(proxy_url) {
        Ok(builder) => builder,
        Err(error) => {
            log::warn!("PROXY_TEST: invalid proxy setting: {error}");
            return failed("invalid", None);
        }
    };
    let client = match builder
        .user_agent("deepseek-harness-desktop")
        .timeout(timeout)
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            log::warn!("PROXY_TEST: client build failed: {error}");
            return failed("request", None);
        }
    };
    let response = match client.get(target).send().await {
        Ok(response) => response,
        Err(error) => {
            let reason = if error.is_timeout() {
                "timeout"
            } else if error.is_connect() {
                "connect"
            } else {
                "request"
            };
            log::warn!("PROXY_TEST: request failed ({reason})");
            return failed(reason, None);
        }
    };
    let status = response.status().as_u16();
    let latency_ms = started.elapsed().as_millis() as u64;
    if response.status().is_success() {
        return ProxyTestResult {
            ok: true,
            reason: None,
            status: Some(status),
            latency_ms,
        };
    }
    log::warn!("PROXY_TEST: unexpected status {status}");
    ProxyTestResult {
        ok: false,
        reason: Some("status".to_string()),
        status: Some(status),
        latency_ms,
    }
}

/// Node 的系统信任库开关：让 Node 用操作系统的 CA 信任库做 TLS 校验，而不是只信
/// 自带的 CA 列表（Node 22.15 起提供，Electron 的 Node 模式同样支持）。
///
/// 桌面端 Rust 侧（reqwest + native-tls）读的本来就是系统信任库，核心侧不读就是
/// 两侧信任不一致：走 TLS 中间人的企业代理时核心报 UNABLE_TO_VERIFY_LEAF_SIGNATURE，
/// 桌面端却正常（issue #1530）。用 Node 自带的开关对齐，语义由 Node 维护，跨平台
/// 不必自行解析 CA 文件。
///
/// 平台差异由 Node 自己吸收（Linux 走 OpenSSL 默认路径、Windows 走 schannel、
/// macOS 走 Security 框架）；本仓库的实测环境是 Linux，Windows/macOS 未实测。
/// 关注点是用户自己装的 CA（企业根证书、代理签发 CA）：它们进系统信任库即可。
pub const NODE_SYSTEM_CA_FLAG: &str = "--use-system-ca";

/// 该 Node 版本是否**认识** [`NODE_SYSTEM_CA_FLAG`]。
///
/// 这个门槛只防“炸”：不认识这个开关时，Node 会以 "bad option" 直接退出，核心根本起不来。
///
/// **给了选项不等于有效果**：开关被接受只说明运行时认得它，不保证它在本平台真的接上了
/// 系统信任库（Node 23.8 认得这个开关，但只有 Windows 与 macOS 接上了实现，在 Linux 等
/// 平台上它就是个空开关）。“认不认”与“有没用”是两件事，后者取决于平台与版本；
/// 探针（直接问运行时）也只能回答前者。要防的是“炸”，不是“未预期行为”。
///
/// 版本沿革（Node 官方发布说明）：
/// - 22.15 起三个平台都支持（Windows #56833、macOS #56599、其余平台 #57009 同期回合）；
/// - 23.8 才引入这个开关，但只接了 Windows 与 macOS；
/// - 23.9 才有其余平台（含 Linux）的实现（#57009）。
///
/// 23.8 在 Linux 上开关会被接受却不生效，因此按平台区分。
pub fn node_supports_system_ca(version: &str) -> bool {
    let Some((major, minor)) = parse_node_version(version) else {
        return false;
    };
    match major {
        22 => minor >= 15,
        23 => match minor {
            8 => cfg!(windows) || cfg!(target_os = "macos"),
            _ => minor >= 9,
        },
        other => other >= 24,
    }
}

/// 该路径的运行时是否认识 [`NODE_SYSTEM_CA_FLAG`]：探测失败或版本未知一律按
/// “不认识”处理——未知开关会让 Node 以 bad option 直接退出，比不信任系统 CA 更糟。
///
/// 给「把开关写进 argv」的调用方用（CLI shim 与插件安装子进程，issue #1731）：它们
/// 的目标进程是自己拉起的运行时，与核心进程共用同一道门槛。
pub fn node_path_supports_system_ca(
    caches: &RuntimeCaches,
    node: &Path,
) -> bool {
    super::runtime::get_node_version_of_path(&caches.node_version_cache, node)
        .is_some_and(|version| node_supports_system_ca(&version))
}

/// 给 NODE_OPTIONS 追加系统信任库开关；已经带有时原样返回。
#[cfg(test)]
pub fn node_options_with_system_ca(existing: &str) -> String {
    if existing
        .split_whitespace()
        .any(|item| item == NODE_SYSTEM_CA_FLAG)
    {
        return existing.to_string();
    }
    let trimmed = existing.trim();
    if trimmed.is_empty() {
        return NODE_SYSTEM_CA_FLAG.to_string();
    }
    format!("{trimmed} {NODE_SYSTEM_CA_FLAG}")
}

/// 解析 Node 版本号的前两段（"24.21.0" → (24, 21)）。
fn parse_node_version(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next()?.trim().parse().ok()?;
    Some((major, minor))
}

/// 给 Node 进程算出带系统信任库开关的 NODE_OPTIONS。
///
/// 运行时不认识该开关时返回 `Err`（调用方记录告警）：未知开关会让 Node 直接以
/// "bad option" 退出，比静默不信任系统 CA 更糟。`existing` 是调用方已有的
/// NODE_OPTIONS；为 `None` 时取进程继承来的那份。
///
/// 与 [`node_supports_system_ca`] 一样，这里只管“会不会炸”：开关被接受并不保证它在本平台
/// 有效果（见该函数的说明）。
#[cfg(test)]
pub fn node_system_ca_options(
    caches: &RuntimeCaches,
    node: &Path,
    existing: Option<&str>,
) -> Result<String, String> {
    let version = super::runtime::get_node_version_of_path(&caches.node_version_cache,
        node).ok_or_else(|| {
        "NODE_VERSION_UNKNOWN: cannot probe the Node runtime version; --use-system-ca not applied"
            .to_string()
    })?;
    if !node_supports_system_ca(&version) {
        return Err(format!(
            "NODE_SYSTEM_CA_UNSUPPORTED: Node {version} does not support --use-system-ca; \
             TLS trust stays on the bundled CA list"
        ));
    }
    let base = existing
        .map(str::to_string)
        .or_else(|| std::env::var("NODE_OPTIONS").ok())
        .unwrap_or_default();
    Ok(node_options_with_system_ca(&base))
}

/// 子进程代理环境（issue #110）：把配置页的代理地址翻译成核心与插件子进程能读的
/// 环境变量。
///
/// 核心（`@deepseek-ai/dsh-http-proxy`）只在启动时读 `http_proxy` / `https_proxy` /
/// `no_proxy` 发布代理策略，并给**它自己** spawn 的子进程补 `NODE_USE_ENV_PROXY`；
/// 桌面端 spawn 的进程不在那条链路上，必须显式下发。
///
/// 只写小写名：核心的读取顺序是小写优先、大写兜底，值相同故不重复写；curl、git、
/// pnpm 同样认小写。`no_proxy` 与 [`client_builder`] 的绕过列表同源（同一批回环
/// 条目），再逐条追加进程已有的 `NO_PROXY` / `no_proxy`（见 [`child_no_proxy`]）。
/// 空值返回空 map：用户没配代理时不注入任何键，子进程照旧继承系统环境。
///
/// SOCKS 值原样下发：curl/git/pnpm 认，Node 侧由核心判为不支持后保持直连（与只配
/// 代理不改代码时一致）。
pub fn proxy_child_env(value: &str) -> HashMap<String, String> {
    let url = match normalize_proxy_url(value) {
        Ok(url) if !url.is_empty() => url,
        _ => return HashMap::new(),
    };
    HashMap::from([
        ("http_proxy".to_string(), url.clone()),
        ("https_proxy".to_string(), url),
        ("no_proxy".to_string(), child_no_proxy()),
    ])
}

// 仅补继承的 HTTP(S) 代理：单独注入 no_proxy 会让 GIO 改选环境 resolver，覆盖系统/PAC 代理。
#[cfg(any(target_os = "linux", test))]
pub(crate) fn prepare_inherited_proxy() {
    if ["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()))
    {
        let bypass = child_no_proxy();
        unsafe { std::env::set_var("no_proxy", &bypass); }
        unsafe { std::env::set_var("NO_PROXY", bypass); }
    }
}

/// 子进程的代理绕过列表：固定回环条目加上进程已有的 `NO_PROXY` / `no_proxy`。
///
/// 追加而不是覆盖：Node 与 curl 都是「命中即绕过」，追加不会让既有例外失效；
/// 小写 `no_proxy` 在 Node 中优先于大写，若直接覆盖，企业内网例外
/// （如 `.corp.example`）就会失效，内网请求被送去代理。两个名字都读、按原样去重。
fn child_no_proxy() -> String {
    let inherited = ["NO_PROXY", "no_proxy"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(",");
    merge_no_proxy(&inherited)
}

/// 桌面 Rust 侧的绕过列表：回环基线加上用户已有的例外。
///
/// 与下发给核心的那份同源（同一批回环条目、同一批用户例外），差异只在形式：
/// `reqwest` 认 CIDR（`127.0.0.0/8` 靠它才覆盖整段回环），核心与 undici 不认，
/// 但核心自己按 `isLoopbackHost` 绕开整段回环，Node 子进程只绕 `127.0.0.1`。
/// 用户例外两边都带上（写法展开，见 [`expand_bypass_entry`]），否则桌面侧会把
/// 本该直连的内网地址送去代理，而核心侧直连。
fn rust_no_proxy() -> String {
    rust_no_proxy_from(&inherited_no_proxy())
}

/// [`rust_no_proxy`] 的纯函数形态：回环基线 + 给定的继承条目。
fn rust_no_proxy_from(inherited: &str) -> String {
    merge_entries(LOOPBACK_NO_PROXY, inherited)
}

/// 进程已有的 `NO_PROXY` / `no_proxy` 条目（两个名字都读，按原样拼接）。
fn inherited_no_proxy() -> String {
    ["NO_PROXY", "no_proxy"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(",")
}

/// 绕过列表是否为「全部直连」（用户写了 `*`）。
fn no_proxy_disables_proxy(list: &str) -> bool {
    list.split(',').any(|entry| entry.trim() == "*")
}

/// 固定回环条目与继承条目合并成一份列表。
///
/// 只保留各消费者都认的写法。「起-止」IPv4 段（`127.0.0.1-127.255.255.255`）曾经
/// 在这里，理由是「Node 认这种区间」——实测不成立：curl、undici、reqwest 都不解析
/// 区间，那条在每个消费者那里都只当一个字面主机名，匹配不到任何东西，已删。
fn merge_no_proxy(inherited: &str) -> String {
    merge_entries(CHILD_NO_PROXY, inherited)
}

/// 按基线 + 继承条目合并出一份绕过列表（去重、保持顺序）。
///
/// 继承条目先展开成各消费者都认的写法（见 [`expand_bypass_entry`]），基线条目原样保留。
fn merge_entries(base: &str, inherited: &str) -> String {
    let mut entries = base.split(',').map(str::to_string).collect::<Vec<_>>();
    for entry in inherited.split(',') {
        for form in expand_bypass_entry(entry) {
            if !entries.contains(&form) {
                entries.push(form);
            }
        }
    }
    entries.join(",")
}

/// 把一条用户例外展开成各消费者都认的写法。
///
/// 同一个域名给两种形式：裸的 `corp.example` 与带点的 `.corp.example`。各消费者
/// 的匹配规则不同，但两种形式的并集在每一家里都是「这个域名和它的所有子域」：
///
/// - 核心（`bypassesProxy`）：两种写法都含顶级域与子域；
/// - `reqwest`：两种写法都含顶级域与子域；
/// - curl：两种写法都含顶级域与子域；
/// - undici 7/8：两种写法都含顶级域与子域；
/// - undici 6（Node 22 内建）：裸写法只匹顶级域、带点写法只匹子域——两种一起
///   给才等于「顶级域 + 子域」，只给一种就少覆盖一半。
///
/// 所以两种都写进列表，而不是挑一种：挑一种必然有一家少覆盖。`*.` 前缀同样
/// 展开成这两种写法（核心把它当成「这个域名」，`reqwest` 根本不认这种写法，
/// undici 6/7 只把它当成「子域」）。
///
/// IP、网段与端口条目不展开：它们不是域名，加个前导点只会变成另一个匹配不到
/// 的字面量。
fn expand_bypass_entry(entry: &str) -> Vec<String> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed == "*" {
        return vec![trimmed.to_string()];
    }
    let host = trimmed
        .strip_prefix("*.")
        .or_else(|| trimmed.strip_prefix('.'))
        .unwrap_or(trimmed);
    if host.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![host.to_string()];
    if host.chars().any(char::is_alphabetic) {
        forms.push(format!(".{host}"));
    }
    forms
}

/// 桌面 Rust 侧的固定回环条目：与下发给核心的那份同源。
///
/// `127.0.0.0/8` 只有 `reqwest` 认（它按网段判断），但它正是桌面访问核心服务
/// （`http://127.0.0.1:3080`，IP 字面量）时唯一能覆盖整段回环的写法。
const LOOPBACK_NO_PROXY: &str = "localhost,.localhost,127.0.0.1,127.0.0.0/8,::1,[::1]";

/// 子进程代理绕过列表的固定部分：回环地址与 [`client_builder`] 的约定保持一致。
const CHILD_NO_PROXY: &str = "localhost,.localhost,127.0.0.1,127.0.0.0/8,::1,[::1]";

#[cfg(test)]
mod tests;
