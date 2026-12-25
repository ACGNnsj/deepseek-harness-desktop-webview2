//! 纯 Rust 插件异常修复核心：日志特征提取、归属解析、离线卸载与 Cordis 补丁 YAML 处理。

pub mod extract;
pub mod ownership;
pub mod patch;
pub mod uninstall;

use extract::{
    classify_reason, extract_duplicate_loader_entry, extract_plugin_refs, extract_slot_conflict,
};
use ownership::resolve_recovery_plugins;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::LazyLock;

pub use uninstall::{
    patch_entry_targets, remove_plugin_dir, remove_plugin_from_manifest, strip_cordis_patch_for,
};

/// 启动失败时前端读到的日志行（已清洗 ANSI），序列化给前端（camelCase）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginRecoveryInfo {
    /// 定位到的插件 id（npm 包名），可能为空（未定位到具体插件）
    pub plugins: Vec<String>,
    /// 失败原因判别键：duplicate_route / duplicate_loader_entry / cannot_resolve_bundle /
    /// no_dsh_bundle / slot_conflict / version_incompatible / load_failed / runtime / unknown
    pub reason: String,
    /// 动态详情（如冲突的路由 / 槽位 / 服务组件 id），用于 I18n 插值
    pub detail: String,
    /// 原始错误信息（技术详情查看）
    pub raw_error: String,
}


/// 前端监听的事件名：需要弹出插件异常修复界面时推送。
pub const RECOVERY_REQUIRED_EVENT: &str = "plugin-recovery-required";

/// 真正不可被「修复卸载」删除的核心 bundle / 官方包。
///
/// `dshmarket`（插件市场）虽然列在预设清单里，但它本身是第三方插件（npm 包
/// `dshmarket`，来源 `dsh-market/dsh-market`），不是核心/官方包，必须允许用户
/// 卸载。若把它列入保护名单，用户从插件面板点「卸载」时，`dsh plugin remove`
/// 因 dshmarket 属于 in-box bundle（`pnpm remove` 不动它）会返回成功但插件仍在，
/// 桌面端又因 protection 跳过离线卸载兜底，最终「提示成功但插件仍在」。
///
/// `@deepseek-ai/dsh-base` / `@deepseek-ai/dsh-web-app` 等核心包都被
/// `@deepseek-ai/` 前缀覆盖，无需逐个点名。
pub fn is_core_package(name: &str) -> bool {
    name.starts_with("@deepseek-ai/")
}

/// 是否为合法的 npm 包名（可带 scope）。用于过滤日志里提取到的候选引用。
pub fn is_package_name(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.contains(':') || s.chars().any(|c| c.is_whitespace()) {
        return false;
    }

    let (scope, name) = if let Some((scope, name)) = s.split_once('/') {
        // scoped 包名必须恰好只有一层 scope/name，不能把多个路径片段带入 join。
        if !s.starts_with('@') || name.is_empty() || name.contains('/') {
            return false;
        }
        (Some(scope), name)
    } else {
        if s.starts_with('@') {
            return false;
        }
        (None, s)
    };

    fn valid_component(component: &str, is_scope: bool) -> bool {
        let component = if is_scope {
            component.strip_prefix('@').unwrap_or(component)
        } else {
            component
        };
        !component.is_empty()
            && component != "."
            && component != ".."
            && !component.starts_with('.')
            && !component.ends_with('.')
            && !component.starts_with("..")
            && !component.ends_with("..")
            && component
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
    }

    if scope.is_some_and(|scope| !valid_component(scope, true)) {
        return false;
    }
    valid_component(name, false)
}

/// 是否是可行动的第三方插件引用（排除核心包与 @deepseek-ai 官方包）。
pub fn is_actionable_plugin_ref(s: &str) -> bool {
    is_package_name(s) && !is_core_package(s.trim())
}

/// dsh 版本兼容性拒绝里的一条记录（[[`incompatible_versions`]] 的解析结果）。
///
/// 授权（`dsh plugin allow-version`）只认**精确**的包名 + 版本 + 运行时版本三元组，
/// 因此三者都必须原样带出，前端据此逐项向用户确认风险后再授权。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct IncompatibleVersion {
    /// `package.json` 的包名（scoped 包含 `@scope/` 前缀）
    pub name: String,
    pub version: String,
    /// 被拒时所处的 dsh 运行时精确版本：授权必须与它完全一致，否则 dsh 拒绝写入
    pub runtime_version: String,
}

