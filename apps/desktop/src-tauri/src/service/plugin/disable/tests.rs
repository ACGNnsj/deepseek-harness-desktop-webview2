
#[cfg(test)]
pub(super) mod tests {
    use super::super::*;
    use std::path::PathBuf;

    /// 构造临时 profile 目录并写入 package.json 清单（不含 patch 文件）。
    fn build_profile(test_name: &str, id: &str) -> PathBuf {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!(
            "dsh-disable-test-{}-{}-{}",
            test_name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "name": "dsh-profile-web",
            "private": true,
            "dependencies": {
                "dsh-better-sidebar": "1.0.0",
                "dshmarket": "2.0.0",
                "@deepseek-ai/dsh-base": "1.0.0"
            },
            "dsh": { "profile": { "bundles": ["dsh-better-sidebar", "dshmarket", "@deepseek-ai/dsh-base"] } }
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        dir
    }

    fn read_patch(profile: &Path) -> String {
        fs::read_to_string(profile.join(PATCH_FILE)).unwrap_or_default()
    }

    fn write_patch(profile: &Path, content: &str) {
        fs::write(profile.join(PATCH_FILE), content).unwrap();
    }

    /// 构造带真实 bundle patch 的 profile：`(依赖键, 包内 name, bundle patch)`。
    fn build_bundle_profile(test_name: &str, packages: &[(&str, &str, &str)]) -> PathBuf {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!(
            "dsh-disable-bundle-{}-{}",
            test_name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut dependencies = serde_json::Map::new();
        let mut bundles = Vec::new();
        for (id, name, patch) in packages {
            dependencies.insert((*id).to_string(), serde_json::json!("1.0.0"));
            bundles.push(serde_json::json!(id));
            let package_dir = dir.join("node_modules").join(id);
            fs::create_dir_all(&package_dir).unwrap();
            fs::write(
                package_dir.join("package.json"),
                serde_json::json!({
                    "name": name,
                    "version": "1.0.0",
                    "dsh": { "bundle": { "patch": "./cordis.patch.yml" } }
                })
                .to_string(),
            )
            .unwrap();
            fs::write(package_dir.join("cordis.patch.yml"), patch).unwrap();
        }
        let manifest = serde_json::json!({
            "name": "dsh-profile-web",
            "private": true,
            "dependencies": dependencies,
            "dsh": { "profile": { "bundles": bundles } }
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        dir
    }

    fn patch_ids(profile: &Path) -> Vec<String> {
        read_patch(profile)
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- id: "))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn disable_writes_patch_override_and_keeps_bundles() {
        let profile = build_profile("write-patch", "a");
        let before = fs::read_to_string(profile.join("package.json")).unwrap();
        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));
        assert!(read_patch(&profile).contains("disabled: true"));
        // 组合包选择与依赖一律不动
        assert_eq!(
            fs::read_to_string(profile.join("package.json")).unwrap(),
            before
        );

        // 重复禁用：幂等，第二次不再写盘
        assert!(!add_patch_disable(&profile, "dsh-better-sidebar").unwrap());

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_rejects_non_sequence_patch_without_overwriting() {
        let profile = build_profile("unsupported-shape", "m");
        for original in [
            "logLevel: debug\n",
            "{}\n",
            "existing patch content\n",
            "true\n",
            "42\n",
            "!custom {config: keep}\n",
        ] {
            write_patch(&profile, original);
            let result = disable_plugin_at(&profile, "dsh-better-sidebar");
            assert_eq!(
                fs::read(profile.join(PATCH_FILE)).unwrap(),
                original.as_bytes(),
                "patch was overwritten for {original:?}"
            );
            assert_eq!(
                result.unwrap_err(),
                "DISABLE_PATCH_UNSUPPORTED_SHAPE: cordis.patch.yml top level is not a list"
            );
        }
        fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn disable_rejects_unreadable_patch_without_overwriting() {
        let profile = build_profile("unreadable-patch", "o");
        let original = [0xff, 0xfe];
        fs::write(profile.join(PATCH_FILE), original).unwrap();
        let result = disable_plugin_at(&profile, "dsh-better-sidebar");
        assert_eq!(fs::read(profile.join(PATCH_FILE)).unwrap(), original);
        assert!(result
            .unwrap_err()
            .starts_with("DISABLE_PATCH_READ_FAILED:"));
        fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn disable_initializes_empty_patch_documents() {
        let profile = build_profile("empty-documents", "n");
        let expected: serde_yaml_ng::Value =
            serde_yaml_ng::from_str("- id: dsh-better-sidebar\n  disabled: true\n").unwrap();
        for original in [
            "",
            " \n",
            "# empty patch\n",
            "null\n",
            "~\n",
            "---\n",
            "[]\n",
        ] {
            write_patch(&profile, original);
            disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
            let actual: serde_yaml_ng::Value = serde_yaml_ng::from_str(&read_patch(&profile)).unwrap();
            assert_eq!(actual, expected, "unexpected patch for {original:?}");
        }
        fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn disable_keeps_other_config_of_matching_entry() {
        let profile = build_profile("patch-update", "b");
        write_patch(
            &profile,
            "- id: dsh-better-sidebar\n  disabled: false\n  logLevel: debug\n",
        );
        assert!(add_patch_disable(&profile, "dsh-better-sidebar").unwrap());

        let content = read_patch(&profile);
        assert!(content.contains("logLevel: debug"));
        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));
        // 命中条目而不是追加新条目
        assert_eq!(content.matches("dsh-better-sidebar").count(), 1);
        assert!(!content.contains("disabled: false"));

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_appends_entry_after_unrelated_ones() {
        let profile = build_profile("patch-append", "c");
        write_patch(&profile, "- id: dshmarket\n  foo: bar\n");
        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        let content = read_patch(&profile);
        assert!(content.contains("dshmarket"));
        assert!(content.contains("foo: bar"));
        let targets = load_patch_disabled(&profile);
        assert!(targets.contains("dsh-better-sidebar"));
        assert!(!targets.contains("dshmarket"));

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn enable_strips_disable_and_keeps_other_config() {
        let profile = build_profile("patch-strip", "d");
        write_patch(
            &profile,
            "- id: dsh-better-sidebar\n  disabled: true\n- id: dshmarket\n  disabled: true\n- id: dsh-tauri-archive\n  foo: bar\n",
        );
        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        let content = read_patch(&profile);
        assert!(!content.contains("dsh-better-sidebar"));
        assert!(content.contains("foo: bar"));
        let targets = load_patch_disabled(&profile);
        assert!(targets.contains("dshmarket"));
        assert!(!targets.contains("dsh-better-sidebar"));
        // 幂等
        let err = enable_plugin_at(&profile, "dsh-better-sidebar").unwrap_err();
        assert!(err.contains("ENABLE_NOT_DISABLED"));

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_enable_round_trip_restores_original_patch() {
        let profile = build_profile("round-trip", "e");
        write_patch(&profile, "- id: dshmarket\n  foo: bar\n");
        let before = read_patch(&profile);
        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));
        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&read_patch(&profile)).unwrap();
        let expected: serde_yaml_ng::Value = serde_yaml_ng::from_str(&before).unwrap();
        assert_eq!(doc, expected);

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_keeps_js_expressions_of_other_entries() {
        let profile = build_profile("js-disable", "p");
        write_patch(
            &profile,
            "- id: dshmarket\n  config:\n    token: !!js process.env.TOKEN\n",
        );
        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        assert_eq!(
            read_patch(&profile),
            "- id: dshmarket\n  config:\n    token: !!js process.env.TOKEN\n- id: dsh-better-sidebar\n  disabled: true\n"
        );
        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn enable_keeps_js_expressions_of_other_entries() {
        let profile = build_profile("js-enable", "q");
        write_patch(
            &profile,
            "- id: dsh-better-sidebar\n  disabled: true\n- id: dshmarket\n  config:\n    token: !!js process.env.TOKEN\n",
        );
        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        assert_eq!(
            read_patch(&profile),
            "- id: dshmarket\n  config:\n    token: !!js process.env.TOKEN\n"
        );
        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_internal_plugin_is_rejected() {
        let profile = build_profile("internal-reject", "f");
        let err = disable_plugin_at(&profile, "@deepseek-ai/dsh-base").unwrap_err();
        assert!(err.contains("DISABLE_INTERNAL_PLUGIN"));
        assert!(!profile.join(PATCH_FILE).exists());

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn disable_not_installed_is_rejected() {
        let profile = build_profile("not-installed", "g");
        let err = disable_plugin_at(&profile, "dsh-not-exist").unwrap_err();
        assert!(err.contains("DISABLE_NOT_INSTALLED"));
        assert!(!profile.join(PATCH_FILE).exists());

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn enable_not_disabled_is_rejected() {
        let profile = build_profile("not-disabled", "h");
        let err = enable_plugin_at(&profile, "dsh-better-sidebar").unwrap_err();
        assert!(err.contains("ENABLE_NOT_DISABLED"));

        let _ = fs::remove_dir_all(&profile);
    }

    /// `load_patch_disabled` 只收集带真值 `disabled` 字段的条目目标；
    /// `disabled: false`、无 disabled 字段、非映射条目都不算禁用。
    #[test]
    fn load_patch_disabled_collects_only_true_disables() {
        let profile = build_profile("patch-collect", "i");
        write_patch(
            &profile,
            "- id: dshmarket\n  disabled: true\n- id: dsh-better-sidebar\n  disabled: false\n- id: dsh-tauri-archive\n  config: 1\n- plain-string\n",
        );
        let targets = load_patch_disabled(&profile);
        assert!(targets.contains("dshmarket"));
        assert!(!targets.contains("dsh-better-sidebar"));
        assert!(!targets.contains("dsh-tauri-archive"));

        // nosemgrep
        assert!(load_patch_disabled(&std::env::temp_dir()).is_empty());
        let broken = build_profile("patch-broken", "j");
        write_patch(&broken, "not: [valid");
        assert!(load_patch_disabled(&broken).is_empty());
        fs::remove_dir_all(&broken).ok();

        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn load_patch_disabled_respects_last_disabled_value() {
        let profile = build_profile("patch-order", "t");
        write_patch(
            &profile,
            "- id: dshmarket\n  disabled: true\n- id: dshmarket\n  disabled: false\n",
        );
        let targets = load_patch_disabled(&profile);
        assert!(!targets.contains("dshmarket"));

        write_patch(
            &profile,
            "- id: dshmarket\n  disabled: false\n- id: dshmarket\n  disabled: true\n",
        );
        assert!(load_patch_disabled(&profile).contains("dshmarket"));
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn reconcile_skips_bundle_with_later_enabled_override() {
        let profile = build_bundle_profile(
            "reconcile-order",
            &[(
                "dsh-ops",
                "dsh-ops",
                "- insert:\n    - id: dsh-ops-shell\n      name: dsh-ops/shell\n    - id: dsh-ops-file\n      name: dsh-ops/file\n",
            )],
        );
        write_patch(
            &profile,
            "- id: dsh-ops-shell\n  disabled: true\n- id: dsh-ops-file\n  disabled: true\n- id: dsh-ops-file\n  disabled: false\n",
        );
        assert!(reconcile_disabled_bundles(&profile).unwrap().is_empty());
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(bundles_include(&manifest, "dsh-ops").unwrap());
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn override_name_does_not_cancel_other_entry_id_state() {
        let profile = build_bundle_profile(
            "name-entry-separation",
            &[(
                "dsh-ops",
                "dsh-ops",
                "- insert:\n    - id: dsh-ops\n      name: dsh-ops/shell\n    - id: file\n      name: dsh-ops/file\n",
            )],
        );
        write_patch(
            &profile,
            "- id: dsh-ops\n  disabled: false\n- id: file\n  name: dsh-ops\n  disabled: true\n",
        );
        assert!(reconcile_disabled_bundles(&profile).unwrap().is_empty());
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(bundles_include(&manifest, "dsh-ops").unwrap());
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn name_only_override_still_disables_package_without_entry_ids() {
        let profile = build_profile("name-fallback", "u");
        let pkg_dir = profile.join("node_modules").join("dsh-better-sidebar");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"better-sidebar","version":"1.0.0"}"#,
        )
        .unwrap();
        write_patch(&profile, "- name: better-sidebar\n  disabled: true\n");
        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn disable_bundle_keeps_selection_when_patch_write_fails() {
        let profile = build_bundle_profile(
            "disable-write-failure",
            &[(
                "ds-bot",
                "ds-bot",
                "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: bot\n      name: ds-bot\n",
            )],
        );
        write_patch(
            &profile,
            "- insert:\n    - id: bot-dev\n      name: ds-bot\n",
        );
        let patch_path = profile.join(PATCH_FILE);
        let mut permissions = fs::metadata(&patch_path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&patch_path, permissions).unwrap();
        assert!(disable_plugin_at(&profile, "ds-bot").is_err());
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(bundles_include(&manifest, "ds-bot").unwrap());
        let mut permissions = fs::metadata(&patch_path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&patch_path, permissions).unwrap();
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn disable_bundle_preserves_disabled_user_insert() {
        let profile = build_bundle_profile(
            "disable-manual-insert",
            &[(
                "ds-bot",
                "ds-bot",
                "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: bot\n      name: ds-bot\n",
            )],
        );
        write_patch(
            &profile,
            "- insert:\n    - id: bot-dev\n      name: ds-bot\n",
        );
        disable_plugin_at(&profile, "ds-bot").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "ds-bot").unwrap());
        let targets = load_patch_disabled(&profile);
        assert!(targets.contains("bot-dev"));
        assert!(!targets.contains("bot"));
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn reconcile_keeps_disabled_user_insert() {
        let profile = build_bundle_profile(
            "reconcile-manual-insert",
            &[(
                "ds-bot",
                "ds-bot",
                "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: bot\n      name: ds-bot\n",
            )],
        );
        write_patch(
            &profile,
            "- insert:\n    - id: bot-dev\n      name: ds-bot\n- id: bot\n  disabled: true\n- id: bot-dev\n  disabled: true\n",
        );
        assert_eq!(
            reconcile_disabled_bundles(&profile).unwrap(),
            vec!["ds-bot".to_string()]
        );
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "ds-bot").unwrap());
        let targets = load_patch_disabled(&profile);
        assert!(targets.contains("bot-dev"));
        assert!(!targets.contains("bot"));
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn strip_patch_disable_preserves_non_mapping_and_false_or_nested_targets() {
        let profile = build_profile("patch-boundaries", "k");
        write_patch(
            &profile,
            "- dsh-better-sidebar\n- [dsh-better-sidebar]\n- id: other\n  config: {id: dsh-better-sidebar}\n  disabled: true\n- id: dsh-better-sidebar\n  disabled: false\n- dsh-better-sidebar: alias\n  disabled: true\n",
        );
        assert!(strip_patch_disable(&profile, "dsh-better-sidebar").unwrap());
        let patch = profile.join(PATCH_FILE);
        let content = fs::read_to_string(&patch).unwrap();
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&content).unwrap();
        let expected: serde_yaml_ng::Value = serde_yaml_ng::from_str(
            "- dsh-better-sidebar\n- [dsh-better-sidebar]\n- id: other\n  config: {id: dsh-better-sidebar}\n  disabled: true\n- id: dsh-better-sidebar\n  disabled: false\n- dsh-better-sidebar: alias\n",
        )
        .unwrap();
        assert_eq!(doc, expected);
        assert!(!strip_patch_disable(&profile, "dsh-better-sidebar").unwrap());
        assert_eq!(fs::read_to_string(&patch).unwrap(), content);
        fs::remove_dir_all(&profile).unwrap();
    }

    /// 别名匹配：patch 条目的 id 用包内 `name`（非依赖键）时同样命中。
    #[test]
    fn patch_disable_matches_package_json_name_alias() {
        let profile = build_profile("patch-alias", "l");
        let pkg_dir = profile.join("node_modules").join("dsh-better-sidebar");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"better-sidebar","version":"1.0.0"}"#,
        )
        .unwrap();
        write_patch(&profile, "- id: better-sidebar\n  disabled: true\n");

        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));
        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
        assert!(!read_patch(&profile).contains("better-sidebar"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 核心回归：覆盖项必须写 loader entry id（官方 `patchId`）；写 npm 包名
    /// 命中不了任何条目，禁用会「成功」但运行时照旧加载。
    #[test]
    fn patch_disable_writes_loader_entry_id_from_bundle_patch() {
        let profile = build_bundle_profile(
            "entry-id",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        assert!(add_patch_disable(&profile, "dshmarket").unwrap());

        assert_eq!(patch_ids(&profile), vec!["dsh-market".to_string()]);
        assert!(has_patch_disable(&profile, "dshmarket"));
        assert!(!add_patch_disable(&profile, "dshmarket").unwrap());

        enable_plugin_at(&profile, "dshmarket").unwrap();
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&read_patch(&profile)).unwrap();
        assert!(doc.as_sequence().unwrap().is_empty());
        assert!(!has_patch_disable(&profile, "dshmarket"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 一个包可能插入多个条目（`dsh-ops/*`）：禁用要覆盖全部，且不误伤同包顺带
    /// 插入的其它模块（同包顺带的 skill-filesystem）。
    #[test]
    fn patch_disable_covers_every_package_entry_and_ignores_foreign_inserts() {
        let profile = build_bundle_profile(
            "entries",
            &[
                (
                    "dsh-ops",
                    "dsh-ops",
                    "- insert:\n    - id: dsh-ops-shell\n      name: dsh-ops/shell\n    - id: dsh-ops-file\n      name: dsh-ops/file\n",
                ),
                (
                    "dsh-tauri-archive",
                    "dsh-tauri-archive",
                    "- insert:\n    - id: dsh-tauri-archive-skills\n      name: '@deepseek-ai/dsh-skill-filesystem'\n    - id: dsh-tauri-archive\n      name: dsh-tauri-archive\n",
                ),
            ],
        );
        assert!(add_patch_disable(&profile, "dsh-ops").unwrap());

        let ids = patch_ids(&profile);
        assert!(ids.contains(&"dsh-ops-shell".to_string()));
        assert!(ids.contains(&"dsh-ops-file".to_string()));
        assert!(has_patch_disable(&profile, "dsh-ops"));
        assert!(!has_patch_disable(&profile, "dsh-tauri-archive"));

        enable_plugin_at(&profile, "dsh-ops").unwrap();
        assert!(!read_patch(&profile).contains("dsh-ops-shell"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 旧版按包名写下的无效覆盖不再算「已禁用」，启用时顺带清掉。
    #[test]
    fn has_patch_disable_ignores_legacy_package_name_override() {
        let profile = build_bundle_profile(
            "legacy",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        write_patch(&profile, "- id: dshmarket\n  disabled: true\n");
        assert!(!has_patch_disable(&profile, "dshmarket"));

        assert!(add_patch_disable(&profile, "dshmarket").unwrap());
        assert!(read_patch(&profile).contains("id: dsh-market"));
        enable_plugin_at(&profile, "dshmarket").unwrap();
        assert!(patch_ids(&profile).is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn patch_disable_updates_existing_entry_override_in_place() {
        let profile = build_bundle_profile(
            "existing",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        write_patch(&profile, "- id: dsh-market\n  config:\n    theme: dark\n");
        assert!(add_patch_disable(&profile, "dshmarket").unwrap());

        let content = read_patch(&profile);
        assert_eq!(content.matches("id: dsh-market").count(), 1);
        assert!(content.contains("theme: dark"));
        assert!(content.contains("disabled: true"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 手写 insert 的插件（没有 bundle patch）同样按插入条目的 id 禁用。
    #[test]
    fn disable_targets_entries_inserted_by_profile_patch() {
        let profile = build_profile("profile-insert", "r");
        let pkg_dir = profile.join("node_modules").join("dsh-better-sidebar");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"better-sidebar","version":"1.0.0"}"#,
        )
        .unwrap();
        write_patch(
            &profile,
            "- insert:\n    - id: sidebar-dev\n      name: better-sidebar\n",
        );
        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();

        let content = read_patch(&profile);
        assert!(content.contains("id: sidebar-dev"));
        assert!(has_patch_disable(&profile, "dsh-better-sidebar"));

        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
        assert!(read_patch(&profile).contains("sidebar-dev"));
        assert!(!has_patch_disable(&profile, "dsh-better-sidebar"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 把 bundle 移出 `dsh.profile.bundles` 即关闭整个组合包；启用要补回。
    #[test]
    fn enable_restores_bundle_deselected_by_official_switch() {
        let profile = build_bundle_profile(
            "bundle-restored",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        let manifest_path = profile.join("package.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["dsh"]["profile"]["bundles"] = serde_json::json!([]);
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        enable_plugin_at(&profile, "dshmarket").unwrap();

        let manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            serde_json::json!(["dshmarket"])
        );

        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn disable_bundle_deselects_it_and_enable_restores_it() {
        let profile = build_bundle_profile(
            "disable-bundle",
            &[(
                "dsh-better-sidebar",
                "dsh-better-sidebar",
                "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: dsh-better-sidebar\n      name: dsh-better-sidebar\n",
            )],
        );

        disable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "dsh-better-sidebar").unwrap());
        assert!(patch_ids(&profile).is_empty());

        enable_plugin_at(&profile, "dsh-better-sidebar").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(bundles_include(&manifest, "dsh-better-sidebar").unwrap());
        assert!(patch_ids(&profile).is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn disable_bundle_cleans_legacy_patch_disable() {
        let profile = build_bundle_profile(
            "legacy-disable-bundle",
            &[(
                "ds-bot",
                "ds-bot",
                "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: bot\n      name: ds-bot\n",
            )],
        );
        write_patch(&profile, "- id: bot\n  disabled: true\n");

        disable_plugin_at(&profile, "ds-bot").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "ds-bot").unwrap());
        assert!(patch_ids(&profile).is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn reconcile_disabled_bundles_repairs_legacy_state() {
        let profile = build_bundle_profile(
            "reconcile-bundle",
            &[
                (
                    "ds-bot",
                    "ds-bot",
                    "- id: ui-settings-general\n  disabled: true\n- insert:\n    - id: bot\n      name: ds-bot\n",
                ),
                (
                    "dshmarket",
                    "dshmarket",
                    "- insert:\n    - id: dsh-market\n      name: dshmarket\n    - id: dsh-market-extra\n      name: dshmarket/extra\n",
                ),
            ],
        );
        write_patch(&profile, "- id: bot\n  disabled: true\n");

        assert_eq!(
            reconcile_disabled_bundles(&profile).unwrap(),
            vec!["ds-bot".to_string()]
        );
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "ds-bot").unwrap());
        assert!(bundles_include(&manifest, "dshmarket").unwrap());
        assert!(patch_ids(&profile).is_empty());
        assert!(reconcile_disabled_bundles(&profile).unwrap().is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    /// scoped 包名（含 `/`）同样能禁用/启用：`fs_guard::validate_id` 会拒绝 `/`。
    #[test]
    fn disable_and_enable_scoped_plugin() {
        let profile = build_bundle_profile(
            "scoped",
            &[(
                "@wenaixi/dsh-ponytail",
                "@wenaixi/dsh-ponytail",
                "- insert:\n    - id: ponytail\n      name: '@wenaixi/dsh-ponytail'\n",
            )],
        );
        disable_plugin_at(&profile, "@wenaixi/dsh-ponytail").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(!bundles_include(&manifest, "@wenaixi/dsh-ponytail").unwrap());
        assert!(patch_ids(&profile).is_empty());

        enable_plugin_at(&profile, "@wenaixi/dsh-ponytail").unwrap();
        let manifest = read_manifest(&profile, "TEST").unwrap();
        assert!(bundles_include(&manifest, "@wenaixi/dsh-ponytail").unwrap());
        assert!(patch_ids(&profile).is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    /// 多条目包只有部分条目被禁用时，包整体仍算启用。
    #[test]
    fn has_patch_disable_requires_every_package_entry() {
        let profile = build_bundle_profile(
            "partial",
            &[(
                "dsh-ops",
                "dsh-ops",
                "- insert:\n    - id: dsh-ops-shell\n      name: dsh-ops/shell\n    - id: dsh-ops-file\n      name: dsh-ops/file\n",
            )],
        );
        write_patch(&profile, "- id: dsh-ops-shell\n  disabled: true\n");
        assert!(!has_patch_disable(&profile, "dsh-ops"));

        assert!(add_patch_disable(&profile, "dsh-ops").unwrap());
        assert!(has_patch_disable(&profile, "dsh-ops"));

        fs::remove_dir_all(&profile).ok();
    }

    /// 档案没有 `dsh.profile.bundles` 时跳过补 bundle，但 patch 覆盖照常撤除。
    #[test]
    fn enable_without_bundles_list_still_strips_patch_disable() {
        let profile = build_bundle_profile(
            "no-bundles",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        let manifest_path = profile.join("package.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["dsh"] = serde_json::json!({});
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        write_patch(&profile, "- id: dsh-market\n  disabled: true\n");

        enable_plugin_at(&profile, "dshmarket").unwrap();
        assert!(patch_ids(&profile).is_empty());

        fs::remove_dir_all(&profile).ok();
    }

    /// patch 不可读时启用必须报错，不能把「补回 bundle」当成功而留下未知禁用态。
    #[test]
    fn enable_reports_unreadable_patch_instead_of_success() {
        let profile = build_bundle_profile(
            "unreadable-enable",
            &[(
                "dshmarket",
                "dshmarket",
                "- insert:\n    - id: dsh-market\n      name: dshmarket\n",
            )],
        );
        let manifest_path = profile.join("package.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["dsh"]["profile"]["bundles"] = serde_json::json!([]);
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(profile.join(PATCH_FILE), [0xff, 0xfe]).unwrap();

        let error = enable_plugin_at(&profile, "dshmarket").unwrap_err();
        assert!(error.starts_with("ENABLE_PATCH_READ_FAILED:"), "{error}");
        assert!(!profile.join("package.json.lock").exists());

        fs::remove_dir_all(&profile).ok();
    }
}
