use super::*;

#[cfg(test)]
pub(super) mod clone_tests {
    use super::super::*;
    use std::path::{Path, PathBuf};

    /// 在 profiles 根目录下构造一个最小源档案目录，返回其路径。
    fn scaffold_source(root: &Path, id: &str) -> PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            format!(r#"{{"name":"dsh-profile-{id}","private":true}}"#),
        )
        .unwrap();
        std::fs::write(dir.join("cordis.patch.yml"), "# patch\n[]\n").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/deep.txt"), "nested content").unwrap();
        dir
    }

    #[test]
    fn clone_produces_independent_copy_with_incremented_name() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        let source = scaffold_source(&root, "web");
        std::fs::write(source.join(".harness.pid"), "12345").unwrap();
        std::fs::write(source.join(".harness-nightly.pid"), "23456").unwrap();

        let profile = clone_with_root(&root, "web", None).unwrap();
        assert_eq!(profile.id, "web-1");
        assert!(!profile.default);
        assert!(!profile.active);

        let dst = root.join("web-1");
        assert!(dst.is_dir(), "cloned dir must exist");
        assert!(dst.join("package.json").is_file());
        assert!(dst.join("cordis.patch.yml").is_file());
        assert!(dst.join("sub/deep.txt").is_file());
        assert!(!dst.join(".harness.pid").exists());
        assert!(!dst.join(".harness-nightly.pid").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_skips_taken_names() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        scaffold_source(&root, "web");
        std::fs::create_dir_all(root.join("web-1")).unwrap();
        std::fs::write(
            root.join("web-1/package.json"),
            r#"{"name":"dsh-profile-web-1"}"#,
        )
        .unwrap();

        let profile = clone_with_root(&root, "web", None).unwrap();
        assert_eq!(profile.id, "web-2");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_rewrites_manifest_name() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        scaffold_source(&root, "web");

        let profile = clone_with_root(&root, "web", None).unwrap();
        let dst = root.join(&profile.id);
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dst.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], format!("dsh-profile-{}", profile.id));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_rejects_traversal_id() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-traversal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        scaffold_source(&root, "web");

        let err = clone_with_root(&root, "..", None).unwrap_err();
        assert!(
            err.contains("INVALID_ID") || err.contains("INVALID"),
            "expected traversal rejection, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_of_missing_source_returns_not_found() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");

        let err = clone_with_root(&root, "nonexistent", None).unwrap_err();
        assert!(
            err.contains("PROFILE_NOT_FOUND"),
            "expected PROFILE_NOT_FOUND, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_purges_carried_pnpm_metadata() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-clone-pnpm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        scaffold_source(&root, "web");
        let nm = root.join("web/node_modules");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(
            nm.join(".modules.yaml"),
            "lockfileVersion: '9.0'\nstoreDir: /old/store\n",
        )
        .unwrap();

        let profile = clone_with_root(&root, "web", None).unwrap();
        let dst_nm = root.join(&profile.id).join("node_modules");
        assert!(dst_nm.is_dir(), "node_modules should be copied");
        assert!(
            !dst_nm.join(".modules.yaml").exists(),
            "carried .modules.yaml must be purged"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::*;

    #[test]
    fn prepare_at_rereads_the_explicit_profile_without_creating_missing_directories() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("profiles/beta");
        assert!(!prepare_at(home.path(), "beta").unwrap());
        assert!(!dir.exists());
        assert!(prepare_at(home.path(), "../beta")
            .unwrap_err()
            .starts_with("INVALID_ID:"));

        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("package.json");
        fs::write(
            &path,
            r#"{"dependencies":{"user-plugin":"1.0.0"},"dsh":{"profile":{"bundles":["user-plugin"]}}}"#,
        )
        .unwrap();
        let patch = dir.join("cordis.patch.yml");
        fs::write(&patch, "# user patch\n[]\n").unwrap();
        assert!(prepare_at(home.path(), "beta").unwrap());
        let repaired = fs::read_to_string(&path).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "user-plugin"
            ])
        );
        assert_eq!(manifest["dependencies"]["user-plugin"], "1.0.0");
        assert!(!prepare_at(home.path(), "beta").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), repaired);

        fs::write(&path, "{ broken").unwrap();
        assert!(prepare_at(home.path(), "beta")
            .unwrap_err()
            .starts_with("PROFILE_MANIFEST_PARSE_FAILED:"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ broken");
        assert_eq!(
            fs::read_to_string(patch).unwrap(),
            format!("# user patch\n{}", plugin_market_entry_yaml())
        );
    }

    #[test]
    fn normalize_id_lowercases_and_joins() {
        assert_eq!(normalize_profile_id("My Work Space"), "my-work-space");
        assert_eq!(normalize_profile_id("  dev--stage  "), "dev-stage");
        assert_eq!(normalize_profile_id("中文档案"), "");
        assert_eq!(normalize_profile_id("a_b-c"), "a-b-c");
    }

    #[test]
    fn parse_workspace_document_accepts_a_single_document() {
        let (value, normalized) =
            parse_workspace_document("packages:\n  - .\nnodeLinker: hoisted\n").unwrap();
        assert!(!normalized);
        assert_eq!(
            value.get("nodeLinker").and_then(Value::as_str),
            Some("hoisted")
        );
    }

    /// issue #526：手工/工具拼接出的 `---` 多文档文件必须被归一化成单文档，
    /// 否则 pnpm 与 serde_yaml 都读不了，插件安装在启动阶段直接失败。
    #[test]
    fn parse_workspace_document_merges_multiple_documents() {
        let multi = "packages:\n  - .\nnodeLinker: hoisted\n---\nautoInstallPeers: false\n";
        let (value, normalized) = parse_workspace_document(multi).unwrap();

        assert!(normalized, "多文档必须标记为需要回写，否则 pnpm 仍读不了");
        let mapping = value.as_mapping().unwrap();
        assert_eq!(mapping.len(), 3, "{mapping:?}");
        assert_eq!(
            value
                .get("packages")
                .and_then(Value::as_sequence)
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(
            value.get("autoInstallPeers").and_then(Value::as_bool),
            Some(false)
        );
    }

    /// 后者覆盖前者：多文档合并按 YAML「后写覆盖」直觉。
    #[test]
    fn parse_workspace_document_later_document_wins() {
        let (value, normalized) =
            parse_workspace_document("nodeLinker: hoisted\n---\nnodeLinker: isolated\n").unwrap();
        assert!(normalized);
        assert_eq!(
            value.get("nodeLinker").and_then(Value::as_str),
            Some("isolated")
        );
    }

    /// 非映射文档（序列/标量）无法安全合并，保留原始解析错误。
    #[test]
    fn parse_workspace_document_rejects_non_mapping_documents() {
        assert!(parse_workspace_document("a: 1\n---\n- not\n- a\n- map\n").is_err());
    }

    /// 真正的语法错误（issue #49 的重复映射键）不能被当成「多文档」而带病归一化。
    #[test]
    fn parse_workspace_document_keeps_real_syntax_errors() {
        let duplicate = "allowBuilds:\n  node-pty: true\n  node-pty: true\n";
        assert!(parse_workspace_document(duplicate).is_err());
    }

    #[test]
    fn release_age_excludes_merge_every_exact_package_without_expanding_ranges() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-policy-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pnpm-workspace.yaml");
        std::fs::write(&path, "packages:\n  - .\nnodeLinker: hoisted\nminimumReleaseAgeExclude:\n  - foo@^1.0.0\n  - '@scope/pkg@2.0.0'\n  - foo@1.2.3\n  - foo@1.2.3 || 1.3.0\n  - '@scope/pkg@2.1.0'\n  - '@scope/*@3.0.0'\n  - '@scope/other@3.1.0'\n  - zod@4.4.3\n").unwrap();
        release_age_excludes_at(&dir, &["zod@4.4.3".to_string()]).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        let document: Value = serde_yaml::from_str(&first).unwrap();
        let entries: Vec<&str> = document["minimumReleaseAgeExclude"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap())
            .collect();
        assert_eq!(
            entries,
            vec![
                "foo@^1.0.0 || 1.2.3 || 1.3.0",
                "@scope/pkg@2.0.0 || 2.1.0",
                "@scope/*@3.0.0",
                "@scope/other@3.1.0",
                "zod@4.4.3"
            ]
        );
        assert_eq!(document["nodeLinker"].as_str(), Some("hoisted"));
        release_age_excludes_at(
            &dir,
            &["foo@1.4.0".to_string(), "@scope/pkg@2.1.0".to_string()],
        )
        .unwrap();
        let merged = std::fs::read_to_string(&path).unwrap();
        let document: Value = serde_yaml::from_str(&merged).unwrap();
        assert_eq!(
            document["minimumReleaseAgeExclude"][0].as_str(),
            Some("foo@^1.0.0 || 1.2.3 || 1.3.0 || 1.4.0")
        );
        release_age_excludes_at(&dir, &["zod@4.4.3".to_string(), "foo@1.4.0".to_string()]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), merged);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn release_age_excluded_reads_exact_or_branches_not_ranges_or_other_packages() {
        let sequence: Value = serde_yaml::from_str(
            "- foo@^1.0.0 || 1.2.3 || 1.3.0\n- '@scope/pkg@2.0.0 || 2.1.0'\n- '@scope/*@3.0.0'\n",
        )
        .unwrap();
        let sequence = sequence.as_sequence().unwrap();
        for entry in [
            "foo@1.2.3",
            "foo@1.3.0",
            "@scope/pkg@2.0.0",
            "@scope/pkg@2.1.0",
        ] {
            assert!(release_age_excluded(sequence, entry), "{entry}");
        }
        for entry in [
            "foo@1.1.0",
            "foo@1.2.30",
            "foo@1.4.0",
            "@scope/other@2.1.0",
            "@scope/other@3.0.0",
        ] {
            assert!(!release_age_excluded(sequence, entry), "{entry}");
        }
    }

    #[test]
    fn display_name_strips_manifest_prefix() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 无 manifest → 回落 id
        assert_eq!(manifest_display_name(&dir, "beta"), "Beta");
        // manifest 带 dsh-profile- 前缀 → 剥离后首字母大写
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"dsh-profile-beta","private":true}"#,
        )
        .unwrap();
        assert_eq!(manifest_display_name(&dir, "beta"), "Beta");
        // 非标准 name → 原样
        std::fs::write(dir.join("package.json"), r#"{"name":"my-profile"}"#).unwrap();
        assert_eq!(manifest_display_name(&dir, "beta"), "My-profile");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn init_profile_dir_scaffolds_official_shape() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        init_profile_dir(&dir, "beta").unwrap();

        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], "dsh-profile-beta");
        assert_eq!(manifest["dependencies"], serde_json::json!({}));
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app", "@deepseek-ai/dsh-experimental-tool-worktree", "@deepseek-ai/dsh-experimental-plugin-market-bundle"])
        );
        assert!(dir.join("cordis.patch.yml").is_file());
        assert!(dir.join("pnpm-workspace.yaml").is_file());
        let npmrc = std::fs::read_to_string(dir.join(".npmrc")).unwrap();
        assert!(npmrc.contains("confirmModulesPurge=false"));

        // 幂等：再次初始化不报错、不重复写 .npmrc
        init_profile_dir(&dir, "beta").unwrap();
        let npmrc2 = std::fs::read_to_string(dir.join(".npmrc")).unwrap();
        assert_eq!(npmrc, npmrc2);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn desktop_bootstrap_creates_official_shape_once() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-profile-tauri-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");

        ensure_desktop_profile_with_root(&root).unwrap();
        assert_eq!(DESKTOP_PROFILE, "desktop");
        let dir = root.join(DESKTOP_PROFILE);
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], "dsh-profile-desktop");
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app", "@deepseek-ai/dsh-experimental-tool-worktree", "@deepseek-ai/dsh-experimental-plugin-market-bundle"])
        );
        assert!(dir.join("cordis.patch.yml").is_file());
        assert!(dir.join("pnpm-workspace.yaml").is_file());
        let npmrc = std::fs::read_to_string(dir.join(".npmrc")).unwrap();
        assert!(npmrc.contains("confirmModulesPurge=false"));

        // 幂等：目录已存在时直接复用，绝不覆盖或自动恢复用户改动
        std::fs::write(dir.join("cordis.patch.yml"), "# user edit\n[]\n").unwrap();
        ensure_desktop_profile_with_root(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("cordis.patch.yml")).unwrap(),
            "# user edit\n[]\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn market_source_is_seeded_once_and_preserves_user_patch_entries() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join("package.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string(&web_profile_manifest("tauri")).unwrap(),
        )
        .unwrap();
        let patch_path = dir.path().join("cordis.patch.yml");
        let original = "# user edits\n- id: ui-theme\n  config:\n    preference: dark\n";
        std::fs::write(&patch_path, original).unwrap();

        assert!(ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        let seeded = std::fs::read_to_string(&patch_path).unwrap();
        assert!(seeded.starts_with(original));
        let parsed = crate::service::plugin::parse_patch_layer(&seeded).unwrap();
        let entries = parsed.as_sequence().unwrap();
        assert_eq!(entries.len(), 2);
        let market = entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(PLUGIN_MARKET_ENTRY_ID))
            .unwrap();
        assert_eq!(
            market
                .get("config")
                .and_then(|config| config.get("indexes"))
                .and_then(Value::as_sequence),
            Some(&vec![Value::String(DEFAULT_PLUGIN_MARKET_INDEX.to_string())])
        );

        assert!(!ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        assert_eq!(std::fs::read_to_string(&patch_path).unwrap(), seeded);
    }

    #[test]
    fn market_source_respects_existing_plugin_market_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            serde_json::to_string(&web_profile_manifest("tauri")).unwrap(),
        )
        .unwrap();
        let patch_path = dir.path().join("cordis.patch.yml");
        let original = "- id: plugin-market\n  config:\n    indexes:\n      - https://example.com/custom.json\n";
        std::fs::write(&patch_path, original).unwrap();

        assert!(ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        assert_eq!(std::fs::read_to_string(&patch_path).unwrap(), original);
        assert!(!ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        assert_eq!(std::fs::read_to_string(&patch_path).unwrap(), original);
    }

    #[test]
    fn market_source_leaves_broken_patch_untouched() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            serde_json::to_string(&web_profile_manifest("tauri")).unwrap(),
        )
        .unwrap();
        let patch_path = dir.path().join("cordis.patch.yml");
        let original = "not: [valid";
        std::fs::write(&patch_path, original).unwrap();

        let error = ensure_profile_core_bundles(dir.path(), "tauri").unwrap_err();
        assert!(error.starts_with("PROFILE_PATCH_PARSE_FAILED:"));
        assert_eq!(std::fs::read_to_string(&patch_path).unwrap(), original);
    }

    #[test]
    fn manifest_name_rewrite_is_atomic_and_leaves_no_temp_file() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"dsh-profile-tauri","private":true,"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","@deepseek-ai/dsh-web-app"]}}}"#,
        )
        .unwrap();

        rewrite_manifest_name(&dir, DESKTOP_PROFILE).unwrap();

        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], "dsh-profile-desktop");
        // 其余字段逐字节保留（其它插件/补丁条目不受影响）
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app"])
        );
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(temps.is_empty(), "temp files must be cleaned: {temps:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// issue #452 回归：`dsh plugin add` 会把缺 `package.json` 的目录按
    /// `DEFAULT_PROFILE_BUNDLES`（只有 dsh-base）初始化，留下「缺 web 层」的档案；
    /// 引导必须把核心层补回列表最前，且不动用户/内置插件条目与其它字段。
    #[test]
    fn core_bundles_restored_before_plugin_entries_without_touching_other_fields() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "name": "dsh-profile-tauri",
            "private": true,
            "dependencies": { "dsh-tauri-archive": "link:C:/app/resources/node_modules/dsh-tauri-archive" },
            "dsh": { "profile": { "bundles": ["@deepseek-ai/dsh-base", "dsh-tauri-archive", "dsh-better-sidebar"] } }
        });
        std::fs::write(
            dir.join("package.json"),
            format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
        )
        .unwrap();

        assert!(ensure_profile_core_bundles(&dir, "tauri").unwrap());

        let repaired: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        // 核心层回到最前（顺序 = 补丁层应用顺序：base 先、web-app 后），用户插件保序
        assert_eq!(
            repaired["dsh"]["profile"]["bundles"],
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "dsh-tauri-archive",
                "dsh-better-sidebar"
            ])
        );
        // 依赖声明、名称等其它字段原样保留
        assert_eq!(repaired["name"], "dsh-profile-tauri");
        assert_eq!(
            repaired["dependencies"]["dsh-tauri-archive"],
            "link:C:/app/resources/node_modules/dsh-tauri-archive"
        );

        // 幂等：已含核心层的档案不再写盘（内容逐字节不变）
        let before = std::fs::read_to_string(dir.join("package.json")).unwrap();
        assert!(!ensure_profile_core_bundles(&dir, "tauri").unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("package.json")).unwrap(),
            before
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn core_bundles_disable_legacy_official_schedule_without_removing_dependencies() {
        for bundles in [
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "dsh-tauri-archive",
                "user-plugin",
                "@deepseek-ai/dsh-experimental-schedule-bundle"
            ]),
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-schedule-bundle",
                "dsh-tauri-archive",
                "user-plugin",
                "@deepseek-ai/dsh-experimental-schedule-bundle"
            ]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("package.json");
            let mut expected = serde_json::json!({
                "name": "dsh-profile-tauri",
                "private": true,
                "dependencies": {
                    "@deepseek-ai/dsh-experimental-schedule-bundle": "0.2.0-rc.2",
                    "user-plugin": "1.0.0"
                },
                "dsh": { "profile": { "bundles": bundles, "custom": "keep" } }
            });
            std::fs::write(&path, serde_json::to_string(&expected).unwrap()).unwrap();
            expected["dsh"]["profile"]["bundles"] = serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "dsh-tauri-archive",
                "user-plugin"
            ]);

            assert!(ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
            let repaired = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&repaired).unwrap(),
                expected
            );
            assert!(!ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), repaired);
        }
    }

    #[test]
    fn official_default_bundles_are_seeded_once_and_respect_user_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("package.json");
        let original = serde_json::json!({
            "name": "dsh-profile-tauri",
            "private": true,
            "dependencies": {},
            "dsh": { "profile": { "bundles": [
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "user-plugin"
            ] } }
        });
        std::fs::write(&path, serde_json::to_string(&original).unwrap()).unwrap();

        assert!(ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        let seeded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            seeded["dsh"]["profile"]["bundles"],
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "user-plugin"
            ])
        );
        assert!(dir.path().join(PROFILE_DEFAULTS_MARKER).is_file());

        // 用户在官方插件页关闭默认 bundle，并移除默认市场配置
        let mut disabled = seeded.clone();
        disabled["dsh"]["profile"]["bundles"] = serde_json::json!([
            "@deepseek-ai/dsh-base",
            "@deepseek-ai/dsh-web-app",
            "user-plugin"
        ]);
        let disabled_raw = format!("{}\n", serde_json::to_string_pretty(&disabled).unwrap());
        std::fs::write(&path, &disabled_raw).unwrap();
        let patch_path = dir.path().join("cordis.patch.yml");
        let user_patch = "# user edit\n[]\n";
        std::fs::write(&patch_path, user_patch).unwrap();

        assert!(!ensure_profile_core_bundles(dir.path(), "tauri").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), disabled_raw);
        assert_eq!(std::fs::read_to_string(&patch_path).unwrap(), user_patch);
    }

    /// 非 web 表面（CLI 的 headless/acp/sdk 档案）不参与 web 层补齐：web 层与其
    /// 存在同名 insert（`code-runtime`），叠加会 duplicate loader entry 硬崩溃。
    #[test]
    fn core_bundles_repair_skips_non_web_surfaces() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-surface-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = r#"{"name":"dsh-profile-headless","private":true,"dependencies":{},"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","@deepseek-ai/dsh-headless","@deepseek-ai/dsh-experimental-schedule-bundle"]}}}"#;
        std::fs::write(dir.join("package.json"), raw).unwrap();

        assert!(!ensure_profile_core_bundles(&dir, "headless").unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("package.json")).unwrap(),
            raw,
            "non-web surface profile must stay untouched"
        );
        assert!(
            !dir.join("cordis.patch.yml").exists(),
            "non-web surface profile must not receive the plugin market source"
        );
        assert!(!dir.join(PROFILE_DEFAULTS_MARKER).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 目录存在但清单缺失（初始化中断 / 外部 mkdir / 被清理）→ 补写官方 web 模板清单。
    #[test]
    fn core_bundles_seeded_when_manifest_is_missing() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!dir.join("package.json").exists());

        assert!(ensure_profile_core_bundles(&dir, "tauri").unwrap());

        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["name"], "dsh-profile-tauri");
        assert_eq!(manifest["private"], true);
        assert_eq!(manifest["dependencies"], serde_json::json!({}));
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app", "@deepseek-ai/dsh-experimental-tool-worktree", "@deepseek-ai/dsh-experimental-plugin-market-bundle"])
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 清单可损坏但可能承载用户数据：解析失败时只报错，绝不静默重建/改写。
    #[test]
    fn core_bundles_repair_refuses_to_clobber_corrupt_manifest() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-profile-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for raw in [
            "{ not json",
            "[]",
            r#"{"dsh":"x"}"#,
            r#"{"dsh":{"profile":"y"}}"#,
        ] {
            std::fs::write(dir.join("package.json"), raw).unwrap();
            assert!(
                ensure_profile_core_bundles(&dir, "tauri").is_err(),
                "corrupt manifest {raw:?} must be reported, not rewritten"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("package.json")).unwrap(),
                raw,
                "corrupt manifest {raw:?} must stay untouched"
            );
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 首装引导必须修复「目录已存在但缺 web 层」的半初始化档案（issue #452 形态）。
    #[test]
    fn desktop_bootstrap_repairs_partially_initialized_profile() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-profile-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("profiles");
        let dir = root.join(DESKTOP_PROFILE);
        std::fs::create_dir_all(&dir).unwrap();
        // `dsh plugin add` 的初始化产物：只有 dsh-base + 插件，没有任何 web 层
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"dsh-profile-tauri","private":true,"dependencies":{"dsh-tauri":"link:C:/app/resources/node_modules/dsh-tauri"},"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","dsh-tauri"]}}}"#,
        )
        .unwrap();

        ensure_desktop_profile_with_root(&root).unwrap();

        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!([
                "@deepseek-ai/dsh-base",
                "@deepseek-ai/dsh-web-app",
                "@deepseek-ai/dsh-experimental-tool-worktree",
                "@deepseek-ai/dsh-experimental-plugin-market-bundle",
                "dsh-tauri"
            ])
        );
        // 档案的其余文件同样补齐（半初始化目录 → 完整档案）
        assert!(dir.join("cordis.patch.yml").is_file());
        assert!(dir.join("pnpm-workspace.yaml").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reset_wipes_profile_data_but_keeps_sessions() {
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-profile-reset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let profiles_root = tmp.join("profiles");
        let sessions = tmp.join("sessions");

        // 档案：模板初始化后再塞入用户数据（插件依赖）
        init_profile_dir(&profiles_root.join("web"), "web").unwrap();
        std::fs::write(
            profiles_root.join("web").join("package.json"),
            r#"{"name":"dsh-profile-web","dependencies":{"some-plugin":"1.2.3"}}"#,
        )
        .unwrap();
        // 会话位于档案目录之外，重置不得触碰
        std::fs::create_dir_all(sessions.join("_no-cwd")).unwrap();
        std::fs::write(sessions.join("_no-cwd").join("s1.json"), "{}").unwrap();

        reset_with_root(&profiles_root, "web").unwrap();

        // 用户数据被清空，清单回到模板形态（dependencies 为空）
        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(profiles_root.join("web").join("package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["name"], "dsh-profile-web");
        assert_eq!(manifest["dependencies"], serde_json::json!({}));
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-web-app", "@deepseek-ai/dsh-experimental-tool-worktree", "@deepseek-ai/dsh-experimental-plugin-market-bundle"])
        );
        // 会话数据完整保留
        assert!(sessions.join("_no-cwd").join("s1.json").is_file());

        // 目录不存在时也能初始化出干净档案（全新安装/被外部清理）
        reset_with_root(&profiles_root, "fresh").unwrap();
        assert!(profiles_root.join("fresh").join("package.json").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 路径穿越回归：`..`、`.`、绝对路径、含分隔符的 id 一律在 remove 前被拦截，
    /// 绝不进入 `remove_dir_all`（防 `remove_profile("..")` 删到 $DSH_HOME 本级）。
    #[test]
    fn remove_rejects_path_traversal_ids() {
        for bad in ["..", ".", "../x", "/etc", "a/b", "..\\x", "a\\b"] {
            assert!(
                fs_guard::validate_id(bad).is_err(),
                "id {bad:?} 必须被字符集白名单拦截"
            );
        }
        for good in ["web", "my-profile", "dsh-1.2.3"] {
            assert!(fs_guard::validate_id(good).is_ok(), "id {good:?} 应合法");
        }
        // safe_remove_target 对不存在目标拒绝（不触发删除）
        // nosemgrep
        let tmp = std::env::temp_dir().join(format!("dsh-profile-guard-{}", std::process::id()));
        let root = tmp.join("profiles");
        std::fs::create_dir_all(&root).unwrap();
        let res = std::panic::catch_unwind(|| {
            std::fs::create_dir_all(root.join("web")).unwrap();
            let ok = crate::service::fs_guard::safe_remove_target(&root, "web");
            assert!(ok.is_ok(), "存在的合法目录应通过守卫: {ok:?}");
            let bad = crate::service::fs_guard::safe_remove_target(&root, "..");
            assert!(bad.is_err(), "`..` 必须被拒绝");
        });
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(res.is_ok(), "test panicked: {res:?}");
    }
}