/// 从安装失败输出里提取版本兼容性拒绝条目。
///
/// dsh 在 pnpm 之前核对每个待装插件声明的 DSH peer 依赖，未授权精确版本时整批拒绝
/// （不下载、不构建），输出里逐条印出
/// `Plugin <包名>@<版本> is incompatible with dsh <运行时版本>: peerDependencies …`。
/// 这是唯一同时给出三者（可授权键）的地方：`pick_error_message` 的行标记过滤会把它
/// 并进一大段纯文本，用户只能自己从中抄出版本去敲 CLI。解析失败一律返回空——空结果
/// 只是退回原来的「安装失败」展示，绝不误报成可授权项。
pub fn incompatible_versions(output: &str) -> Vec<IncompatibleVersion> {
    let mut found: Vec<IncompatibleVersion> = Vec::new();
    for line in output.split('\n') {
        let stripped = strip_ansi(line);
        // 第一条警告与 `dsh: installation rejected: ` 同处一行（dsh 用同一个模板拼出
        // 整段拒绝说明），因此只能在行内定位而不能要求行首匹配；后续条目各自成行。
        let Some(start) = stripped.find("Plugin ") else {
            continue;
        };
        let Some((key, rest)) = stripped[start + "Plugin ".len()..].split_once(" is incompatible with dsh ")
        else {
            continue;
        };
        // 版本号自身不含 `@`，按最后一个 `@` 切开包名与版本（scoped 包名以 `@` 开头）
        let Some((name, version)) = key.rsplit_once('@') else {
            continue;
        };
        let runtime_version = rest.split(':').next().unwrap_or_default().trim();
        // 运行时版本必须以数字开头：这样即使后续文案改用别的分隔符，也不会把
        // 冒号后的说明文字当成版本号带进授权命令
        if name.is_empty()
            || version.is_empty()
            || !runtime_version.starts_with(|c: char| c.is_ascii_digit())
        {
            continue;
        }
        let entry = IncompatibleVersion {
            name: name.to_string(),
            version: version.to_string(),
            runtime_version: runtime_version.to_string(),
        };
        if !found.contains(&entry) {
            found.push(entry);
        }
    }
    found
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next(); // '['
            while let Some(&n) = chars.peek() {
                if n.is_ascii_digit() || n == ';' {
                    chars.next();
                } else {
                    break;
                }
            }
            if chars.peek() == Some(&'m') {
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn detect_at(profile: &std::path::Path, text: &str) -> PluginRecoveryInfo {
    let versions = extract::version_refusals(text);
    if !versions.is_empty() {
        let errors = versions
            .iter()
            .map(|v| {
                format!(
                    "Plugin {}@{} is incompatible with dsh {}",
                    v.name, v.version, v.runtime_version
                )
            })
            .collect::<Vec<_>>();
        return PluginRecoveryInfo {
            plugins: ownership::version_targets(profile, &versions),
            reason: "version_incompatible".into(),
            detail: String::new(),
            raw_error: errors.join("\n").chars().take(2000).collect(),
        };
    }
    let refs = extract_plugin_refs(text);
    let duplicate_entry = extract_duplicate_loader_entry(text);
    let slot_conflict = extract_slot_conflict(text);
    let (reason, detail) = classify_reason(text);
    let plugins = resolve_recovery_plugins(
        profile,
        &refs,
        duplicate_entry.as_deref(),
        slot_conflict.as_deref(),
    );
    let raw_error = refs_text(text);
    PluginRecoveryInfo {
        plugins,
        reason,
        detail,
        raw_error,
    }
}

pub fn refs_text(text: &str) -> String {
    static MARKER_ANY: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)error|duplicate|fatal|panic|throw|failed|exception|✖").expect("literal")
    });
    let mut err_lines: Vec<&str> = text
        .lines()
        .filter(|l| MARKER_ANY.is_match(l))
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if err_lines.is_empty() {
        let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let start = tail.len().saturating_sub(8);
        err_lines = tail[start..].to_vec();
    }
    let joined = err_lines.join("\n");
    joined.chars().take(2000).collect()
}

/// 离线卸载的纯文件系统部分（不含 AppHandle 侧的错误状态清理）。
pub fn uninstall_at(profile: &Path, id: &str) -> Result<(), String> {
    if !is_actionable_plugin_ref(id) {
        return Err(format!(
            "PLUGIN_RECOVERY_REFUSED: refusing to remove core/official package {id}"
        ));
    }
    let manifest_path = profile.join("package.json");
    if !manifest_path.exists() {
        return Err("PLUGIN_RECOVERY_NO_MANIFEST: profile package.json missing".to_string());
    }
    let content = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("PLUGIN_RECOVERY_READ: {e}"))?;
    let mut manifest: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("PLUGIN_RECOVERY_PARSE: {e}"))?;
    strip_cordis_patch_for(profile, id)?;
    let modified = remove_plugin_from_manifest(&mut manifest, id);
    if modified {
        let rendered = serde_json::to_string_pretty(&manifest)
            .map_err(|e| format!("PLUGIN_RECOVERY_RENDER: {e}"))?;
        std::fs::write(&manifest_path, format!("{rendered}\n"))
            .map_err(|e| format!("PLUGIN_RECOVERY_WRITE: {e}"))?;
        log::info!("Recovery uninstall removed plugin {id} from profile manifest");
    }
    remove_plugin_dir(profile, id);
    if let Err(e) = std::fs::remove_file(profile.join("pnpm-lock.yaml"))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("failed to remove pnpm-lock.yaml during recovery: {e}");
    }
    Ok(())
}
