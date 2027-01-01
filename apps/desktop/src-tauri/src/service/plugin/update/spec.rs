use serde_json::Value;
use crate::AppHandle;
use crate::service::workflow::instances::ProfileCtx;
use semver::Version as Semver;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

use super::super::installed::profile_dir;

/// 依赖的「生效 spec」：`catalog:` / `catalog:<name>` 换成 `pnpm-workspace.yaml` 里
/// catalog 条目的真实 spec，其余原样返回。
///
/// 必须换：档案里的 catalog 依赖一律写成 `catalog:`，不换就会被当成 registry 依赖
/// ——条目指向 git 提交的插件（如 `github:owner/repo#<sha>`）会被拿去和 npm 的
/// latest 版本比较（既可能误报有更新，也可能漏报 git 新提交），并且
/// [`read_locked_commits`] 认不出仓库、拿不到该依赖的锁定提交，缓存键也随之失真。
/// 条目缺失或文件不可读/损坏时返回原 spec：宁可保持现状也不猜。
pub(super) fn effective_spec(profile: &Path, id: &str, spec: &str) -> String {
    catalog_spec(profile, id, spec).unwrap_or_else(|| spec.to_string())
}

/// 取 `pnpm-workspace.yaml` 中 catalog 条目的 spec。
///
/// `spec` 形如 `catalog:`（默认 catalog，对应文件里的 `catalog` 表）或
/// `catalog:<name>`（命名 catalog，对应 `catalogs.<name>`）。非 catalog spec、
/// 条目缺失、文件不可读或结构不符时返回 `None`。
pub(super) fn catalog_spec(profile: &Path, id: &str, spec: &str) -> Option<String> {
    let name = spec.strip_prefix("catalog:")?;
    let text = std::fs::read_to_string(profile.join("pnpm-workspace.yaml")).ok()?;
    let workspace: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).ok()?;
    let entries = if name.is_empty() {
        workspace.get("catalog")?
    } else {
        workspace.get("catalogs")?.get(name)?
    };
    entries.get(id)?.as_str().map(String::from)
}

/// 当前档案的直接依赖（id → 生效 spec）。读取失败返回空表（不阻断整体判定）。
pub(super) fn read_specs(ctx: &ProfileCtx, app_handle: &AppHandle) -> HashMap<String, String> {
    let dir = profile_dir(app_handle, ctx.profile());
    let Ok(content) = std::fs::read_to_string(dir.join("package.json")) else {
        return HashMap::new();
    };
    let Ok(manifest) = serde_json::from_str::<Value>(&content) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(deps) = manifest.get("dependencies").and_then(Value::as_object) {
        for (name, spec) in deps {
            if let Some(s) = spec.as_str() {
                out.insert(name.clone(), effective_spec(&dir, name, s));
            }
        }
    }
    out
}

