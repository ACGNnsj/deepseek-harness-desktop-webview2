use super::*;

#[test]
fn recovery_upgrade_preserves_non_registry_sources() {
    for spec in [
        "link:local", "workspace:*", "file:../foo", "github:foo/bar", "vnd/pkg", "npm:alias@1",
    ] {
        assert!(!registry_dependency(spec), "{spec}");
    }
    for spec in ["^1.0.0", "1.3.0-rc.1", "latest", "*"] {
        assert!(registry_dependency(spec), "{spec}");
    }
}

/// 一条 hold 载荷：与 `verify_update_landed` 合成的形状一致。
fn hold(name: &str, latest: serde_json::Value, retryable: bool) -> String {
    format!(
        "{UPDATE_HOLD_PREFIX} {}",
        serde_json::json!({"name": name, "version": "1.0.0", "latest": latest, "retryable": retryable})
    )
}

/// 取消息里某个前缀之后的 JSON 载荷。
fn payload_of(message: &str, prefix: &str) -> serde_json::Value {
    let line = message
        .split('\n')
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} line in {message}"));
    serde_json::from_str(line.strip_prefix(prefix).expect("prefix")).expect("json payload")
}

/// 一批里两个 id 都没生效时，两条 hold 载荷必须并成**一个** JSON 数组：拼成多行会让
/// 前端 `parseUpdateHold` 解析失败，把「授权一下就能装」说成「升级失败」。
#[test]
fn update_failure_payload_merges_holds_into_one_array() {
    let message = update_failure_payload(vec![
        UpdateFailure::new("a", hold("a", serde_json::json!("2.0.0"), true)),
        UpdateFailure::new("b", hold("b", serde_json::json!(null), false)),
    ])
    .expect("message");

    let items = payload_of(&message, UPDATE_HOLD_PREFIX);
    let items = items.as_array().expect("array");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["name"], "a");
    assert_eq!(items[1]["retryable"], false);
}

/// 真正的失败（入口构建等）逐条带上 id 另起一条消息：hold 载荷照旧可解析，用户也能看到
/// 到底哪个插件坏了——两者混在一条里会互相顶掉（要么授权项解析失败，要么失败被吞掉）。
#[test]
fn update_failure_payload_keeps_real_failures_attributed() {
    let message = update_failure_payload(vec![
        UpdateFailure::new("a", "PLUGIN_ENTRY_MISSING: a is broken".to_string()),
        UpdateFailure::new("b", hold("b", serde_json::json!("2.0.0"), true)),
    ])
    .expect("message");

    let holds = payload_of(&message, UPDATE_HOLD_PREFIX);
    assert_eq!(holds.as_array().expect("holds").len(), 1);
    let failures = payload_of(&message, UPDATE_FAILED_PREFIX);
    let failures = failures.as_array().expect("failures");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["name"], "a");
    assert_eq!(failures[0]["message"], "PLUGIN_ENTRY_MISSING: a is broken");
    assert!(update_failure_payload(Vec::new()).is_none());
}

/// 整段子进程调用失败（逐项核验都没来得及跑）时，每个被点到的 id 都要有一条失败：
/// 否则前端只能拿一般错误把整批标红，同批里已经装上的目标也跟着报失败。
#[test]
fn stage_failures_name_every_target_of_that_stage() {
    let ids = vec!["aaa".to_string(), "bbb".to_string()];
    let message = update_failure_payload(UpdateFailure::stage(
        &ids,
        "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry."
            .to_string(),
    ))
    .expect("message");

    let failures = payload_of(&message, UPDATE_FAILED_PREFIX);
    let failures = failures.as_array().expect("failures");
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0]["name"], "aaa");
    assert_eq!(failures[1]["name"], "bbb");
    assert_eq!(
        failures[1]["message"],
        "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry."
    );
}

