use super::*;
use super::remote::*;
use super::spec::*;

#[test]
fn failed_update_cache_is_not_reused_after_proxy_changes() {
    let locked = HashMap::new();
    for (before, after) in [
        ("", "http://127.0.0.1:7897/"),
        ("http://127.0.0.1:7897/", "socks5h://127.0.0.1:1080"),
        ("http://127.0.0.1:7897/", ""),
        (
            "http://user:old@proxy.example/",
            "http://user:new@proxy.example/",
        ),
    ] {
        let entries = HashMap::from([(
            cache_key("plugin", "^1.0.0", "1.0.0", &locked, before),
            CacheEntry {
                info: UpdateInfo {
                    update_available: false,
                    latest: None,
                },
                at: Instant::now(),
            },
        )]);
        let key = cache_key("plugin", "^1.0.0", "1.0.0", &locked, after);
        assert!(
            !entries.contains_key(&key),
            "proxy change reused a cached failure"
        );
    }
}

#[test]
fn normalized_equivalent_proxies_reuse_update_cache() {
    let locked = HashMap::new();
    let before =
        crate::config::proxy::normalize_proxy_url(" HTTP://proxy.example:80 ").unwrap();
    let after = crate::config::proxy::normalize_proxy_url("http://proxy.example/").unwrap();
    let entries = HashMap::from([(
        cache_key("plugin", "^1.0.0", "1.0.0", &locked, &before),
        CacheEntry {
            info: UpdateInfo {
                update_available: true,
                latest: Some("2.0.0".into()),
            },
            at: Instant::now(),
        },
    )]);
    let key = cache_key("plugin", "^1.0.0", "1.0.0", &locked, &after);
    let entry = entries
        .get(&key)
        .expect("unchanged proxy lost its cached result");
    assert!(entry.info.update_available);
    assert_eq!(entry.info.latest.as_deref(), Some("2.0.0"));
    assert_eq!(
        cached_latest(&entries, "plugin", &after).as_deref(),
        Some("2.0.0")
    );
}

#[test]
fn late_old_proxy_result_does_not_replace_current_update_or_install_target() {
    let locked = HashMap::new();
    let proxy = "http://127.0.0.1:7897/";
    let key = cache_key("plugin", "^1.0.0", "1.0.0", &locked, proxy);
    let now = Instant::now();
    let mut entries = HashMap::from([(
        key.clone(),
        CacheEntry {
            info: UpdateInfo {
                update_available: true,
                latest: Some("2.0.0".into()),
            },
            at: now,
        },
    )]);
    entries.insert(
        cache_key("plugin", "^1.0.0", "1.0.0", &locked, ""),
        CacheEntry {
            info: UpdateInfo {
                update_available: false,
                latest: Some("1.0.0".into()),
            },
            at: now + Duration::from_millis(1),
        },
    );
    let entry = entries.get(&key).unwrap();
    assert!(entry.info.update_available);
    assert_eq!(entry.info.latest.as_deref(), Some("2.0.0"));
    assert_eq!(
        cached_latest(&entries, "plugin", proxy).as_deref(),
        Some("2.0.0")
    );
}

#[test]
fn cached_install_target_ignores_another_proxy() {
    let entries = HashMap::from([(
        cache_key("plugin", "^1.0.0", "1.0.0", &HashMap::new(), ""),
        CacheEntry {
            info: UpdateInfo {
                update_available: true,
                latest: Some("2.0.0".into()),
            },
            at: Instant::now(),
        },
    )]);
    assert_eq!(
        cached_latest(&entries, "plugin", "http://127.0.0.1:7897/"),
        None
    );
    assert_eq!(cached_latest(&entries, "different-plugin", ""), None);
}

#[test]
fn hex_value_accepts_only_ascii_hex_nibbles() {
    for byte in 0..=u8::MAX {
        let expected = b"0123456789abcdef"
            .iter()
            .position(|candidate| *candidate == byte.to_ascii_lowercase())
            .map(|position| position as u8);
        assert_eq!(hex_value(byte), expected, "byte={byte}");
    }
}

#[test]
fn percent_decode_preserves_single_pass_and_rejects_invalid_escapes() {
    for (encoded, expected) in [
        ("branch%2Ffeature", Some("branch/feature")),
        ("%41%4a%4F", Some("AJO")),
        ("%252F", Some("%2F")),
        ("%E4%B8%AD", Some("中")),
        ("%", None),
        ("%2", None),
        ("%2G", None),
        ("%FF", None),
    ] {
        assert_eq!(
            percent_decode_once(encoded).as_deref(),
            expected,
            "{encoded}"
        );
    }
}