/// 从 pnpm-lock.yaml 的当前 importer 中提取「直接依赖 id → 提交 SHA」映射。
///
/// 必须经 importer 归属，不能全局扫描 codeload URL：同一 GitHub 仓库可被
/// 多个直接/传递依赖锁到不同提交，全局「后写覆盖」会把缓存绑到错误提交。
pub(super) fn read_locked_commits(profile: &Path, specs: &HashMap<String, String>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(text) = std::fs::read_to_string(profile.join("pnpm-lock.yaml")) else {
        return out;
    };
    static CODELOAD_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"codeload\.github\.com/([^/\s]+)/([^/\s]+)/tar\.gz/([0-9a-fA-F]{7,40})")
            .expect("static codeload regex")
    });
    let re = &*CODELOAD_RE;
    let mut has_project_dependencies = false;
    for document in serde_yaml_ng::Deserializer::from_str(&text) {
        let Ok(lockfile) = serde_yaml_ng::Value::deserialize(document) else {
            return HashMap::new();
        };
        let Some(current_importer) = lockfile.get("importers").and_then(|value| value.get("."))
        else {
            continue;
        };
        let Some(dependencies) = current_importer
            .get("dependencies")
            .and_then(serde_yaml_ng::Value::as_mapping)
        else {
            continue;
        };
        if std::mem::replace(&mut has_project_dependencies, true) {
            return HashMap::new();
        }
        for (id, dependency) in dependencies {
            let Some(id) = id.as_str() else {
                continue;
            };
            let Some(version) = dependency
                .get("version")
                .and_then(serde_yaml_ng::Value::as_str)
            else {
                continue;
            };
            let Some(cap) = re.captures(version) else {
                continue;
            };
            let Some(expected_target) = specs.get(id).and_then(|spec| extract_github_target(spec))
            else {
                continue;
            };
            let resolved_repo = format!("{}/{}", &cap[1], &cap[2]);
            if !resolved_repo.eq_ignore_ascii_case(&expected_target.repo) {
                continue;
            }
            out.insert(id.to_string(), cap[3].to_ascii_lowercase());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// spec 解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GitReference {
    Head,
    Named(String),
    /// pnpm `semver:` 范围必须枚举 tag 才能解析；无法可靠解析时禁止猜测 HEAD。
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitHubTarget {
    pub(super) repo: String,
    pub(super) reference: GitReference,
}

/// 从依赖 spec 中提取 GitHub 仓库与显式跟踪目标。
///
/// `#ref` 保留 tag、带斜杠的 branch 或 SHA；pnpm 的 `path:` 子目录选择器
/// 不是 Git ref，单独出现时仍跟踪 HEAD，与真实 ref 组合时只保留真实 ref。
/// codeload archive URL 中的 SHA 表示当前已安装提交，而不是未来更新目标；这类
/// spec 仍跟踪仓库 HEAD。非 GitHub git 形态返回 None。
pub(super) fn extract_github_target(spec: &str) -> Option<GitHubTarget> {
    if let Some(rest) = spec.strip_prefix("github:") {
        let (path, reference) = split_reference(rest);
        let path = path.trim_end_matches('/');
        let path = path
            .strip_suffix(".git")
            .unwrap_or(path)
            .trim_end_matches('/');
        return is_owner_repo(path).then(|| GitHubTarget {
            repo: path.to_string(),
            reference,
        });
    }

    // 标准 URL 由 URL parser 校验 host，避免把 notgithub.com 或 path 中出现的
    // github.com 误当成可信 GitHub 源；同时正确处理 SSH 端口与 host 大小写。
    if let Ok(url) = reqwest::Url::parse(spec) {
        match url.host_str() {
            Some(host)
                if host.eq_ignore_ascii_case("codeload.github.com")
                    && url.scheme().eq_ignore_ascii_case("https") =>
            {
                return codeload_target_from_path(url.path());
            }
            Some(host)
                if host.eq_ignore_ascii_case("github.com")
                    && is_supported_git_scheme(url.scheme()) =>
            {
                let reference = url
                    .fragment()
                    .map(parse_reference)
                    .unwrap_or(GitReference::Head);
                return github_target_from_path(url.path(), reference);
            }
            _ => {}
        }
    }

    // pnpm 还接受 URL parser 无法表示的 colon/scp 形态：
    // `git+ssh://git@github.com:owner/repo.git`、`:22:owner/repo.git` 与
    // `git@github.com:owner/repo.git`。只允许锚定前缀，不做任意子串匹配。
    let after = strip_prefix_ascii_case(spec, "git+ssh://git@github.com:")
        .or_else(|| strip_prefix_ascii_case(spec, "git@github.com:"))?;
    let after = strip_optional_ssh_port(after);
    let (path, reference) = split_reference(after);
    github_target_from_path(path, reference)
}

/// 仅接受当前更新探测明确支持的 Git transport；host 已单独精确校验，
/// 未知 scheme 无法进入可信 GitHub 更新源路径。
fn is_supported_git_scheme(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "git" | "http" | "https" | "git+http" | "git+https" | "git+ssh" | "ssh"
    )
}

/// codeload spec 是镜像写入的已安装快照，但更新目标仍应跟踪仓库 HEAD；同时
/// 要求完整的 `owner/repo/tar.gz/<target>` 形态，避免畸形路径进入更新探测。
fn codeload_target_from_path(path: &str) -> Option<GitHubTarget> {
    let mut parts = path.trim_matches('/').split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next()? != "tar.gz" {
        return None;
    }
    let archive_target = parts.collect::<Vec<_>>().join("/");
    let repo = format!("{owner}/{repo}");
    (is_owner_repo(&repo) && !archive_target.is_empty()).then_some(GitHubTarget {
        repo,
        reference: GitReference::Head,
    })
}

/// 只接受精确的 `owner/repo`（可带 `.git`）路径；拒绝 GitHub 网页子路径，
/// 防止把 `/tree/...`、`/commit/...` 等页面误解释为仓库标识。
fn github_target_from_path(path: &str, reference: GitReference) -> Option<GitHubTarget> {
    let path = path.split('?').next().unwrap_or(path).trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let repo = format!("{owner}/{repo}");
    is_owner_repo(&repo).then_some(GitHubTarget { repo, reference })
}

/// SCP 风格 Git 前缀大小写不敏感，但剩余 selector 必须保持原字节；因此只比较
/// ASCII 前缀而不规范化或重新分配整个 spec。
fn strip_prefix_ascii_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let candidate = value.get(..prefix.len())?;
    candidate
        .eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

/// `git@github.com:22:owner/repo` 中只有纯数字首段才是端口；保守判断可避免
/// 将 owner、路径或带冒号的 selector 误删。
fn strip_optional_ssh_port(value: &str) -> &str {
    let Some((candidate, rest)) = value.split_once(':') else {
        return value;
    };
    if !candidate.is_empty() && candidate.bytes().all(|byte| byte.is_ascii_digit()) {
        rest
    } else {
        value
    }
}

/// 分离 spec fragment，并过滤 pnpm 非 ref 选择器。
///
/// pnpm 允许 `#beta&path:/packages/x` 组合分支与子目录，并按 URI 规则对 fragment
/// 做一次 percent decode。`path:` 不能发给 GitHub commit API；`semver:` 需要枚举
/// tag 才能正确解析，当前选择无法判定而不是误报 HEAD 更新。
fn split_reference(value: &str) -> (&str, GitReference) {
    match value.split_once('#') {
        Some((path, selectors)) => (path, parse_reference(selectors)),
        None => (value, GitReference::Head),
    }
}

/// 解析 pnpm Git fragment。普通 ref 多次出现时与 pnpm 一样取最后一个；任何
/// `semver:` 组合均保持 Unsupported，避免把范围错误映射到普通 ref 或 HEAD。
fn parse_reference(selectors: &str) -> GitReference {
    let Some(decoded) = percent_decode_once(selectors) else {
        return GitReference::Unsupported;
    };
    if decoded.is_empty() {
        return GitReference::Head;
    }
    let mut named = None;
    let mut has_semver = false;
    for selector in decoded.split('&') {
        if selector.is_empty() {
            return GitReference::Unsupported;
        }
        if selector.starts_with("path:") {
            continue;
        }
        if selector.starts_with("semver:") {
            has_semver = true;
            continue;
        }
        named = Some(selector.to_string());
    }
    match named {
        _ if has_semver => GitReference::Unsupported,
        Some(reference) => GitReference::Named(reference),
        None => GitReference::Head,
    }
}

/// 与 `decodeURIComponent` 一致地只解码一次 fragment；畸形转义或非法 UTF-8
/// 直接返回 None，让更新判定 fail closed。
pub(super) fn percent_decode_once(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = *bytes.get(index + 1)?;
        let low = *bytes.get(index + 2)?;
        decoded.push((hex_value(high)? << 4) | hex_value(low)?);
        index += 3;
    }
    String::from_utf8(decoded).ok()
}