/// 显式安装阶段被发布时长门禁拦住时，同一段里的目标进 `PLUGIN_POLICY_BLOCKED` 载荷
/// （授权流程据此写豁免清单），而不是被当成普通失败丢掉。
#[test]
fn stage_policy_refusal_stays_authorizable() {
    let specs = vec!["aaa@1.2.3".to_string(), "bbb".to_string()];
    let message = update_failure_payload(UpdateFailure::stage(
        &specs,
        "ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION  aaa@1.2.3 was published recently".to_string(),
    ))
    .expect("message");

    let blocked = payload_of(&message, POLICY_BLOCKED_PREFIX);
    assert_eq!(
        blocked,
        serde_json::json!([{"name": "aaa", "version": "1.2.3"}])
    );
}

/// 授权后重跑仍然没装上：显式安装那一段的整段失败要归因到被强制重装的那个目标，
/// 而不是把整批（含已装上的其它目标）一起报失败。
#[test]
fn forced_stage_failures_only_name_the_forced_targets() {
    let forced = vec!["bbb@2.0.0".to_string()];
    let message = update_failure_payload(UpdateFailure::stage(
        &forced,
        "PLUGIN_ADD_FAILED: dsh plugin exited with code 1".to_string(),
    ))
    .expect("message");

    let failures = payload_of(&message, UPDATE_FAILED_PREFIX);
    let failures = failures.as_array().expect("failures");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["name"], "bbb");
}

/// 只有「已授权过的 registry 目标」才补显式安装：未授权时先走授权流程，git / link 目标
/// 没有可安装的版本号。
#[test]
fn pinned_upgrades_are_forced_only_after_authorisation() {
    let hold = |latest: &str, retryable: bool| {
        format!(
            "{UPDATE_HOLD_PREFIX} {}",
            serde_json::json!({"name": "a", "latest": latest, "retryable": retryable})
        )
    };

    assert_eq!(
        force_upgrade_spec("a", &hold("0.1.174", false)),
        Some("a@0.1.174".to_string())
    );
    assert_eq!(force_upgrade_spec("a", &hold("0.1.174", true)), None);
    assert_eq!(force_upgrade_spec("a", &hold("main", false)), None);
    assert_eq!(force_upgrade_spec("a", &hold("", false)), None);
    assert_eq!(
        force_upgrade_spec("a", "PLUGIN_ENTRY_MISSING: broken"),
        None
    );
}

/// 面板给的条目才带版本：`@scope` 包按最后一个 `@` 切，非 registry 版本（git ref、`next`）
/// 整条当 id——它们进不了 `pnpm add <id>@<version>`，也不该进发布时长豁免清单。
#[test]
fn upgrade_specs_split_versions_only_when_they_are_registry_versions() {
    assert_eq!(
        split_upgrade_spec("aaa@1.2.3"),
        ("aaa".to_string(), Some("1.2.3".to_string()))
    );
    assert_eq!(
        split_upgrade_spec("@scope/aaa@1.2.3"),
        ("@scope/aaa".to_string(), Some("1.2.3".to_string()))
    );
    assert_eq!(
        split_upgrade_spec("@scope/aaa"),
        ("@scope/aaa".to_string(), None)
    );
    assert_eq!(split_upgrade_spec("aaa@next"), ("aaa".to_string(), None));
    assert_eq!(
        split_upgrade_spec("github:owner/repo#main"),
        ("github:owner/repo#main".to_string(), None)
    );
}

/// 显式安装被发布时长门禁拦住时，按请求的精确目标合成拒绝载荷——pnpm 两个阶段报的文本
/// 不同，前端要的是「哪个包、哪个版本」。
#[test]
fn policy_refusals_name_the_requested_targets() {
    let specs = vec!["aaa@1.2.3".to_string(), "bbb@2.0.0".to_string()];
    let failure = "ERR_PNPM_MINIMUM_RELEASE_AGE_VIOLATION  aaa@1.2.3 was published at ...";

    assert_eq!(
        policy_refusal_from_specs(&specs, failure),
        Some(
            "PLUGIN_POLICY_BLOCKED: [{\"name\":\"aaa\",\"version\":\"1.2.3\"},{\"name\":\"bbb\",\"version\":\"2.0.0\"}]"
                .to_string()
        )
    );
    assert_eq!(
        policy_refusal_from_specs(&specs, "PLUGIN_ENTRY_MISSING: broken"),
        None
    );
    assert_eq!(
        policy_refusal_from_specs(&["aaa@next".to_string()], failure),
        None
    );
}

