use std::collections::HashMap;
use super::UpdateInfo;
use super::spec::{
    GitHubTarget, GitReference, encode_registry_name, extract_github_target, github_commit_url,
    immutable_commit, is_upgrade,
};
use serde_json::Value;

/// registry/API 的 JSON GET（非 2xx 与网络错误统一返回 `None`）。
pub(crate) async fn fetch_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let res = client
        .get(url)
        .header("accept", "application/json")
        .header("user-agent", "deepseek-harness-desktop")
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    res.json::<Value>().await.ok()
}


/// GitHub 跟踪目标的提交 SHA（API 限流/429/网络错误均返回 None）。
async fn fetch_target_sha(client: &reqwest::Client, target: &GitHubTarget) -> Option<String> {
    if let GitReference::Named(reference) = &target.reference
        && let Some(commit) = immutable_commit(reference)
    {
        return Some(commit);
    }
    let url = github_commit_url(target)?;
    let v = fetch_json(client, url.as_str()).await?;
    v.get("sha")?.as_str().map(String::from)
}

/// npm registry `latest` dist-tag 版本（404/网络错误返回 None）。
async fn fetch_npm_latest(client: &reqwest::Client, name: &str) -> Option<String> {
    let url = format!(
        "https://registry.npmjs.org/{}/latest",
        encode_registry_name(name)
    );
    let v = fetch_json(client, &url).await?;
    v.get("version")?.as_str().map(String::from)
}

/// 计算单个插件的更新判定。任何不确定性都返回「无更新」，绝不因失败报升级。
pub(super) async fn compute_update(
    client: &reqwest::Client,
    id: &str,
    spec: &str,
    installed_version: Option<&str>,
    locked: &HashMap<String, String>,
) -> UpdateInfo {
    if spec.starts_with("link:") || spec.starts_with("file:") {
        return UpdateInfo {
            update_available: false,
            latest: None,
        };
    }

    if let Some(target) = extract_github_target(spec) {
        let current = locked.get(id).map(|commit| commit.to_ascii_lowercase());
        let latest = fetch_target_sha(client, &target).await;
        return UpdateInfo {
            update_available: current.is_some() && latest.is_some() && current != latest,
            latest,
        };
    }

    let latest = fetch_npm_latest(client, id).await;
    let update_available = match (installed_version, latest.as_deref()) {
        (Some(i), Some(l)) => is_upgrade(i, l),
        _ => false,
    };
    UpdateInfo {
        update_available,
        latest,
    }
}