fn target(repo: &str, reference: Option<&str>) -> Option<GitHubTarget> {
    Some(GitHubTarget {
        repo: repo.to_string(),
        reference: reference
            .map(|reference| GitReference::Named(reference.to_string()))
            .unwrap_or(GitReference::Head),
    })
}

fn unsupported_target(repo: &str) -> Option<GitHubTarget> {
    Some(GitHubTarget {
        repo: repo.to_string(),
        reference: GitReference::Unsupported,
    })
}

// ---- catalog spec 解析（`catalog:` 依赖必须先换出生效 spec）----

/// 造一个只含 `pnpm-workspace.yaml` 的档案目录。
fn workspace_probe(label: &str, yaml: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("dsh-update-cat-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-workspace.yaml"), yaml).unwrap();
    dir
}

#[test]
fn effective_spec_resolves_default_and_named_catalogs() {
    let dir = workspace_probe(
        "resolve",
        "packages:\n  - .\ncatalog:\n  dsh-better-sidebar: ^0.18.1\ncatalogs:\n  next:\n    dsh-better-sidebar: ^0.19.0\n",
    );
    // `catalog:` → 文件里的 `catalog` 表（默认 catalog）
    assert_eq!(
        effective_spec(&dir, "dsh-better-sidebar", "catalog:"),
        "^0.18.1"
    );
    // `catalog:<name>` → `catalogs.<name>`
    assert_eq!(
        effective_spec(&dir, "dsh-better-sidebar", "catalog:next"),
        "^0.19.0"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn effective_spec_passes_through_when_it_cannot_resolve() {
    // 非 catalog spec、条目缺失、文件缺失/损坏 → 一律原样返回，绝不猜测
    let dir = workspace_probe(
        "passthrough",
        "packages:\n  - .\ncatalog:\n  other: ^1.0.0\n",
    );
    assert_eq!(effective_spec(&dir, "dsh-probe", "^2.0.0"), "^2.0.0");
    assert_eq!(
        effective_spec(&dir, "dsh-probe", "github:a/b"),
        "github:a/b"
    );
    assert_eq!(effective_spec(&dir, "dsh-probe", "catalog:"), "catalog:");
    assert_eq!(
        effective_spec(&dir, "dsh-probe", "catalog:missing"),
        "catalog:missing"
    );

    let absent =
        std::env::temp_dir().join(format!("dsh-update-cat-{}-absent", std::process::id()));
    let _ = std::fs::remove_dir_all(&absent);
    assert_eq!(effective_spec(&absent, "dsh-probe", "catalog:"), "catalog:");

    let broken = workspace_probe("broken", "catalog: [not: a mapping\n");
    assert_eq!(effective_spec(&broken, "dsh-probe", "catalog:"), "catalog:");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&broken).ok();
}

#[test]
fn effective_spec_exposes_the_git_target_of_a_catalog_entry() {
    // 回归锚点：catalog 指向 git 提交的插件（真实档案里的 billion-context-dsh）。
    // 不换出生效 spec 时 `extract_github_target("catalog:")` 是 None，判定会错误地
    // 落到 npm registry 分支、且拿不到 lock 里的锁定提交；换出后必须认出仓库与目标。
    let sha = "b3a69187e1bac1bf6162e3d37d005e58bc2ee74e";
    let dir = workspace_probe(
        "git",
        &format!(
            "catalog:\n  billion-context-dsh: github:Tyan66666/billion-context-dsh#{sha}\n"
        ),
    );
    assert_eq!(extract_github_target("catalog:"), None);
    let spec = effective_spec(&dir, "billion-context-dsh", "catalog:");
    assert_eq!(
        extract_github_target(&spec),
        target("Tyan66666/billion-context-dsh", Some(sha))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn upgrade_requires_strictly_newer() {
    assert!(is_upgrade("1.0.0", "1.0.1"));
    assert!(is_upgrade("1.0.0", "2.0.0"));
    // latest 不是更高（回退/降级/相同）→ 不算升级
    assert!(!is_upgrade("1.0.1", "1.0.0"));
    assert!(!is_upgrade("1.0.0", "1.0.0"));
    // 非语义化版本不可判 → 不算升级
    assert!(!is_upgrade("1.0.0", "canary"));
    assert!(!is_upgrade("0.0.0", "0.0.0"));
}

#[test]
fn upgrade_handles_prerelease() {
    assert!(is_upgrade("1.0.0", "1.0.1-rc.1"));
    // 同 base，release 高于 prerelease
    assert!(is_upgrade("1.0.0-rc.1", "1.0.0"));
    assert!(!is_upgrade("1.0.0", "1.0.0-rc.1"));
}

#[test]
fn extract_target_from_github_shorthand() {
    assert_eq!(
        extract_github_target("github:omdsh-dev/DSH-better-sidebar"),
        target("omdsh-dev/DSH-better-sidebar", None)
    );
    assert_eq!(
        extract_github_target("github:baihejiangnan/dsh-session-context-menu#release/next"),
        target(
            "baihejiangnan/dsh-session-context-menu",
            Some("release/next")
        )
    );
    assert_eq!(
        extract_github_target("github:Small-tailqwq/dsh-deep-whale#path:/maid-atelier"),
        target("Small-tailqwq/dsh-deep-whale", None)
    );
    assert_eq!(
        extract_github_target(
            "github:RexSkz/test-git-subdir-fetch#beta&path:/packages/simple-react-app"
        ),
        target("RexSkz/test-git-subdir-fetch", Some("beta"))
    );
    assert_eq!(
        extract_github_target(
            "github:RexSkz/test-git-subdir-fetch#semver:^2.0.0&path:/packages/app"
        ),
        unsupported_target("RexSkz/test-git-subdir-fetch")
    );
}

#[test]
fn extract_target_from_git_urls_and_codeload() {
    assert_eq!(
        extract_github_target(
            "git+https://github.com/omdsh-dev/DSH-better-sidebar.git#v0.16.1"
        ),
        target("omdsh-dev/DSH-better-sidebar", Some("v0.16.1"))
    );
    assert_eq!(
        extract_github_target("git+ssh://git@github.com/omdsh-dev/DSH-better-sidebar.git#next"),
        target("omdsh-dev/DSH-better-sidebar", Some("next"))
    );
    assert_eq!(
        extract_github_target("git+ssh://git@github.com:owner/repo.git#v1.2.3"),
        target("owner/repo", Some("v1.2.3"))
    );
    assert_eq!(
        extract_github_target("git+ssh://git@github.com:22/owner/repo.git#next"),
        target("owner/repo", Some("next"))
    );
    assert_eq!(
        extract_github_target("git+ssh://git@github.com:22:owner/repo.git#next"),
        target("owner/repo", Some("next"))
    );
    assert_eq!(
        extract_github_target("git@github.com:owner/repo.git#release/next"),
        target("owner/repo", Some("release/next"))
    );
    assert_eq!(
        extract_github_target("git+ssh://git@GITHUB.COM/Owner/Repo.git#next"),
        target("Owner/Repo", Some("next"))
    );
    assert_eq!(
        extract_github_target("https://codeload.github.com/omdsh-dev/DSH-better-sidebar/tar.gz/7dbd9b75e2fd65758d4e55f750319399b91255a2"),
        target("omdsh-dev/DSH-better-sidebar", None)
    );
}

#[test]
fn encoded_fragment_is_decoded_once_before_selector_parsing() {
    assert_eq!(
        extract_github_target("github:owner/repo#release%2Fnext"),
        target("owner/repo", Some("release/next"))
    );
    assert_eq!(
        extract_github_target("github:owner/repo#path%3A%2Fpackages%2Fplugin"),
        target("owner/repo", None)
    );
    assert_eq!(
        extract_github_target("github:owner/repo#beta%26path%3A%2Fpackages%2Fplugin"),
        target("owner/repo", Some("beta"))
    );
    assert_eq!(
        extract_github_target("github:owner/repo#release%252Fnext"),
        target("owner/repo", Some("release%2Fnext"))
    );
    assert_eq!(
        extract_github_target("git+https://github.com/owner/repo.git#release%2Fnext"),
        target("owner/repo", Some("release/next"))
    );
    assert_eq!(
        extract_github_target("git+https://github.com/owner/repo.git#release%252Fnext"),
        target("owner/repo", Some("release%2Fnext"))
    );
}

#[test]
fn unsupported_selector_fails_closed_without_a_commit_url() {
    let semver = extract_github_target("github:owner/repo#semver:%5E2.0.0").unwrap();
    let mixed = extract_github_target("github:owner/repo#next&semver:%5E2.0.0").unwrap();
    let malformed = extract_github_target("github:owner/repo#release%ZZnext").unwrap();
    let empty_selector = extract_github_target("github:owner/repo#next&").unwrap();
    assert_eq!(semver.reference, GitReference::Unsupported);
    assert_eq!(mixed.reference, GitReference::Unsupported);
    assert_eq!(malformed.reference, GitReference::Unsupported);
    assert_eq!(empty_selector.reference, GitReference::Unsupported);
    assert_eq!(github_commit_url(&semver), None);
    assert_eq!(github_commit_url(&mixed), None);
    assert_eq!(github_commit_url(&malformed), None);
    assert_eq!(github_commit_url(&empty_selector), None);
}

#[test]
fn last_plain_reference_selector_wins() {
    assert_eq!(
        extract_github_target("github:owner/repo#old&path:/plugin&new"),
        target("owner/repo", Some("new"))
    );
}

#[test]
fn codeload_archive_commit_is_current_state_not_update_target() {
    assert_eq!(
        extract_github_target("https://codeload.github.com/owner/repo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        target("owner/repo", None)
    );
    assert_eq!(
        github_commit_url(&target("owner/repo", None).unwrap()).map(|url| url.to_string()),
        Some("https://api.github.com/repos/owner/repo/commits/HEAD".into())
    );
}

#[test]
fn extract_target_for_plain_npm_or_incomplete_codeload_is_none() {
    assert_eq!(extract_github_target("dshmarket"), None);
    assert_eq!(extract_github_target("link:../plugin"), None);
    assert_eq!(extract_github_target("file:./local"), None);
    assert_eq!(extract_github_target("npm:dshmarket@^1.0"), None);
    assert_eq!(
        extract_github_target("https://codeload.github.com/owner/repo/tar.gz/"),
        None
    );
    assert_eq!(
        extract_github_target("https://notgithub.com/github.com/owner/repo.git#next"),
        None
    );
    assert_eq!(
        extract_github_target("https://example.com/path/github.com/owner/repo.git#next"),
        None
    );
    assert_eq!(
        extract_github_target(
            "https://evil.example/codeload.github.com/owner/repo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ),
        None
    );
    assert_eq!(
        extract_github_target(
            "https://codeload.github.com.evil.example/owner/repo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ),
        None
    );
    assert_eq!(
        extract_github_target(
            "ftp://codeload.github.com/owner/repo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ),
        None
    );
    assert_eq!(
        extract_github_target("ftp://github.com/owner/repo.git#next"),
        None
    );
}

#[test]
fn commit_url_encodes_branch_slash_as_one_reference() {
    let target = GitHubTarget {
        repo: "owner/repo".into(),
        reference: GitReference::Named("release/next".into()),
    };
    assert_eq!(
        github_commit_url(&target).map(|url| url.to_string()),
        Some("https://api.github.com/repos/owner/repo/commits/release%2Fnext".into())
    );
}

#[test]
fn exact_commit_is_immutable_without_network_resolution() {
    let sha = "7DBD9B75E2FD65758D4E55F750319399B91255A2";
    assert_eq!(
        immutable_commit(sha),
        Some("7dbd9b75e2fd65758d4e55f750319399b91255a2".into())
    );
    assert_eq!(immutable_commit("7dbd9b7"), None);
    assert_eq!(immutable_commit("not-a-commit"), None);
}

#[test]
fn lock_commits_parsed_from_codeload_urls() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      dsh-better-sidebar:\n        specifier: github:omdsh-dev/DSH-better-sidebar\n        version: https://codeload.github.com/omdsh-dev/DSH-better-sidebar/tar.gz/7DBD9B75E2FD65758D4E55F750319399B91255A2\n";
    let dir = std::env::temp_dir().join(format!("dsh-updates-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([(
        "dsh-better-sidebar".into(),
        "github:omdsh-dev/DSH-better-sidebar".into(),
    )]);
    let commits = read_locked_commits(&dir, &specs);
    assert_eq!(
        commits.get("dsh-better-sidebar"),
        Some(&"7dbd9b75e2fd65758d4e55f750319399b91255a2".to_string())
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lock_commits_keep_distinct_direct_dependencies_from_same_repo() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      stable-plugin:\n        specifier: github:owner/repo#stable\n        version: https://codeload.github.com/owner/repo/tar.gz/1111111\n      canary-plugin:\n        specifier: github:owner/repo#canary\n        version: https://codeload.github.com/owner/repo/tar.gz/2222222\npackages:\n  transitive@https://codeload.github.com/owner/repo/tar.gz/3333333:\n    resolution: {tarball: https://codeload.github.com/owner/repo/tar.gz/3333333}\n";
    let dir =
        std::env::temp_dir().join(format!("dsh-updates-lock-duplicate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([
        ("stable-plugin".into(), "github:owner/repo#stable".into()),
        ("canary-plugin".into(), "github:owner/repo#canary".into()),
    ]);

    let commits = read_locked_commits(&dir, &specs);

    assert_eq!(commits.get("stable-plugin"), Some(&"1111111".to_string()));
    assert_eq!(commits.get("canary-plugin"), Some(&"2222222".to_string()));
    assert_eq!(commits.len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cache_key_changes_when_direct_lockfile_commit_changes() {
    let dir = std::env::temp_dir().join(format!(
        "dsh-updates-lock-transition-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pnpm-lock.yaml");
    let prefix = "importers:\n  .:\n    configDependencies: {}\n    packageManagerDependencies:\n      pnpm:\n        specifier: 12.0.0\n        version: 12.0.0\n---\nimporters:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/owner/repo/tar.gz/";
    let specs = HashMap::from([("plugin".into(), "github:owner/repo".into())]);

    std::fs::write(&path, format!("{prefix}1111111\n")).unwrap();
    let before = read_locked_commits(&dir, &specs);
    let before_key = cache_key("plugin", "github:owner/repo", "1.0.0", &before, "");

    std::fs::write(&path, format!("{prefix}2222222\n")).unwrap();
    let after = read_locked_commits(&dir, &specs);
    let after_key = cache_key("plugin", "github:owner/repo", "1.0.0", &after, "");

    assert_eq!(before.get("plugin"), Some(&"1111111".to_string()));
    assert_eq!(after.get("plugin"), Some(&"2222222".to_string()));
    assert_ne!(before_key, after_key);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn malformed_multidocument_lockfile_fails_closed() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/owner/repo/tar.gz/1111111\n---\nmalformed: [\n";
    let dir =
        std::env::temp_dir().join(format!("dsh-updates-lock-malformed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([("plugin".into(), "github:owner/repo".into())]);

    assert!(read_locked_commits(&dir, &specs).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn duplicate_current_importer_documents_fail_closed() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/owner/repo/tar.gz/1111111\n---\nimporters:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/owner/repo/tar.gz/2222222\n";
    let dir =
        std::env::temp_dir().join(format!("dsh-updates-lock-ambiguous-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([("plugin".into(), "github:owner/repo".into())]);

    assert!(read_locked_commits(&dir, &specs).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn duplicate_current_importer_with_repo_mismatch_fails_closed() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/owner/repo/tar.gz/1111111\n---\nimporters:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:other/repo\n        version: https://codeload.github.com/other/repo/tar.gz/2222222\n";
    let dir = std::env::temp_dir().join(format!(
        "dsh-updates-lock-ambiguous-mismatch-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([("plugin".into(), "github:owner/repo".into())]);

    assert!(read_locked_commits(&dir, &specs).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn lock_commit_repo_must_match_direct_spec() {
    let lock = "\
importers:\n  .:\n    dependencies:\n      plugin:\n        specifier: github:owner/repo\n        version: https://codeload.github.com/other/repo/tar.gz/1111111\n";
    let dir =
        std::env::temp_dir().join(format!("dsh-updates-lock-mismatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    let specs = HashMap::from([("plugin".into(), "github:owner/repo".into())]);

    assert!(read_locked_commits(&dir, &specs).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cache_key_changes_with_version() {
    let locked = HashMap::new();
    let a = cache_key("p", "spec", "1.0.0", &locked, "");
    let b = cache_key("p", "spec", "1.0.1", &locked, "");
    assert_ne!(a, b);
    let c = cache_key("p", "spec2", "1.0.0", &locked, "");
    assert_ne!(a, c);
}

#[test]
fn cache_key_changes_with_locked_git_commit() {
    let missing = HashMap::new();
    let missing_key = cache_key("p", "github:Owner/Repo", "1.0.0", &missing, "");
    let mut locked = HashMap::from([("p".into(), "aaaaaaa".into())]);
    let a = cache_key("p", "github:Owner/Repo", "1.0.0", &locked, "");
    let cache = HashMap::from([(a.clone(), true)]);

    locked.insert("p".into(), "bbbbbbb".into());
    let b = cache_key("p", "github:Owner/Repo", "1.0.0", &locked, "");

    assert_ne!(missing_key, a);
    assert_ne!(a, b);
    assert!(!cache.contains_key(&b));
}

#[test]
fn registry_cache_key_ignores_unrelated_git_commits() {
    let mut locked = HashMap::from([("other-plugin".into(), "aaaaaaa".into())]);
    let a = cache_key("p", "^1.0.0", "1.0.0", &locked, "");

    locked.insert("other-plugin".into(), "bbbbbbb".into());
    let b = cache_key("p", "^1.0.0", "1.0.0", &locked, "");

    assert_eq!(a, b);
}

#[test]
fn registry_name_encoded() {
    assert_eq!(encode_registry_name("@scope/name"), "%40scope%2Fname");
    assert_eq!(encode_registry_name("dshmarket"), "dshmarket");
}