/// 版本兼容性拒绝必须原样留在顶层：前端 `parseBlockedRefusal` 只认这一行的载荷，包进
/// `PLUGIN_UPDATE_FAILED:` 之后授权按钮就没了（见评审 4184825751）。载荷里的版本是 dsh
/// 自己解析出来的那一个，改写它等于伪造一份用户没见过的授权清单，因此原样带出。
#[test]
fn incompatible_refusals_reach_the_authorisation_parser() {
    let specs = vec!["dsh-plugin-guide@0.1.0".to_string()];
    let refusal = format!(
        "{INCOMPATIBLE_PREFIX} {}",
        serde_json::json!([{
            "name": "dsh-plugin-guide",
            "version": "0.1.0",
            "runtime_version": "0.2.0-rc.2",
        }])
    );

    let message =
        update_failure_payload(UpdateFailure::stage(&specs, refusal)).expect("message");

    assert!(message.starts_with(INCOMPATIBLE_PREFIX));
    assert_eq!(
        payload_of(&message, INCOMPATIBLE_PREFIX),
        serde_json::json!([{
            "name": "dsh-plugin-guide",
            "version": "0.1.0",
            "runtime_version": "0.2.0-rc.2",
        }])
    );
    assert!(!message.contains(UPDATE_FAILED_PREFIX));
}

/// 不兼容拒绝与逐项失败同批出现时：拒绝留顶层（授权按钮还在），真正的失败照旧逐条归因，
/// 两者互不吞掉。
#[test]
fn incompatible_refusals_keep_the_other_failures_attributed() {
    let specs = vec!["aaa@1.0.0".to_string()];
    let refusal = format!(
        "{INCOMPATIBLE_PREFIX} {}",
        serde_json::json!([{"name": "aaa", "version": "1.0.0", "runtime_version": "0.2.0-rc.2"}])
    );
    let mut failures = UpdateFailure::stage(&specs, refusal);
    failures.push(UpdateFailure::new(
        "bbb",
        "PLUGIN_ENTRY_MISSING: bbb is broken".to_string(),
    ));

    let message = update_failure_payload(failures).expect("message");
    let lines: Vec<&str> = message.split('\n').collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with(INCOMPATIBLE_PREFIX));
    assert!(lines[1].starts_with(UPDATE_FAILED_PREFIX));

    let failures = payload_of(&message, UPDATE_FAILED_PREFIX);
    let failures = failures.as_array().expect("array");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["name"], "bbb");
}

/// 同一段点到的多个 spec 各带一份同样的拒绝：顶层只留一份，授权清单不出现重复条目。
#[test]
fn incompatible_refusals_are_deduplicated() {
    let specs = vec!["aaa@1.0.0".to_string(), "bbb@2.0.0".to_string()];
    let refusal = format!(
        "{INCOMPATIBLE_PREFIX} {}",
        serde_json::json!([{"name": "aaa", "version": "1.0.0", "runtime_version": "0.2.0-rc.2"}])
    );

    let message =
        update_failure_payload(UpdateFailure::stage(&specs, refusal)).expect("message");

    let entries = payload_of(&message, INCOMPATIBLE_PREFIX);
    assert_eq!(entries.as_array().expect("array").len(), 1);
}

// ---- 升级参数与「假成功」核验 ----

#[test]
fn update_args_request_latest() {
    // 回归锚点：缺了 `--latest`，pnpm 只在声明范围内取值。档案把依赖钉在
    // `catalog:` 条目上时（catalog `^0.18.1` 之于 0.19.0），升级会退化成
    // 「退出码 0 但什么都没装」的假成功——正是 sidebar 0.18.1→0.19.0 不生效的根因。
    assert_eq!(
        update_pnpm_args(&["dsh-better-sidebar".to_string()]),
        vec!["dsh-better-sidebar", "--latest"]
    );
}

