        default_close_action, default_zoom_factor, normalize_close_action,
        normalize_plugin_registry, normalize_setting, normalize_zoom_factor,
        preserve_persisted_fields, resolve_e2e_app_data_dir,
        apply_changed_value, resolve_store_dat_file, restore_changed_value, setting_from_value,
        unwrap_json_value, Setting, STORE_DAT_DEV_FILE,
        STORE_DAT_FILE, STORE_DAT_TEST_FILE, ZOOM_FACTOR_MAX, ZOOM_FACTOR_MIN,
    };

    #[test]
    fn rollback_restores_only_fields_modified_by_the_transaction() {
        let old = serde_json::json!({
            "active_profile": "A",
            "toolchain_mode": "auto",
            "local_plugin_hmr": true
        });
        let attempted = serde_json::json!({
            "active_profile": "A",
            "toolchain_mode": "always_bundled",
            "local_plugin_hmr": true
        });
        let mut current = serde_json::json!({
            "active_profile": "B",
            "toolchain_mode": "always_bundled",
            "local_plugin_hmr": false
        });
        restore_changed_value(&mut current, &old, &attempted);
        assert_eq!(
            current,
            serde_json::json!({
                "active_profile": "B",
                "toolchain_mode": "auto",
                "local_plugin_hmr": false
            })
        );
    }

    #[test]
    fn staging_applies_only_changed_fields_and_keeps_concurrent_values() {
        let old = serde_json::json!({
            "active_profile": "A",
            "toolchain_mode": "auto",
            "local_plugin_hmr": true
        });
        let attempted = serde_json::json!({
            "active_profile": "A",
            "toolchain_mode": "always_bundled",
            "local_plugin_hmr": true
        });
        let mut current = serde_json::json!({
            "active_profile": "B",
            "toolchain_mode": "auto",
            "local_plugin_hmr": false
        });
        apply_changed_value(&mut current, &old, &attempted);
        assert_eq!(
            current,
            serde_json::json!({
                "active_profile": "B",
                "toolchain_mode": "always_bundled",
                "local_plugin_hmr": false
            })
        );
    }

    #[test]
    fn host_defaults_empty_and_normalizes_persisted_values() {
        let legacy = serde_json::json!({
            "installed": true,
            "port": 4099,
            "auto_start": true,
            "language": "zh-CN"
        });
        let setting = setting_from_value(Some(&legacy));
        assert_eq!(setting.host, "");
        assert_eq!(setting.service_host(), None);

        for (raw, expected) in [
            (" 192.168.1.20 ", "192.168.1.20"),
            ("::1", "::1"),
            ("::ffff:127.0.0.1", "127.0.0.1"),
            ("0.0.0.0", ""),
            ("::", ""),
            ("localhost", ""),
            ("not-an-ip", ""),
        ] {
            let mut value = legacy.clone();
            value["host"] = serde_json::Value::String(raw.into());
            assert_eq!(
                setting_from_value(Some(&value)).host,
                expected,
                "stored host {raw} should normalize to {expected:?}"
            );
        }
    }

    #[test]
    fn e2e_app_data_requires_an_absolute_scratch_home() {
        for home in [
            None,
            Some(""),
            Some(" "),
            Some("scratch"),
            Some("./scratch"),
        ] {
            let error = resolve_e2e_app_data_dir(true, home.map(std::ffi::OsStr::new)).unwrap_err();
            assert_eq!(
                error,
                "STARTUP_E2E_HOME_INVALID: DSH_E2E_HOME must be a non-empty absolute path"
            );
        }
        #[cfg(windows)]
        for home in [r"C:scratch", r"\scratch"] {
            assert!(resolve_e2e_app_data_dir(true, Some(std::ffi::OsStr::new(home))).is_err());
        }
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_e2e_app_data_dir(true, Some(home.path().as_os_str())).unwrap(),
            Some(home.path().join("app-data"))
        );
        assert!(!home.path().join("app-data").exists());
    }

    #[test]
    fn normal_runs_ignore_e2e_home() {
        let home = tempfile::tempdir().unwrap();
        for candidate in [
            None,
            Some(std::ffi::OsStr::new("")),
            Some(std::ffi::OsStr::new("scratch")),
            Some(home.path().as_os_str()),
        ] {
            assert_eq!(resolve_e2e_app_data_dir(false, candidate), Ok(None));
        }
    }

    #[test]
    fn store_dat_file_name_isolates_the_three_modes() {
        assert_eq!(resolve_store_dat_file(true, true), STORE_DAT_TEST_FILE);
        assert_eq!(resolve_store_dat_file(true, false), STORE_DAT_TEST_FILE);
        assert_eq!(resolve_store_dat_file(false, true), STORE_DAT_DEV_FILE);
        assert_eq!(resolve_store_dat_file(false, false), STORE_DAT_FILE);
    }

    /// 三方文件名必须互不相同：任何一处塌缩都会让某一方改写另一方的用户状态。
    #[test]
    fn store_dat_file_names_are_pairwise_distinct() {
        let names = [STORE_DAT_FILE, STORE_DAT_DEV_FILE, STORE_DAT_TEST_FILE];
        for (i, a) in names.iter().enumerate() {
            for b in names.iter().skip(i + 1) {
                assert_ne!(a, b, "Store 文件名重复：{a} 与 {b}");
            }
        }
    }

    #[test]
    fn zoom_factor_defaults_for_legacy_settings() {
        let setting: Setting = serde_json::from_value(serde_json::json!({
            "installed": true,
            "port": 3080,
            "auto_start": true,
            "language": "en-US"
        }))
        .expect("legacy setting should deserialize");

        assert_eq!(setting.zoom_factor, default_zoom_factor());
    }

    #[test]
    fn zoom_factor_is_clamped_and_rounded() {
        assert_eq!(normalize_zoom_factor(0.1), ZOOM_FACTOR_MIN);
        assert_eq!(normalize_zoom_factor(3.0), ZOOM_FACTOR_MAX);
        assert!((normalize_zoom_factor(1.14) - 1.1).abs() < f64::EPSILON);
        let canonical = normalize_zoom_factor(1.16);
        assert_eq!(canonical, 1.2);
        assert_eq!(serde_json::to_string(&canonical).unwrap(), "1.2");
    }

    #[test]
    fn invalid_zoom_factor_resets_to_default() {
        assert_eq!(normalize_zoom_factor(f64::NAN), default_zoom_factor());
        assert_eq!(normalize_zoom_factor(f64::INFINITY), default_zoom_factor());
    }

    #[test]
    fn update_mirror_normalizes_prefixes() {
        assert_eq!(
            normalize_update_mirror("https://gh-proxy.org/\nhttps://gh-proxy.net"),
            vec![
                "https://gh-proxy.org/".to_string(),
                "https://gh-proxy.net/".to_string()
            ]
        );
        assert_eq!(
            normalize_update_mirror("https://a/,https://a/,ftp://b,not a url"),
            vec!["https://a/".to_string()]
        );
        assert!(normalize_update_mirror("").is_empty());
    }

    #[test]
    fn malformed_appearance_preserves_operational_settings() {
        for (appearance, expected) in [
            (
                serde_json::json!({ "palette": "nord", "terminal": true, "opacity": 77.5 }),
                ("nord", true, 78),
            ),
            (
                serde_json::json!({ "opacity": 300 }),
                ("default", false, 100),
            ),
            (serde_json::json!({ "opacity": -1 }), ("default", false, 20)),
            (
                serde_json::json!({ "opacity": "70" }),
                ("default", false, 100),
            ),
            (
                serde_json::json!({ "opacity": null }),
                ("default", false, 100),
            ),
            (
                serde_json::json!({ "palette": [], "terminal": "true", "opacity": 64 }),
                ("default", false, 64),
            ),
            (serde_json::json!(null), ("default", false, 100)),
            (serde_json::json!([]), ("default", false, 100)),
            (serde_json::json!("invalid"), ("default", false, 100)),
        ] {
            let mut object = serde_json::json!({
                "installed": true,
                "port": 4099,
                "manual_port": 4099,
                "auto_start": false,
                "language": "en-US",
                "active_profile": "custom-profile",
                "active_core": "app",
                "dsh_pkg_commit": "saved-core",
                "dsh_pkg_tag": "saved-release",
                "preinstall_done": true,
                "cli_link_enabled": false,
                "harness_max_heap_mb": 2048,
                "zoom_factor": 1.2,
                "close_action": "quit"
            });
            object["appearance"] = appearance;
            for value in [
                object.clone(),
                serde_json::Value::String(object.to_string()),
            ] {
                let setting = setting_from_value(Some(&value));
                assert_eq!(setting.appearance.palette, expected.0, "{value}");
                assert_eq!(setting.appearance.terminal, expected.1, "{value}");
                assert_eq!(setting.appearance.opacity, expected.2, "{value}");
                let saved = serde_json::to_value(setting).unwrap();
                for (key, expected) in object.as_object().unwrap() {
                    if key != "appearance" {
                        assert_eq!(&saved[key], expected, "{key} changed for {value}");
                    }
                }
            }
        }
    }

    #[test]
    fn settings_decode_object_and_wrapped_object_with_same_normalization() {
        let object = serde_json::json!({
            "installed": true,
            "port": 4099,
            "auto_start": false,
            "language": "en-US",
            "zoom_factor": 1.16,
            "harness_max_heap_mb": 32769,
            "close_action": "QUIT",
            "backup_retention_count": 51
        });
        let wrapped = serde_json::Value::String(object.to_string());
        for value in [&object, &wrapped] {
            let setting = setting_from_value(Some(value));
            assert!(setting.installed);
            assert_eq!(setting.port, 4099);
            assert!(!setting.auto_start);
            assert_eq!(setting.language, "en-US");
            assert_eq!(setting.zoom_factor, 1.2);
            assert_eq!(setting.harness_max_heap_mb, None);
            assert_eq!(setting.close_action, "tray");
            assert_eq!(setting.backup_retention_count, 10);
            assert_eq!(setting.active_profile, "desktop");
        }
    }

    #[test]
    fn settings_decode_invalid_shapes_keep_chinese_default_language() {
        let invalid = [
            serde_json::Value::Null,
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!("not json"),
            serde_json::json!("null"),
            serde_json::json!({
                "installed": true,
                "port": 4099,
                "auto_start": true
            }),
        ];
        for value in &invalid {
            let setting = setting_from_value(Some(value));
            assert!(!setting.installed);
            assert_eq!(setting.language, "zh-CN");
            assert_eq!(setting.active_profile, "desktop");
            assert_eq!(setting.close_action, "tray");
        }
        assert_eq!(setting_from_value(None).language, "zh-CN");
    }

    #[test]
    fn unwrap_json_value_borrows_objects_and_parses_strings_once() {
        let object = serde_json::json!({ "port": 4099 });
        assert!(matches!(
            unwrap_json_value(&object),
            std::borrow::Cow::Borrowed(value) if std::ptr::eq(value, &object)
        ));
        let wrapped = serde_json::json!(object.to_string());
        assert_eq!(unwrap_json_value(&wrapped).as_ref(), &object);
        let invalid = serde_json::json!("not json");
        assert_eq!(unwrap_json_value(&invalid).as_ref(), &invalid);
        let nested = serde_json::json!(wrapped.to_string());
        assert_eq!(unwrap_json_value(&nested).as_ref(), &wrapped);
    }

    #[test]
    fn settings_normalization_preserves_boundary_values_and_unrelated_fields() {
        for heap_mb in [1024, 32768] {
            for retention in [1, 50] {
                let mut setting = Setting {
                    language: "custom-language".to_string(),
                    port: 4099,
                    zoom_factor: f64::NEG_INFINITY,
                    harness_max_heap_mb: Some(heap_mb),
                    close_action: "quit".to_string(),
                    backup_retention_count: retention,
                    backup_include_credentials: true,
                    ..Default::default()
                };
                normalize_setting(&mut setting);
                assert_eq!(setting.harness_max_heap_mb, Some(heap_mb));
                assert_eq!(setting.backup_retention_count, retention);
                assert_eq!(setting.zoom_factor, 1.0);
                assert_eq!(setting.close_action, "quit");
                assert_eq!(setting.language, "custom-language");
                assert_eq!(setting.port, 4099);
                assert!(setting.backup_include_credentials);
            }
        }
        for heap_mb in [0, 1023, 32769, u32::MAX] {
            let mut setting = Setting {
                harness_max_heap_mb: Some(heap_mb),
                backup_retention_count: 0,
                ..Default::default()
            };
            normalize_setting(&mut setting);
            assert_eq!(setting.harness_max_heap_mb, None);
            assert_eq!(setting.backup_retention_count, 10);
        }
    }

    #[test]
    fn auto_update_defaults_on_and_survives_full_setting_writes() {
        let legacy: Setting = serde_json::from_value(serde_json::json!({
            "installed": true,
            "port": 3080,
            "auto_start": true,
            "language": "zh-CN"
        }))
        .expect("legacy setting should deserialize");
        assert!(
            legacy.auto_update,
            "旧配置缺失 auto_update 时应回落默认开启，不能静默关掉老用户的自更新"
        );

        let merged = preserve_persisted_fields(
            Setting::default(),
            &Setting {
                auto_update: false,
                ..Default::default()
            },
        );
        assert!(
            !merged.auto_update,
            "整对象写入不得把用户显式关闭的自动更新翻回开启"
        );
    }

    #[test]
    fn core_asar_defaults_off_and_survives_stale_full_writes() {
        let legacy: Setting = serde_json::from_value(serde_json::json!({
            "installed": true,
            "port": 3080,
            "auto_start": true,
            "language": "zh-CN"
        }))
        .expect("legacy setting should deserialize");
        assert!(
            !legacy.core_asar,
            "旧配置缺失 core_asar 时应回落到纯 Node 可读的目录核心"
        );
        let download_url = crate::config::get_dsh_download_url(legacy.core_asar)
            .expect("default core download url");
        assert!(
            download_url.ends_with(".zip") && !download_url.ends_with(".asar.zip"),
            "默认核心发行资产不得是纯 Node 无法穿越的 asar：{download_url}"
        );

        let current = Setting {
            core_asar: false,
            ..Default::default()
        };
        let merged = preserve_persisted_fields(Setting::default(), &current);
        assert!(
            !merged.core_asar,
            "整对象写入不得把目录核心翻回纯 Node 无法读取的 ASAR"
        );
    }

    #[test]
    fn force_xwayland_survives_stale_replacement_and_store_reload() {
        let mut legacy = serde_json::to_value(Setting::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("force_xwayland");
        let stale: Setting = serde_json::from_value(legacy).unwrap();
        assert!(!stale.force_xwayland);
        for enabled in [true, false] {
            let current = Setting {
                force_xwayland: enabled,
                ..Default::default()
            };
            let replacement = Setting {
                force_xwayland: !enabled,
                language: "en-US".into(),
                ..stale.clone()
            };
            let merged = preserve_persisted_fields(replacement, &current);
            let saved = serde_json::to_value(&merged).unwrap();
            for raw in [saved.clone(), serde_json::Value::String(saved.to_string())] {
                let loaded: Setting =
                    serde_json::from_value(unwrap_json_value(&raw).into_owned()).unwrap();
                assert_eq!(loaded.force_xwayland, enabled);
                assert_eq!(loaded.language, "en-US");
            }
        }
    }

    #[test]
    fn legacy_full_setting_write_preserves_latest_fields() {
        let stale = Setting {
            installed: true,
            language: "en-US".to_string(),
            port: 4099,
            harness_max_heap_mb: Some(1024),
            backup_retention_count: 50,
            dsh_pkg_commit: Some("new-commit".to_string()),
            dsh_pkg_tag: Some("new-tag".to_string()),
            zoom_factor: 0.8,
            close_action: "quit".to_string(),
            auto_update: false,
            local_plugin_hmr: false,
            ..Default::default()
        };

        let current = Setting {
            proxy_url: "socks5h://127.0.0.1:1080".to_string(),
            appearance: super::super::Appearance {
                palette: "nord".into(),
                terminal: true,
                opacity: 70,
                blur: true,
                transparency: true,
                sidebar_only: true,
            },
            harness_max_heap_mb: Some(4096),
            zoom_factor: 1.6,
            close_action: "tray".to_string(),
            local_plugin_hmr: true,
            ..Default::default()
        };

        let merged = preserve_persisted_fields(stale, &current);

        assert_eq!(merged.proxy_url, current.proxy_url);
        assert!(merged.installed);
        assert_eq!(merged.language, "en-US");
        assert_eq!(merged.port, 4099);
        assert_eq!(merged.backup_retention_count, 50);
        assert_eq!(merged.dsh_pkg_commit.as_deref(), Some("new-commit"));
        assert_eq!(merged.dsh_pkg_tag.as_deref(), Some("new-tag"));
        assert_eq!(merged.harness_max_heap_mb, Some(4096));
        assert_eq!(merged.zoom_factor, 1.6);
        assert_eq!(merged.appearance, current.appearance);
        assert_eq!(merged.close_action, "tray");
        assert!(merged.auto_update, "整对象写入不得覆盖最新的自动更新开关");
        assert!(
            merged.local_plugin_hmr,
            "整对象写入不得覆盖最新的本地插件热重载开关"
        );
    }

    /// 整对象写入不得把「用户选过语言」的标记抹回默认，否则下次启动会把默认值
    /// 当成显式选择下发给核心，英文系统用户被重新刷成中文。
    #[test]
    fn explicit_language_choice_survives_stale_full_writes() {
        let current = Setting {
            language: "en-US".into(),
            language_explicit: true,
            ..Default::default()
        };
        let stale = Setting {
            language: "zh-CN".into(),
            language_explicit: false,
            ..Default::default()
        };
        let merged = preserve_persisted_fields(stale, &current);
        assert!(merged.language_explicit);
        assert_eq!(merged.language, "zh-CN");
    }

    /// 旧版本 store 里没有该字段，反序列化必须落到「未手动选择」。
    #[test]
    fn legacy_settings_without_the_marker_mean_no_explicit_choice() {
        let legacy = serde_json::json!({
            "installed": true,
            "port": 4099,
            "auto_start": true,
            "language": "zh-CN"
        });
        assert!(!setting_from_value(Some(&legacy)).language_explicit);
        assert!(!Setting::default().language_explicit);
    }

    #[test]
    fn wholesale_setting_writes_cannot_override_the_startup_profile() {
        let current = Setting {
            active_profile: "custom".into(),
            ..Default::default()
        };
        let stale = Setting {
            active_profile: "other".into(),
            language: "en-US".into(),
            ..Default::default()
        };
        let merged = preserve_persisted_fields(stale, &current);
        assert_eq!(
            merged.active_profile, "custom",
            "整对象写入不得覆盖精确更新路径刚写入的启动档案"
        );
        assert_eq!(merged.language, "en-US");
    }

    #[test]
    fn stale_setting_writes_cannot_replace_the_latest_active_core() {
        for active_core in [None, Some("app"), Some("local")] {
            for stale_core in [None, Some("app"), Some("local")] {
                let current = Setting {
                    active_core: active_core.map(str::to_owned),
                    ..Default::default()
                };
                let stale = Setting {
                    active_core: stale_core.map(str::to_owned),
                    language: "en-US".into(),
                    ..Default::default()
                };
                let merged = preserve_persisted_fields(stale, &current);
                assert_eq!(merged.active_core.as_deref(), active_core);
                assert_eq!(merged.language, "en-US");
            }
        }
    }

    #[test]
    fn proxy_setting_survives_serialization_and_defaults_for_legacy_settings() {
        let setting = Setting {
            proxy_url: "socks5h://127.0.0.1:1080".to_string(),
            ..Default::default()
        };
        let mut value = serde_json::to_value(&setting).unwrap();
        let restored: Setting = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(restored.proxy_url, "socks5h://127.0.0.1:1080");
        value.as_object_mut().unwrap().remove("proxy_url");
        let legacy: Setting = serde_json::from_value(value).unwrap();
        assert_eq!(legacy.proxy_url, "");
    }

    #[test]
    fn close_action_defaults_for_legacy_settings() {
        let setting: Setting = serde_json::from_value(serde_json::json!({
            "installed": true,
            "port": 4099,
            "auto_start": true,
            "language": "en-US"
        }))
        .expect("legacy setting should deserialize");

        assert_eq!(
            setting.close_action,
            default_close_action(),
            "旧配置缺失 close_action 时应回落默认"
        );
        assert_eq!(setting.port, 4099, "缺失 close_action 不应影响其余字段");
    }

    #[test]
    fn close_action_normalizes_unknown_values() {
        assert_eq!(normalize_close_action("tray"), "tray");
        assert_eq!(normalize_close_action("quit"), "quit");

        for raw in ["", "TRAY", "bogus", "quit ", "tray;drop"] {
            assert_eq!(
                normalize_close_action(raw),
                "tray",
                "非法值 {raw} 应回落默认"
            );
        }

        let setting: Setting = serde_json::from_value(serde_json::json!({
            "installed": true,
            "port": 4099,
            "auto_start": true,
            "language": "en-US",
            "close_action": "bogus"
        }))
        .expect("tampered setting should deserialize");

        assert_eq!(
            normalize_close_action(&setting.close_action),
            "tray",
            "store 中的非法值应在读取路径被归一化"
        );
        assert_eq!(
            setting.port, 4099,
            "非法 close_action 不得触发 Setting 整体回落默认"
        );
    }

    #[test]
    fn close_action_default_is_tray() {
        assert_eq!(
            default_close_action(),
            "tray",
            "新用户默认关闭行为为隐藏到托盘"
        );
        assert_eq!(Setting::default().close_action, "tray");
    }

    #[test]
    fn close_action_round_trip() {
        let setting = Setting {
            close_action: "quit".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&setting).expect("setting should serialize");
        let restored: Setting = serde_json::from_str(&json).expect("setting should deserialize");

        assert_eq!(
            normalize_close_action(&restored.close_action),
            "quit",
            "写入 store 再读回后关闭行为应保持不变"
        );
    }

}