pub(super) fn hex_value(value: u8) -> Option<u8> {
    char::from(value).to_digit(16).map(|digit| digit as u8)
}

/// `owner/repo` 形态校验（owner/repo 各仅允许字母数字 `._-`，避免误吞 URL 首位）。
fn is_owner_repo(value: &str) -> bool {
    let Some((owner, repo)) = value.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && !repo.is_empty()
        && !value.contains('@')
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// 语义化「latest 确实高于 installed」才判定为升级（避免把 dist-tag 指向旧版误判）。
pub(super) fn is_upgrade(installed: &str, latest: &str) -> bool {
    match (Semver::parse(installed), Semver::parse(latest)) {
        (Ok(i), Ok(l)) => l > i,
        _ => false,
    }
}

/// 把 npm 包名编码为 registry 路径（`@scope/name` → `@scope%2Fname`）。
///
/// `pub(crate)`：插件 spec 兼容性检查（`install::inspect`）需要读同一个 registry，
/// 复用这里的编码与请求形状，避免两处 URL 拼装漂移。
pub(crate) fn encode_registry_name(name: &str) -> String {
    name.replace('@', "%40").replace('/', "%2F")
}


/// 构造 GitHub commit API URL；ref 作为单个 path segment 编码，保留带斜杠分支名语义。
pub(super) fn github_commit_url(target: &GitHubTarget) -> Option<reqwest::Url> {
    let (owner, repo) = target.repo.split_once('/')?;
    let reference = match &target.reference {
        GitReference::Head => "HEAD",
        GitReference::Named(reference) => reference,
        GitReference::Unsupported => return None,
    };
    let mut url = reqwest::Url::parse("https://api.github.com").ok()?;
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.extend(["repos", owner, repo, "commits"]);
        segments.push(reference);
    }
    Some(url)
}

/// 完整 40 位 commit SHA 是不变目标，无需网络解析。
pub(super) fn immutable_commit(reference: &str) -> Option<String> {
    (reference.len() == 40 && reference.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| reference.to_ascii_lowercase())
}