#[test]
fn registry_versions_are_recognized_by_shape() {
    assert!(is_registry_version("0.1.174"));
    assert!(is_registry_version("1.66.5"));
    assert!(!is_registry_version("next"));
    assert!(!is_registry_version(
        "b3a69187e1bac1bf6162e3d37d005e58bc2ee74e"
    ));
    assert!(!is_registry_version(""));
}

/// 回归 issue #715：`dsh plugin` 把动作之后的参数原样转发给 pnpm，动作动词因此
/// 只能出现一次。升级/卸载曾把动词同时放进 `action` 与 `sub_args`，实际执行
/// `pnpm remove remove <id>`、`pnpm update update <id> --latest`。
#[test]
fn single_plugin_args_keep_the_pnpm_verb_once() {
    let remove = single_plugin_args("tauri", "remove", &["dshmarket".to_string()]);
    assert_eq!(
        remove,
        vec!["plugin", "--profile", "tauri", "remove", "dshmarket"]
    );

    let update = single_plugin_args(
        "tauri",
        "update",
        &update_pnpm_args(&["dsh-better-sidebar".to_string()]),
    );
    assert_eq!(
        update,
        vec![
            "plugin",
            "--profile",
            "tauri",
            "update",
            "dsh-better-sidebar",
            "--latest"
        ]
    );

    for (action, args) in [("remove", &remove), ("update", &update)] {
        let joined: Vec<String> = args
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            joined.iter().filter(|argument| *argument == action).count(),
            1,
            "{action} must appear exactly once in {joined:?}"
        );
    }
}

