use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn test_core_version() -> String {
        config::manifest::minimum_dsh_version_bundled()
            .expect("manifest declares engines.dsh.minimum")
    }

    fn test_core_tag(build: &str) -> String {
        format!("dsh-{}-{build}", test_core_version())
    }

    fn test_next_core_version() -> String {
        let mut version = semver::Version::parse(&test_core_version()).expect("baseline is semver");
        version.patch += 1;
        version.pre = semver::Prerelease::EMPTY;
        version.build = semver::BuildMetadata::EMPTY;
        version.to_string()
    }

    fn write_core_archive(root: &Path) {
        let package = format!(
            r#"{{"name":"@deepseek-ai/dsh","version":"{}"}}"#,
            test_core_version()
        )
        .into_bytes();
        let json = serde_json::to_vec(&serde_json::json!({"files": {
            "package.json": {"size": package.len(), "offset": "0"},
            "node_modules": {"files": {"@deepseek-ai": {"files": {"dsh": {"files": {
                "package.json": {"size": package.len(), "offset": "0"},
                "lib": {"files": {"bin.js": {"size": 1, "offset": package.len().to_string()}}}
            }}}}}}
        }}))
        .unwrap();
        let payload = 4 + json.len() + (4 - json.len() % 4) % 4;
        let header = payload + 4;
        let mut bytes = Vec::new();
        for word in [4u32, header as u32, payload as u32, json.len() as u32] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(&json);
        bytes.resize(8 + header, 0);
        bytes.extend_from_slice(&package);
        bytes.push(b'1');
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join(config::dsh_core_asar_filename().unwrap()), bytes).unwrap();
    }

    fn write_directory_core(root: &Path) {
        write_directory_core_with_version(root, &test_core_version());
    }

    fn write_directory_core_with_version(root: &Path, version: &str) {
        let package = root.join("node_modules/@deepseek-ai/dsh");
        std::fs::create_dir_all(package.join("lib")).unwrap();
        std::fs::write(package.join("lib/bin.js"), "legacy").unwrap();
        std::fs::write(
            package.join("package.json"),
            format!(r#"{{"name":"@deepseek-ai/dsh","version":"{version}"}}"#),
        )
        .unwrap();
        std::fs::write(
            root.join(config::DSH_MANIFEST_RELATIVE),
            format!(r#"{{"dependencies":{{"@deepseek-ai/dsh":"{version}"}}}}"#),
        )
        .unwrap();
    }

    #[test]
    fn retirement_and_catalog_keep_legacy_cores_separate_from_asar_releases() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        let bin = scratch.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        // nosemgrep
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service::core::version::tests::tests::retirement_catalog_child",
                "--nocapture",
            ])
            .env("DSH_TEST_RETIREMENT_ROOT", scratch.path())
            .env("DSH_DOWNLOAD_CACHE_DIR", scratch.path().join("cache"))
            .env("DSH_E2E_HOME", &home)
            .env("TAURI_WEBDRIVER_PORT", "4445")
            .env(
                "DSH_CLI_PATH",
                bin.join(if cfg!(windows) { "dsh.cmd" } else { "dsh" }),
            )
            .env("PATH", &bin)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", home.join("AppData/Roaming"))
            .env("LOCALAPPDATA", home.join("AppData/Local"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn retirement_catalog_child() {
        let Some(root) = std::env::var_os("DSH_TEST_RETIREMENT_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(root.join("app-data")),
        );
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .build(context)
            .unwrap();
        let app = app.handle();
        let deps = dependencies_dir(app);
        let default = deps.join("dsh");
        let core_version = test_core_version();
        let tag = format!("dsh-{core_version}-123");
        let tag = tag.as_str();
        write_directory_core(&default);
        config::update_store_dat_setting(app, |setting| {
            setting.active_core = Some("app".to_string());
            setting.dsh_pkg_tag = Some(tag.to_string());
            setting.dsh_pkg_commit = Some("old".to_string());
            setting.core_asar = true;
        });
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(default.clone()));
        super::super::super::legacy::retire_directory_core(app).unwrap();
        let setting = config::get_store_dat_setting(app);
        assert_eq!(
            (
                setting.active_core,
                setting.dsh_pkg_tag,
                setting.dsh_pkg_commit
            ),
            (None, None, None)
        );
        assert!(is_directory_core(&deps.join(&tag)));
        assert!(!is_directory_core(&default));
        assert_eq!(
            config::dependencies::active_root(app, config::dependencies::DEP_DSH),
            default
        );
        super::super::super::legacy::retire_directory_core(app).unwrap();
        assert!(!deps.join(format!(".retired-{tag}")).exists());

        let catalog = || {
            vec![
                download::DshPkgReleaseMeta {
                    tag: format!("dsh-{core_version}-999"),
                    prerelease: true,
                },
                download::DshPkgReleaseMeta {
                    tag: tag.to_string(),
                    prerelease: false,
                },
            ]
        };
        let rows = rows_with_release_catalog(app, catalog(), true);
        let remote = rows
            .iter()
            .find(|row| row.id == format!("app-{tag}"))
            .unwrap();
        assert!(!remote.present && !remote.orphaned && !remote.preview);
        assert_eq!(
            rows.iter()
                .filter(|row| !row.orphaned && row.version == core_version)
                .count(),
            1
        );
        let legacy = rows
            .iter()
            .find(|row| row.id == format!("app-retired-{tag}"))
            .unwrap();
        assert!(legacy.present && legacy.orphaned && legacy.removable && !legacy.active);
        assert!(
            legacy
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("CORE_VERSION_LEGACY_DIRECTORY:"))
        );
        let offline = rows_with_release_catalog(app, Vec::new(), false);
        assert!(
            offline
                .iter()
                .any(|row| row.orphaned && row.dir == deps.join(tag).to_string_lossy())
        );

        let mapped = deps.join("custom-slot");
        write_directory_core(&mapped);
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(mapped.clone()));
        config::update_store_dat_setting(app, |setting| {
            setting.active_core = Some("app".to_string())
        });
        super::super::super::legacy::retire_directory_core(app).unwrap();
        assert!(!mapped.exists());
        assert!(is_directory_core(&deps.join(format!("dsh-{core_version}"))));
        assert_eq!(config::get_store_dat_setting(app).active_core, None);

        let npm = root.join("bin");
        write_directory_core(&npm);
        std::fs::write(
            npm.join(if cfg!(windows) { "dsh.cmd" } else { "dsh" }),
            "user shim",
        )
        .unwrap();
        let local_package = npm.join("node_modules/@deepseek-ai/dsh");
        config::update_store_dat_setting(app, |setting| {
            setting.active_core = Some("local".to_string())
        });
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(npm.clone()));
        super::super::super::legacy::retire_directory_core(app).unwrap();
        assert!(local_package.join("lib/bin.js").is_file());
        assert_eq!(
            config::get_store_dat_setting(app).active_core.as_deref(),
            Some("local")
        );
        assert_eq!(active_source(app), CoreSource::Local);
        let local_rows = rows_with_release_catalog(app, Vec::new(), false);
        assert!(
            local_rows
                .iter()
                .any(|row| row.id == "local" && row.present && row.active && !row.orphaned)
        );

        let resources = root.join("installed-resources/core");
        write_directory_core(&resources);
        config::update_store_dat_setting(app, |setting| {
            setting.active_core = Some("app".to_string())
        });
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(resources.clone()));
        super::super::super::legacy::retire_directory_core(app).unwrap();
        assert!(
            resources
                .join("node_modules/@deepseek-ai/dsh/lib/bin.js")
                .is_file()
        );
        assert_eq!(
            config::dependencies::active_root(app, config::dependencies::DEP_DSH),
            default
        );
        super::super::super::legacy::retire_directory_core(app).unwrap();

        preserve_directory_core(&deps.join(tag), &deps, &format!(".retired-{tag}")).unwrap();
        write_core_archive(&deps.join(tag));
        let rows = rows_with_release_catalog(app, catalog(), true);
        assert!(
            rows.iter()
                .any(|row| row.id == format!("app-{tag}") && row.present && !row.orphaned)
        );
        assert!(
            rows.iter()
                .any(|row| row.id == format!("app-retired-.retired-{tag}") && row.orphaned)
        );
        assert!(ensure_app_core_supported(&ensure_services(app).caches, 
            &deps.join(tag),
            Some(tag),
            Some(core_version.as_str())
        )
        .is_ok());

        // 目录版核心是当前要求的格式：关闭 asar 后刚下载的目录核心必须原地保留，
        // 只有 asar 模式下才把它当历史残留退役。
        config::update_store_dat_setting(app, |setting| setting.core_asar = false);
        write_directory_core(&default);
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(default.clone()));
        super::super::super::legacy::retire_directory_core(app).unwrap();
        assert!(is_directory_core(&default));
        assert!(config::core_entry_exists(&ensure_services(app).caches.catalogs,
            &config::dsh_binary_at(&default, app)));
        let directory_rows = rows_with_release_catalog(app, Vec::new(), false);
        let active_row = directory_rows
            .iter()
            .find(|row| row.active)
            .expect("directory core must stay active");
        assert!(!active_row.orphaned && active_row.present);
    }

    #[test]
    fn format_switch_rejects_a_staged_payload_of_the_wrong_format() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("core");
        write_directory_core(&dir);
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(scratch.path().join("app-data")),
        );
        let app = tauri::test::mock_builder().build(context).unwrap();
        let pinned = test_core_tag("47535103983");
        assert!(validate_format_switch(&dir, app.handle(), pinned.as_str(), false).is_ok());
        let error = validate_format_switch(&dir, app.handle(), pinned.as_str(), true).unwrap_err();
        assert!(error.starts_with("CORE_ASAR_SWITCH_FAILED:"), "{error}");
        assert!(is_directory_core(&dir));
    }

    #[test]
    fn in_place_asar_slot_remains_activatable() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        let bin = scratch.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
    // nosemgrep
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service::core::version::tests::tests::in_place_asar_slot_child",
                "--nocapture",
            ])
            .env("DSH_TEST_INPLACE_ROOT", scratch.path())
            .env("DSH_DOWNLOAD_CACHE_DIR", scratch.path().join("cache"))
            .env("DSH_E2E_HOME", &home)
            .env("TAURI_WEBDRIVER_PORT", "4446")
            .env(
                "DSH_CLI_PATH",
                bin.join(if cfg!(windows) { "dsh.cmd" } else { "dsh" }),
            )
            .env("PATH", &bin)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", home.join("AppData/Roaming"))
            .env("LOCALAPPDATA", home.join("AppData/Local"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn in_place_asar_slot_child() {
        let Some(root) = std::env::var_os("DSH_TEST_INPLACE_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(root.join("app-data")),
        );
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .build(context)
            .unwrap();
        let app = app.handle();
        let active = dependencies_dir(app).join("dsh");
        write_core_archive(&active);
        let tag = format!("dsh-{}-43048423223", test_core_version());
        config::update_store_dat_setting(app, |setting| {
            setting.dsh_pkg_tag = Some(tag.clone());
        });
        assert!(active_asar_in_place(app, &tag));
        assert!(!active_asar_in_place(
            app,
            &format!("dsh-{}-43048423224", test_core_version())
        ));
        assert!(existing_slot_dir(app, &tag).is_none());
        std::fs::remove_dir_all(&active).unwrap();
        assert!(!active_asar_in_place(app, &tag));
    }

    #[test]
    fn slot_paths_reject_traversal_and_accept_release_tag() {
        // nosemgrep
        let root = std::env::temp_dir().join(format!("dsh-core-slots-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();

        assert!(safe_slot_path(&root, "foo/../../target").is_err());
        let valid = "dsh-0.1.0-rc.8-32331963388";
        let expected = root.join(valid);
        assert_eq!(safe_slot_path(&root, valid).unwrap(), expected);

        std::fs::create_dir_all(&expected).unwrap();
        assert_eq!(safe_slot_path(&root, valid).unwrap(), expected);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn slot_paths_reject_symlink_escape() {
        // nosemgrep
        let root = std::env::temp_dir().join(format!("dsh-core-slots-link-{}", std::process::id()));
        let outside =
            // nosemgrep
            std::env::temp_dir().join(format!("dsh-core-slots-outside-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dsh-evil")).unwrap();

        assert!(safe_slot_path(&root, "dsh-evil").is_err());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn prune_stale_slots_must_not_take_core_transition_lock() {
        let source = include_str!("cleanup.rs");
        let start = source.find("pub async fn prune_stale_slots").unwrap();
        let rest = &source[start..];
        let body = &source[start..];
        assert!( !body.contains("acquire_core_transition"), "prune 不进 transition 临界区：慢删除不占锁，启动/切换不等 15 秒" );
        assert!(body.contains("has_owned_process"), "prune 仍保留有进程时整轮跳过" );
    }

    #[test]
    fn trusted_release_version_requires_record_manifest_agreement() {
        // 记录与清单引擎版本一致（正常安装/切换）：可信
        assert_eq!(
            trusted_release_version(Some("dsh-0.2.0-rc.2-36556493178"), Some("0.2.0-rc.2")),
            Some("0.2.0-rc.2".to_string())
        );
        // 记录停在上一份安装（就地覆盖安装/切换中断）：不可信，交给无 tag 的兜底行，
        // 否则会把激活目录认领成记录里那个 tag 的已装行（issue #790）
        assert_eq!(
            trusted_release_version(Some("dsh-0.1.7-rc.2-36024748146"), Some("0.2.0-rc.2")),
            None
        );
        // 无 tag 记录 / tag 解析不出 / 清单读不到版本：都不可信
        assert_eq!(trusted_release_version(None, Some("0.2.0-rc.2")), None);
        assert_eq!(
            trusted_release_version(Some("dsh-latest"), Some("0.2.0-rc.2")),
            None
        );
        assert_eq!(
            trusted_release_version(Some("dsh-0.2.0-rc.2-36556493178"), None),
            None
        );
    }

    #[test]
    fn slot_prune_keeps_newest_and_protects_active() {
        let t = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s);
        assert!(slot_is_prunable("dsh-0.2.2-rc.3-4343", None));
        assert!(!slot_is_prunable("dsh-0.2.2-rc.3-4343", Some("dsh-0.2.2-rc.3-4343")));
        assert!(!slot_is_prunable("dsh", None));
        assert!(!slot_is_prunable(".retired-dsh-0.2.2", None));
        assert!(!slot_is_prunable("dsh-src-0.2.2-rc.2-4307", None));
        assert!(!slot_is_prunable("pnpm-10.32.0", None));
        let slots = vec![
            ("dsh-a-1".to_string(), t(10)),
            ("dsh-b-2".to_string(), t(30)),
            ("dsh-c-3".to_string(), t(20)),
        ];
        assert_eq!(slot_prune_targets(slots, 1), vec!["dsh-c-3".to_string(), "dsh-a-1".to_string()]);
        let slots = vec![
            ("dsh-a-1".to_string(), t(10)),
            ("dsh-b-2".to_string(), t(30)),
            ("dsh-c-3".to_string(), t(20)),
        ];
        assert_eq!(slot_prune_targets(slots, 2), vec!["dsh-a-1".to_string()]);
        assert_eq!(SLOT_PRUNE_KEEP, 2);
    }

    #[test]
    fn slot_prune_targets_handles_zero_keep_for_legacy_format_slots() {
        // 历史格式槽位保留数为 0：全部进入回收目标，最新在前（与删除顺序无关，仅锁定结果集）。
        let t = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let legacy = vec![
            ("dsh-0.2.2-rc.3-4343".to_string(), t(10)),
            ("dsh-0.2.2-rc.4-4420".to_string(), t(20)),
        ];
        assert_eq!(
            slot_prune_targets(legacy, LEGACY_FORMAT_PRUNE_KEEP),
            vec![
                "dsh-0.2.2-rc.4-4420".to_string(),
                "dsh-0.2.2-rc.3-4343".to_string(),
            ]
        );
        assert_eq!(LEGACY_FORMAT_PRUNE_KEEP, 0);
    }

    #[test]
    fn dir_size_bytes_counts_nested_files() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("slot");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("top.bin"), b"12345").unwrap();
        std::fs::write(root.join("a/mid.bin"), b"123").unwrap();
        std::fs::write(root.join("a/b/deep.bin"), b"12").unwrap();
        assert_eq!(download::dir_size_bytes(&root), 10);
        assert_eq!(download::dir_size_bytes(&root.join("missing")), 0);
    }
    #[test]
    fn npm_catalog_marks_the_recorded_npm_core_active() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // nosemgrep
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service::core::version::tests::tests::npm_catalog_child",
                "--nocapture",
            ])
            .env("DSH_TEST_NPM_CATALOG_ROOT", scratch.path())
            .env("DSH_DOWNLOAD_CACHE_DIR", scratch.path().join("cache"))
            .env("DSH_E2E_HOME", &home)
            .env("TAURI_WEBDRIVER_PORT", "4445")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", home.join("appdata"))
            .env("LOCALAPPDATA", home.join("local"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn npm_catalog_child() {
        let Some(root) = std::env::var_os("DSH_TEST_NPM_CATALOG_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(root.join("app-data")),
        );
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .build(context)
            .unwrap();
        let app = app.handle();
        let version = test_core_version();
        let npm_root = npm_dependencies_dir(app);
        let slot = npm_root.join(&version);
        write_directory_core_with_version(&slot, &version);
        config::dependencies::record(app, config::dependencies::DEP_DSH, Some(slot.clone()));
        config::update_store_dat_setting(app, |setting| {
            setting.active_core = Some("app".to_string());
            setting.dsh_core_version = Some(version.clone());
            setting.core_asar = false;
        });
        let rows = rows_with_npm_catalog(app, vec![version.clone()], true);
        let row = rows
            .iter()
            .find(|row| row.id == format!("app-{version}"))
            .expect("npm version row");
        assert!(row.active && row.present && !row.removable);
        assert_eq!(row.tag, "");
        assert!(rows.iter().all(|row| row.tag.is_empty()));
        assert_eq!(
            config::dependencies::active_root(app, config::dependencies::DEP_DSH),
            slot
        );
        let asar_rows = rows_with_release_catalog(app, Vec::new(), false);
        assert!(
            asar_rows
                .iter()
                .all(|row| row.id != format!("app-{version}"))
        );
        let asar_dir = dependencies_dir(app).join("dsh");
        write_core_archive(&asar_dir);
        let asar_tag = format!("dsh-{version}-43048423223");
        config::update_store_dat_setting(app, |setting| {
            setting.dsh_pkg_tag = Some(asar_tag.clone());
        });
        let asar_rows = rows_with_release_catalog(
            app,
            vec![download::DshPkgReleaseMeta {
                tag: asar_tag.clone(),
                prerelease: false,
            }],
            true,
        );
        let preserved = asar_rows
            .iter()
            .find(|row| row.id == format!("app-{asar_tag}"))
            .expect("preserved in-place asar row");
        assert!(preserved.present && !preserved.active && !preserved.removable);
        assert_eq!(preserved.dir, asar_dir.to_string_lossy());
    }

}
