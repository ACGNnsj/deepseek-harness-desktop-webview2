//! IPC 命令的结构化错误：`bridge` 下全部 JSON 命令共用，前端 `unwrapIpc` 据此抛出 `IpcCommandError`。
//!
//! `message` 保留原始字符串（含 `CODE:` 前缀），兼容仍按文案匹配的旧调用点；
//! `code` 与 `detail` 供前端精确分支，避免再对字符串切前缀后 `JSON.parse`。

use serde::Serialize;

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
    pub detail: Option<serde_json::Value>,
}

/// 读取行首的 `UPPER_SNAKE:` 前缀（如 `PLUGIN_UPDATE_FAILED:`），返回错误码与剩余文本。
fn leading_code(raw: &str) -> Option<(String, &str)> {
    let rest = raw.trim_start();
    let colon = rest.find(':')?;
    let candidate = &rest[..colon];
    if !candidate.is_empty()
        && candidate.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && candidate.bytes().any(|b| b.is_ascii_uppercase())
    {
        Some((candidate.to_string(), &rest[colon + 1..]))
    }
    else {
        None
    }
}

/// 连续拆掉包装前缀（如 `INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_POLICY_BLOCKED: [...]`），
/// 以最内层的业务错误码为准，与前端 `err.code === 'PLUGIN_POLICY_BLOCKED'` 对齐。
fn split_first_code(raw: &str) -> Option<(String, &str)> {
    let mut current = raw;
    let mut code = None;
    while let Some((inner, rest)) = leading_code(current) {
        code = Some(inner);
        current = rest;
    }
    code.map(|code| (code, current))
}

fn parse_detail(rest: &str) -> Option<serde_json::Value> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return Some(value);
    }
    None
}

/// `update_failure_payload` 会把最多 4 条 `CODE: <json>` 以换行拼接，
/// 此时归并成 { CODE: <json>, ... }，前端可按 code 直接取结构化载荷。
fn parse_lines(raw: &str) -> Option<serde_json::Value> {
    let mut map = serde_json::Map::new();
    for line in raw.lines() {
        if let Some((code, payload)) = split_first_code(line)
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(payload.trim())
        {
            map.insert(code, value);
        }
    }
    (!map.is_empty()).then_some(serde_json::Value::Object(map))
}

impl IpcError {
    /// 拆分传统字符串错误：首个 `UPPER_SNAKE:` 前缀作为 `code`，
    /// 其后若为合法 JSON（或换行拼接的多条 `CODE: <json>`）则放入 `detail`。
    pub fn from_legacy(raw: String) -> Self {
        let Some((code, rest)) = split_first_code(&raw) else {
            return Self {
                code: "UNKNOWN".to_string(),
                message: raw,
                detail: None,
            };
        };
        match parse_detail(rest).or_else(|| parse_lines(&raw)) {
            Some(detail) => Self::with_detail(code, raw, detail),
            None => Self {
                code,
                message: raw,
                detail: None,
            },
        }
    }

    /// 直接构造带结构化载荷的错误。
    pub fn with_detail(
        code: impl Into<String>,
        message: impl Into<String>,
        detail: serde_json::Value,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            detail: Some(detail),
        }
    }
}

impl From<String> for IpcError {
    fn from(raw: String) -> Self {
        Self::from_legacy(raw)
    }
}

impl From<&str> for IpcError {
    fn from(raw: &str) -> Self {
        Self::from_legacy(raw.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_code_and_json_detail() {
        let err = IpcError::from_legacy(
            r#"PLUGIN_UPDATE_NO_CHANGE: [{"name":"dsh-a","retryable":false}]"#.to_string(),
        );
        assert_eq!(err.code, "PLUGIN_UPDATE_NO_CHANGE");
        assert_eq!(err.detail.unwrap()[0]["name"], "dsh-a");
    }

    #[test]
    fn parses_multiline_failure_payload() {
        let err = IpcError::from_legacy(
            "PLUGIN_UPDATE_NO_CHANGE: [{\"name\":\"a\"}]\nPLUGIN_UPDATE_FAILED: [{\"name\":\"b\",\"message\":\"boom\"}]"
                .to_string(),
        );
        assert_eq!(err.code, "PLUGIN_UPDATE_NO_CHANGE");
        let detail = err.detail.unwrap();
        assert_eq!(detail["PLUGIN_UPDATE_NO_CHANGE"][0]["name"], "a");
        assert_eq!(detail["PLUGIN_UPDATE_FAILED"][0]["message"], "boom");
    }

    #[test]
    fn wraps_legacy_prefix_and_falls_back_to_unknown() {
        let err = IpcError::from_legacy(
            "INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_VERSION_INCOMPATIBLE: [{\"name\":\"a\"}]"
                .to_string(),
        );
        assert_eq!(err.code, "PLUGIN_VERSION_INCOMPATIBLE");
        assert_eq!(err.detail.unwrap()[0]["name"], "a");
        let unknown = IpcError::from_legacy("plain failure".to_string());
        assert_eq!(unknown.code, "UNKNOWN");
        assert!(unknown.detail.is_none());
    }

    #[test]
    fn unwraps_internal_plugin_install_wrapper_code() {
        let err = IpcError::from_legacy(
            r#"INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_POLICY_BLOCKED: [{"name":"dsh-x","version":"1.0.0"}]"#
                .to_string(),
        );
        assert_eq!(err.code, "PLUGIN_POLICY_BLOCKED");
        assert_eq!(err.detail.unwrap()[0]["name"], "dsh-x");
    }
}
