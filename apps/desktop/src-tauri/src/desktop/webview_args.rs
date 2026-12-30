/// WebView2 只有在应用没有自己命名浏览器参数时才读 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`，
/// 而 wry 总会自己命名（默认带 msWebOOUI 等 disable-features），环境变量里的 CDP 端口因此
/// 被丢掉。这里把环境变量里的参数并进应用自己的参数，WebView2 的远端调试端口才真的生效。
#[cfg(windows)]
const ENV_KEY: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";

const DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

const BLOCKED_FLAG_PREFIXES: &[&str] = &[
    "--disable-web-security",
    "--allow-running-insecure-content",
    "--no-sandbox",
    "--disable-site-isolation-trials",
];

fn is_blocked_flag(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    BLOCKED_FLAG_PREFIXES
        .iter()
        .any(|prefix| lower == *prefix || lower.starts_with(&format!("{prefix}=")))
}

pub fn merged(extra: Option<&str>) -> Option<String> {
    let raw = extra.map(str::trim).filter(|value| !value.is_empty())?;
    let filtered: Vec<&str> = raw
        .split_whitespace()
        .filter(|token| !is_blocked_flag(token))
        .collect();
    if filtered.is_empty() {
        return Some(DEFAULT_ARGS.to_string());
    }
    Some(format!("{DEFAULT_ARGS} {}", filtered.join(" ")))
}

pub fn from_env() -> Option<String> {
    #[cfg(windows)]
    {
        let value = std::env::var(ENV_KEY).ok();
        merged(value.as_deref())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::merged;

    #[test]
    fn merges_env_args_onto_wry_defaults() {
        assert_eq!(
            merged(Some("  --remote-debugging-port=1234 ")),
            Some(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --remote-debugging-port=1234"
                    .to_string()
            )
        );
    }

    #[test]
    fn drops_empty_env_args() {
        assert_eq!(merged(None), None);
        assert_eq!(merged(Some("   ")), None);
    }

    #[test]
    fn strips_dangerous_security_bypass_flags() {
        assert_eq!(
            merged(Some("--disable-web-security --no-sandbox --remote-debugging-port=9222")),
            Some(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --remote-debugging-port=9222"
                    .to_string()
            )
        );
        assert_eq!(merged(Some("--disable-web-security")), Some(super::DEFAULT_ARGS.to_string()));
    }
}