/// 造一个最小 profile：写入 `pnpm-lock.yaml` 与 `node_modules/dsh-probe/package.json`。
fn probe_profile(label: &str, lock: &str, installed: Option<&str>) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("dsh-plugin-fp-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("node_modules").join("dsh-probe")).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), lock).unwrap();
    if let Some(version) = installed {
        std::fs::write(
            dir.join("node_modules")
                .join("dsh-probe")
                .join("package.json"),
            format!(r#"{{"name":"dsh-probe","version":"{version}"}}"#),
        )
        .unwrap();
    }
    dir
}

/// catalog 依赖的 lock 形态（与真实档案一致：specifier 是 `catalog:`，version 是解析结果）
const LOCK_CATALOG: &str = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      dsh-probe:\n        specifier: 'catalog:'\n        version: 0.18.1\n";

#[test]
fn fingerprint_uses_current_importer_entry() {
    let dir = probe_profile("entry", LOCK_CATALOG, Some("0.18.1"));
    assert_eq!(
        dependency_fingerprint(&dir, "dsh-probe").as_deref(),
        Some("catalog: @ 0.18.1")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fingerprint_changes_when_resolved_version_moves() {
    // 升级真的落地 → 指纹必须变化；否则会把成功误判成「假成功」而报错
    let before = probe_profile("bump-before", LOCK_CATALOG, Some("0.18.1"));
    let after = probe_profile(
        "bump-after",
        &LOCK_CATALOG.replace("version: 0.18.1", "version: 0.19.0"),
        Some("0.19.0"),
    );
    assert_ne!(
        dependency_fingerprint(&before, "dsh-probe"),
        dependency_fingerprint(&after, "dsh-probe")
    );
    std::fs::remove_dir_all(&before).ok();
    std::fs::remove_dir_all(&after).ok();
}

#[test]
fn fingerprint_detects_git_commit_change_with_stable_version() {
    // git 依赖：插件不 bump version，只有 lock 里的 codeload 提交变化。
    // 指纹必须仍能识别（否则 git 插件的正常升级会被误报为假成功）。
    let lock = |sha: &str| {
        format!(
            "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      dsh-probe:\n        specifier: 'catalog:'\n        version: https://codeload.github.com/o/r/tar.gz/{sha}\n"
        )
    };
    let before = probe_profile("git-before", &lock("aaaaaaaaaaaaaaaa"), Some("0.2.21"));
    let after = probe_profile("git-after", &lock("bbbbbbbbbbbbbbbb"), Some("0.2.21"));
    assert_ne!(
        dependency_fingerprint(&before, "dsh-probe"),
        dependency_fingerprint(&after, "dsh-probe")
    );
    std::fs::remove_dir_all(&before).ok();
    std::fs::remove_dir_all(&after).ok();
}

#[test]
fn fingerprint_falls_back_to_installed_version() {
    // lock 里没有该依赖（或 lock 不可用）→ 回落到 node_modules 版本，
    // 「版本没动」这一假成功形态仍然可识别
    let dir = probe_profile(
        "fallback",
        "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies: {}\n",
        Some("0.18.1"),
    );
    assert_eq!(
        dependency_fingerprint(&dir, "dsh-probe").as_deref(),
        Some("dsh-probe@0.18.1")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fingerprint_is_none_when_nothing_is_readable() {
    // 两侧都读不到 → None，调用方跳过核验：不确定时绝不误报升级失败
    let dir = probe_profile("unreadable", "", None);
    assert_eq!(dependency_fingerprint(&dir, "dsh-probe"), None);
    std::fs::remove_dir_all(&dir).ok();
}

/// #913：显式升级命中目标版本时必须继续走入口核验。
///
/// pnpm 在版本已经满足请求时不会改动 lock，指纹因此保持不变；若把「指纹没动」
/// 当成「没升级」上报，用户点名要的那个版本反而被报成失败。
#[test]
fn reached_target_version_still_verifies_the_entry() {
    let dir = probe_profile("reached", LOCK_CATALOG, Some("0.19.0"));
    let fingerprint = dependency_fingerprint(&dir, "dsh-probe");
    assert_eq!(fingerprint.as_deref(), Some("catalog: @ 0.18.1"));
    let step = update_verify_step(
        &dir,
        "dsh-probe",
        fingerprint.as_deref(),
        Some("0.19.0"),
        || None,
    );
    assert!(
        matches!(step, UpdateVerifyStep::Entry),
        "版本已达目标必须继续核验入口"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 指纹没动、目标版本也没达成 → 仍按「没落地」上报，并带上可授权的目标版本。
#[test]
fn unchanged_fingerprint_without_the_target_is_still_a_hold() {
    let dir = probe_profile("hold", LOCK_CATALOG, Some("0.18.1"));
    let fingerprint = dependency_fingerprint(&dir, "dsh-probe");
    let step = update_verify_step(
        &dir,
        "dsh-probe",
        fingerprint.as_deref(),
        Some("0.19.0"),
        || None,
    );
    match step {
        UpdateVerifyStep::Hold { detail, latest } => {
            assert_eq!(detail, "0.18.1");
            assert_eq!(latest.as_deref(), Some("0.19.0"));
        }
        UpdateVerifyStep::Entry => panic!("指纹未变且目标未达成时必须上报没落地"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// 目标版本不是 registry 形状（catalog:/git 地址）时回落到探测缓存，
/// 否则界面只剩一句「没有变化」而没有可授权的版本。
#[test]
fn hold_falls_back_to_the_probed_latest_version() {
    let dir = probe_profile("fallback-latest", LOCK_CATALOG, Some("0.18.1"));
    let fingerprint = dependency_fingerprint(&dir, "dsh-probe");
    let step = update_verify_step(
        &dir,
        "dsh-probe",
        fingerprint.as_deref(),
        Some("https://codeload.github.com/o/r/tar.gz/aaaaaaaaaaaaaaaa"),
        || Some("0.19.0".to_string()),
    );
    match step {
        UpdateVerifyStep::Hold { latest, .. } => {
            assert_eq!(latest.as_deref(), Some("0.19.0"));
        }
        UpdateVerifyStep::Entry => panic!("指纹未变且目标未达成时必须上报没落地"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// 指纹确实变了 → 升级已落地，继续核验入口（不再看版本是否等于目标）。
#[test]
fn changed_fingerprint_goes_straight_to_entry_verification() {
    let dir = probe_profile("moved", LOCK_CATALOG, Some("0.19.0"));
    let step = update_verify_step(
        &dir,
        "dsh-probe",
        Some("catalog: @ 0.17.0"),
        Some("0.20.0"),
        || None,
    );
    assert!(matches!(step, UpdateVerifyStep::Entry));
    std::fs::remove_dir_all(&dir).ok();
}
