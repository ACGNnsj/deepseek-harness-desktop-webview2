use super::*;

#[test]
fn plugin_version_matrix_matches_core_ranges() {
    let matrix = PluginVersion::Matrix(vec![
        VersionPair {
            version: "^0.21.1".to_string(),
            dsh: "^0.1.7-rc.1".to_string(),
        },
        VersionPair {
            version: "^0.22.1".to_string(),
            dsh: "^0.1.7-rc.5".to_string(),
        },
    ]);
    assert_eq!(
        matrix.plugin_req_for_core(Some("0.1.7-rc.1")),
        Some("^0.21.1")
    );
    assert_eq!(
        matrix.plugin_req_for_core(Some("0.1.7-rc.2")),
        Some("^0.21.1")
    );
    assert_eq!(
        matrix.plugin_req_for_core(Some("0.1.7-rc.5")),
        Some("^0.22.1")
    );
    assert_eq!(matrix.plugin_req_for_core(Some("0.1.8")), Some("^0.22.1"));
    assert_eq!(matrix.plugin_req_for_core(Some("0.2.1-rc.1")), None);
    assert!(!matrix.unsupported_on(Some("0.1.7-rc.1")));
    assert!(!matrix.unsupported_on(Some("0.1.8")));
    assert!(!matrix.unsupported_on(None));
    assert!(!matrix.unsupported_on(Some("not-a-version")));
    assert!(matrix.unsupported_on(Some("0.2.1-rc.1")));
}

#[test]
fn prerelease_core_is_judged_by_numeric_range() {
    let matrix = PluginVersion::Matrix(vec![
        VersionPair {
            version: "^0.21.1".to_string(),
            dsh: "^0.1.7-rc.1".to_string(),
        },
        VersionPair {
            version: "^0.24.1".to_string(),
            dsh: "^0.2.0-rc.1".to_string(),
        },
    ]);
    for (core, expected) in [
        ("0.1.7-rc.1", Some("^0.21.1")),
        ("0.1.7-rc.3", Some("^0.21.1")),
        ("0.1.8", Some("^0.21.1")),
        ("0.2.0-rc.1", Some("^0.24.1")),
        ("0.2.0-rc.2", Some("^0.24.1")),
        ("0.2.0", Some("^0.24.1")),
        ("0.2.1-rc.1", Some("^0.24.1")),
        ("0.2.9-beta.3", Some("^0.24.1")),
    ] {
        assert_eq!(
            matrix.plugin_req_for_core(Some(core)),
            expected,
            "core={core}"
        );
        assert!(!matrix.unsupported_on(Some(core)), "core={core}");
    }
    for core in [
        "0.1.6-rc.1",
        "0.1.7-alpha.1",
        "0.1.7-beta.9",
        "0.1.7-rc.0",
        "0.2.0-alpha.1",
        "0.3.0-rc.1",
        "0.3.0",
    ] {
        assert_eq!(matrix.plugin_req_for_core(Some(core)), None, "core={core}");
        assert!(matrix.unsupported_on(Some(core)), "core={core}");
    }
}

#[test]
fn declared_version_string_is_never_unsupported() {
    let declared = PluginVersion::Declared("latest".to_string());
    assert!(!declared.unsupported_on(Some("9.9.9")));
    // 字符串声明不参与按核心钉版本（`latest` 这类标记不该拼进 spec）
    assert_eq!(declared.plugin_req_for_core(Some("9.9.9")), None);
}

#[test]
fn jsonc_tolerates_comments_and_trailing_commas() {
    let raw = r#"
    {
      // 行注释
      "engines": { "dsh": { "minimum": "1.0.0" } },
      /* 块注释
         跨行 */
      "dependencies": {
        "node": { "managedRoot": "runtime", "entry": { "windows": "node.exe", }, },
      },
    }
    "#;
    let manifest = parse(raw).expect("jsonc should parse");
    assert_eq!(manifest.engines.dsh.minimum, "1.0.0");
    assert_eq!(
        manifest.dependencies["node"].entry,
        EntrySpec::Platform(BTreeMap::from([(
            "windows".to_string(),
            "node.exe".to_string()
        )]))
    );
}

#[test]
fn plugin_description_accepts_legacy_string_and_localized_object() {
    let manifest = parse(
        r#"{"plugins":{"preset":[
            {"id":"plain","spec":"plain","name":"Plain","description":"Plain text","repo":"u"},
            {"id":"localized","spec":"localized","name":"Localized","description":{"en":"English","cn":"中文"},"new":true,"repo":"u"}
        ]}}"#,
    )
    .expect("manifest should parse");
    let plain = &manifest.plugins.preset[0];
    let localized = &manifest.plugins.preset[1];
    assert_eq!(
        plain.description,
        PluginDescription::Text("Plain text".into())
    );
    assert!(!plain.new);
    assert_eq!(
        localized.description,
        PluginDescription::Localized(LocalizedDescription {
            en: "English".into(),
            cn: "中文".into(),
        })
    );
    assert!(localized.new);
}

#[test]
fn plugin_description_localizes_plain_text_and_falls_back_to_available_language() {
    let plain = PluginDescription::Text("Plain text".into());
    assert_eq!(
        plain.localized(),
        LocalizedDescription {
            en: "Plain text".into(),
            cn: String::new(),
        }
    );
    assert_eq!(plain.fallback_text(), "Plain text");
    let localized = PluginDescription::Localized(LocalizedDescription {
        en: String::default(),
        cn: "中文".into(),
    });
    assert_eq!(localized.fallback_text(), "中文");
}

#[test]
fn localized_description_defaults_missing_english_and_falls_back_to_chinese() {
    let manifest = parse(
        r#"{"plugins":{"preset":[{"id":"cn-only","spec":"cn-only","name":"仅中文","description":{"cn":"中文描述"},"repo":"u"}]}}"#,
    )
    .expect("a missing en field should fall back instead of rejecting the manifest");
    let description = &manifest.plugins.preset[0].description;
    assert_eq!(
        description,
        &PluginDescription::Localized(LocalizedDescription {
            en: String::default(),
            cn: "中文描述".into(),
        })
    );
    assert_eq!(description.fallback_text(), "中文描述");
}

#[test]
fn localized_description_rejects_unknown_keys() {
    assert!(
        parse(
            r#"{"plugins":{"preset":[{"id":"x","spec":"x","name":"X","description":{"en":"E","cn":"C","zh":"Z"},"repo":"u"}]}}"#,
        )
        .is_err()
    );
}

#[test]
fn jsonc_keeps_comment_markers_inside_strings() {
    let raw = r#"{"plugins":{"preset":[{"id":"x","spec":"x","name":"a//b/*c*/","description":"d","repo":""}]}}"#;
    let manifest = parse(raw).expect("string content must survive comment stripping");
    assert_eq!(manifest.plugins.preset[0].name, "a//b/*c*/");
}

#[test]
fn resource_root_probe_prefers_flat_then_nested() {
    let dir = std::env::temp_dir().join(format!(
        "dsh-manifest-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 两处都没有 → 无资源根
    assert_eq!(pick_resource_root(&dir), None);
    assert_eq!(resource_root_from(&dir), dir);

    // 只有嵌套布局 → 命中 `resources/` 子目录
    let nested = dir.join("resources");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join(MANIFEST_FILE), "{}").unwrap();
    assert_eq!(pick_resource_root(&dir), Some(nested.clone()));
    assert_eq!(resource_root_from(&dir), nested);

    // 扁平布局存在 → 扁平优先（Tauri 2 的两种落盘形态同时出现时以 exe 同级为准）
    std::fs::write(dir.join(MANIFEST_FILE), "{}").unwrap();
    assert_eq!(pick_resource_root(&dir), Some(dir.clone()));
    assert_eq!(resource_root_from(&dir), dir);
    assert_eq!(
        manifest_path_from(Some(&dir), false),
        Some(dir.join(MANIFEST_FILE))
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// 随包资源构建（离线包）会把核心托管根指向 `$Resources/dsh`，该路径会作为
/// node 的主模块参数。`resource_dir()` 在 Windows 上是 canonicalize 结果（带
/// `\\?\`），而 node 的 resolveMainPath 解析 verbatim 路径会直接以
/// `EISDIR: ... lstat 'C:'` 退出，因此资源根必须先归一化。
#[test]
fn resource_root_simplifies_windows_verbatim_prefix() {
    let verbatim = PathBuf::from(r"\\?\C:\app\resources\dsh");
    let simplified = resource_root_from(&verbatim);
    if cfg!(windows) {
        assert_eq!(simplified, PathBuf::from(r"C:\app\resources\dsh"));
        assert!(!simplified.to_string_lossy().starts_with(r"\\?\"));
    } else {
        // 非 Windows 上 dunce::simplified 是 no-op，路径原样保留
        assert_eq!(simplified, PathBuf::from(r"\\?\C:\app\resources\dsh"));
    }
}

#[test]
fn location_token_resolves_arbitrary_bases() {
    let base = PathBuf::from("C:/app/data");
    let resources = PathBuf::from("C:/app/resources");
    let absolute = if cfg!(windows) {
        "D:/anywhere"
    } else {
        "/anywhere"
    };

    assert_eq!(
        resolve_location_from(&base, Some(&resources), "dependencies/dsh"),
        base.join("dependencies/dsh")
    );
    assert_eq!(
        resolve_location_from(&base, Some(&resources), "resources/dsh"),
        resources.join("dsh")
    );
    assert_eq!(
        resolve_location_from(&base, Some(&resources), r"resources\node"),
        resources.join("node")
    );
    assert_eq!(
        resolve_location_from(&base, Some(&resources), absolute),
        PathBuf::from(absolute)
    );
}

#[test]
fn location_prefix_tokens_are_case_insensitive_and_typed() {
    let base = PathBuf::from("C:/app/data");
    let resources = PathBuf::from("C:/app/resources");

    for raw in [
        "$AppData/runtime",
        "$appdata/runtime",
        "$APPDATA\\runtime",
        "$AppData",
    ] {
        let expected = if raw.ends_with("runtime") {
            base.join("runtime")
        } else {
            base.clone()
        };
        assert_eq!(
            resolve_location_from(&base, Some(&resources), raw),
            expected,
            "{raw}"
        );
    }

    for raw in ["$Resources/dsh", "$resources/dsh", r"$RESOURCES\dsh"] {
        assert_eq!(
            resolve_location_from(&base, Some(&resources), raw),
            resources.join("dsh"),
            "{raw}"
        );
    }

    // 资源根探测不到时回落 AppData，而不是相对当前工作目录
    assert_eq!(
        resolve_location_from(&base, None, "$Resources/dsh"),
        base.join("dsh")
    );
    // 前缀不完整（不是令牌）时按普通相对路径处理
    assert_eq!(
        resolve_location_from(&base, Some(&resources), "$resourcesfoo/dsh"),
        base.join("$resourcesfoo/dsh")
    );
}
