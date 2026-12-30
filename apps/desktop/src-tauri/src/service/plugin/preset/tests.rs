use super::*;
use crate::config::manifest::{PluginVersion, VersionPair};

/// 解析内联清单文本并投影到统一插件信息（`preset` 或 `built-in` 节）。
fn plugin_infos_from(raw: &str, internal: bool) -> Vec<PreinstallPluginInfo> {
    let manifest = crate::config::manifest::parse(raw).expect("manifest should parse");
    let entries = if internal {
        manifest.plugins.built_in
    } else {
        manifest.plugins.preset
    };
    entries
        .into_iter()
        .map(|entry| plugin_info(entry, internal))
        .collect()
}

fn matrix(pairs: &[(&str, &str)]) -> PluginVersion {
    PluginVersion::Matrix(
        pairs
            .iter()
            .map(|(version, dsh)| VersionPair {
                version: (*version).to_string(),
                dsh: (*dsh).to_string(),
            })
            .collect(),
    )
}

#[test]
fn plugin_version_deserializes_as_optional_metadata_without_changing_spec() {
    for (field, expected) in [
        ("", None),
        (r#", "version": null"#, None),
        (
            r#", "version": "latest""#,
            Some(PluginVersion::Declared("latest".into())),
        ),
        (
            r#", "version": "1.2.3""#,
            Some(PluginVersion::Declared("1.2.3".into())),
        ),
        (
            r#", "version": [{"version": "^0.19.1", "dsh": "^0.1.5-rc.1"}]"#,
            Some(matrix(&[("^0.19.1", "^0.1.5-rc.1")])),
        ),
    ] {
        let raw = format!(
            r#"{{"plugins":{{"preset":[{{"id":"dshmarket","spec":"dshmarket","name":"Market","description":"","repo":"u"{field}}}]}}}}"#
        );
        let plugins = plugin_infos_from(&raw, false);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].version, expected);
        assert_eq!(plugins[0].spec, "dshmarket");
    }
}

#[test]
fn plugin_localized_description_and_new_flag_are_projected() {
    let raw = r#"{"plugins":{"preset":[{"id":"x","spec":"y","name":"X","description":{"en":"English","cn":"中文"},"new":true,"repo":"u"}]}}"#;
    let plugins = plugin_infos_from(raw, false);
    assert_eq!(plugins[0].description.fallback_text(), "English");
    assert_eq!(plugins[0].description.localized().en, "English");
    assert_eq!(plugins[0].description.localized().cn, "中文");
    assert!(plugins[0].new);
}

#[test]
fn plugin_legacy_string_description_defaults_new_flag_to_false() {
    let raw = r#"{"plugins":{"preset":[{"id":"x","spec":"y","name":"X","description":"Legacy","repo":"u"}]}}"#;
    let plugins = plugin_infos_from(raw, false);
    assert_eq!(plugins[0].description.localized().en, "Legacy");
    assert_eq!(plugins[0].description.localized().cn, "");
    assert!(!plugins[0].new);
}

/// 回归：Windows 安装包（NSIS/MSI）与开发产物把资源按 `resources/**` 前缀落盘到
/// `{resource_dir}/resources/` 子目录，而扁平布局（资源直接放 exe 同级）同样合法；
/// 两种布局下的清单都必须能被读取解析（定位顺序见 `config::manifest::resource_root`）。
#[test]
fn manifest_reads_in_both_flat_and_nested_resource_layouts() {
    let dir = std::env::temp_dir().join(format!("dsh-manifest-layout-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let nested = dir.join("resources");
    std::fs::create_dir_all(&nested).expect("create temp resources dir");
    let body = r#"{"plugins":{"preset":[{"id":"x","spec":"y","name":"X","description":"","repo":"u"}]}}"#;

    std::fs::write(nested.join(crate::config::manifest::MANIFEST_FILE), body)
        .expect("write nested manifest");
    assert_eq!(
        crate::config::manifest::read_at(&nested.join(crate::config::manifest::MANIFEST_FILE))
            .expect("nested layout manifest should parse")
            .plugins
            .preset
            .len(),
        1
    );

    std::fs::write(dir.join(crate::config::manifest::MANIFEST_FILE), body)
        .expect("write flat manifest");
    assert_eq!(
        crate::config::manifest::read_at(&dir.join(crate::config::manifest::MANIFEST_FILE))
            .expect("flat layout manifest should parse")
            .plugins
            .preset
            .len(),
        1
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn deprecated_ids_parse_into_set() {
    // 弃用名单解析为 id 集合；重复 id 去重
    let ids: HashSet<String> = crate::config::manifest::parse(
        r#"{"plugins":{"depercated":["dsh-a","dsh-b","dsh-a"]}}"#,
    )
    .expect("deprecated manifest should parse")
    .plugins
    .deprecated
    .into_iter()
    .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains("dsh-a"));
    assert!(ids.contains("dsh-b"));
}

#[test]
fn deprecated_ids_reject_non_string_entries() {
    // 非法条目（非字符串 / 非数组）整体解析失败，调用方回落为空集合
    assert!(crate::config::manifest::parse(r#"{"plugins":{"depercated":[42]}}"#).is_err());
    assert!(
        crate::config::manifest::parse(r#"{"plugins":{"depercated":{"id":"dsh-x"}}}"#).is_err()
    );
}

#[test]
fn manifest_source_overrides_internal_field() {
    // 条目里的 `internal` 字段不参与判定：内部属性只由所在清单节决定
    let raw = r#"{"plugins":{
        "preset":[{"id":"x","spec":"y","internal":true,"name":"X","description":"","repo":"u"}],
        "built-in":[{"id":"x","spec":"y","internal":false,"name":"X","description":"","repo":"u"}]
    }}"#;
    let preset = plugin_infos_from(raw, false);
    assert!(!preset[0].internal);
    let internal = plugin_infos_from(raw, true);
    assert!(internal[0].internal);
}

#[test]
fn legacy_cleanup_continues_after_failure_and_aggregates_errors() {
    let root = std::env::temp_dir().join(format!("dsh-legacy-cleanup-{}", std::process::id()));
    let first = root.join("a");
    let second = root.join("b");
    std::fs::create_dir_all(&first).expect("create first legacy dir");
    std::fs::create_dir_all(&second).expect("create second legacy dir");
    let mut attempted = Vec::new();

    let error = remove_legacy_candidates(vec![first.clone(), second.clone()], |path| {
        attempted.push(path.to_path_buf());
        if path == first {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "locked",
            ))
        } else {
            std::fs::remove_dir_all(path)
        }
    })
    .expect_err("one failed cleanup should be reported");

    assert_eq!(attempted, vec![first.clone(), second.clone()]);
    assert!(error.contains("LEGACY_PRESET_PLUGINS_REMOVE_FAILED"));
    assert!(error.contains(&first.display().to_string()));
    assert!(error.contains("locked"));
    assert!(first.is_dir());
    assert!(!second.exists());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn bundled_dir_discovers_nested_layout() {
    // 兼容布局：{root}/resources/internal-plugins/<id>（旧版捆绑目录）仍应命中
    let dir = std::env::temp_dir().join(format!("dsh-bundled-nested-{}", std::process::id()));
    let nested = dir
        .join("resources")
        .join(BUNDLED_PLUGINS_DIR)
        .join("dsh-tauri");
    std::fs::create_dir_all(&nested).expect("create temp nested bundled dir");
    std::fs::write(nested.join("package.json"), "{}").expect("write bundle manifest");

    let found =
        find_bundled_in_root(&dir, "dsh-tauri").expect("nested bundled dir should be found");
    assert_eq!(found, nested);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundled_dir_discovers_flat_layout() {
    let dir = std::env::temp_dir().join(format!("dsh-bundled-flat-{}", std::process::id()));
    let flat = dir.join(BUNDLED_PLUGINS_DIR).join("dsh-tauri");
    std::fs::create_dir_all(&flat).expect("create temp flat bundled dir");
    std::fs::write(flat.join("package.json"), "{}").expect("write bundle manifest");

    let found =
        find_bundled_in_root(&dir, "dsh-tauri").expect("flat bundled dir should be found");
    assert_eq!(found, flat);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundled_dir_requires_package_json() {
    // 无 package.json 的目录不是有效产物（build:plugins 未执行）
    let dir = std::env::temp_dir().join(format!("dsh-bundled-empty-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(BUNDLED_PLUGINS_DIR).join("dsh-tauri"))
        .expect("create empty dir");
    assert!(find_bundled_in_root(&dir, "dsh-tauri").is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundled_dep_spec_normalizes_windows_separators() {
    assert_eq!(
        bundled_dep_spec(std::path::Path::new(
            "C:\\Apps\\dsh\\resources\\internal-plugins\\dsh-tauri"
        )),
        "link:C:/Apps/dsh/resources/internal-plugins/dsh-tauri"
    );
    // 尾部斜杠去除（Windows 盘符 C:\ 不会出现，路径恒为子目录）
    assert_eq!(
        bundled_dep_spec(std::path::Path::new("/opt/dsh/plugins/x/")),
        "link:/opt/dsh/plugins/x"
    );
}

#[cfg(windows)]
#[test]
fn bundled_dep_spec_strips_verbatim_prefix() {
    // 回归：Windows 扩展长度路径前缀（`\\?\`）不该进入 link: spec。
    // `resource_dir()` 返回 verbatim 路径时，未剥离会导致 pnpm 把
    // `//?/G:/...` 当相对路径解析、生成 `..\?\G:\...` 的坏联接而安装失败。
    // （dunce::simplified 在 Windows 上把 `\\?\` 归一回常规绝对路径）
    let dir = std::path::Path::new(
        r"\\?\G:\Deepseek Harness Desktop\resources\internal-plugins\dsh-tauri",
    );
    assert_eq!(
        bundled_dep_spec(dir),
        "link:G:/Deepseek Harness Desktop/resources/internal-plugins/dsh-tauri"
    );
}

#[test]
fn fnv1a_matches_known_vectors() {
    // FNV-1a 64-bit 标准测试向量
    assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
    assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
    assert_eq!(fnv1a(b"foobar"), 0x85944171f73967e8);
}

#[test]
fn same_content_same_hash_appended_comma_changes_hash() {
    let a = r#"[{"id":"x","spec":"y","name":"X","description":"","repoUrl":"u"}]"#;
    let b = r#"[{"id":"x","spec":"y","name":"X","description":"","repoUrl":"u"},]"#;
    assert_eq!(fnv1a(a.as_bytes()), fnv1a(a.as_bytes()));
    assert_ne!(fnv1a(a.as_bytes()), fnv1a(b.as_bytes()));
}

#[test]
fn pending_decision_matrix() {
    // 未完成引导 → 一定需要
    assert!(preinstall_pending_for_test(false, None, Some("h1")));
    assert!(preinstall_pending_for_test(false, Some("h1"), Some("h1")));
    // 老用户升级：无基线且文件在 → 弹一次建立基线
    assert!(preinstall_pending_for_test(true, None, Some("h1")));
    // 基线一致 → 不弹
    assert!(!preinstall_pending_for_test(true, Some("h1"), Some("h1")));
    // 内容变更 → 弹
    assert!(preinstall_pending_for_test(true, Some("h1"), Some("h2")));
    // 文件缺失：视为无变化不弹（有基线或老用户都不弹）
    assert!(!preinstall_pending_for_test(true, Some("h1"), None));
    assert!(!preinstall_pending_for_test(true, None, None));
}

/// 纯函数版 pending 判定（便于单测，不依赖 AppHandle）
fn preinstall_pending_for_test(
    preinstall_done: bool,
    recorded: Option<&str>,
    current: Option<&str>,
) -> bool {
    if !preinstall_done {
        return true;
    }
    match (recorded, current) {
        (None, Some(_)) => true,
        (Some(prev), Some(cur)) => prev != cur,
        _ => false,
    }
}

/// 写入一个带 `dsh` 对象的开发包 manifest。
#[cfg(debug_assertions)]
fn write_dev_manifest(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("create dev package dir");
    let manifest = serde_json::json!({
        "name": name,
        "description": "desc",
        "dsh": {"client": {"inject": ["x"]}},
    });
    std::fs::write(
        dir.join("package.json"),
        serde_json::to_string(&manifest).expect("serialize dev manifest"),
    )
    .expect("write dev manifest");
}

#[cfg(debug_assertions)]
fn temp_dev_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dsh-dev-{label}-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("create temp dev root");
    root
}

#[cfg(debug_assertions)]
#[test]
fn dev_repo_url_keeps_repository_precedence_and_homepage_fallback() {
    for (json, expected) in [
        (
            r#"{"repository":" git+git://example/repo.git ","homepage":"https://fallback"}"#,
            "https://example/repo",
        ),
        (
            r#"{"repository":{"url":"git://example/object.git"}}"#,
            "https://example/object",
        ),
        (
            r#"{"repository":{"url":42},"homepage":"git+https://example/home.git"}"#,
            "https://example/home",
        ),
        (r#"{"repository":"","homepage":"https://fallback"}"#, ""),
        (r#"{}"#, ""),
    ] {
        let manifest = serde_json::from_str(json).unwrap();
        assert_eq!(dev_repo_url(&manifest), expected, "{json}");
    }
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_empty_root_returns_none() {
    let root = temp_dev_root("empty");
    assert!(discover_dev_internal_plugins_at(&root).is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_skips_invalid_manifest() {
    let root = temp_dev_root("invalid");
    let dir = root.join("bad");
    std::fs::create_dir_all(&dir).expect("create dir");
    std::fs::write(dir.join("package.json"), "{ not json").expect("write bad manifest");
    assert!(discover_dev_internal_plugins_at(&root).is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_skips_when_missing_or_invalid_dsh_value() {
    let root = temp_dev_root("dsh");
    // 无 dsh 字段
    std::fs::create_dir_all(root.join("no-dsh")).expect("create dir");
    std::fs::write(
        root.join("no-dsh").join("package.json"),
        r#"{"name":"no-dsh","description":"x"}"#,
    )
    .expect("write manifest");
    // dsh 非对象：字符串 / 数组 / null
    for (name, dsh) in [
        ("str-dsh", r#""x""#),
        ("arr-dsh", "[]"),
        ("null-dsh", "null"),
    ] {
        std::fs::create_dir_all(root.join(name)).expect("create dir");
        std::fs::write(
            root.join(name).join("package.json"),
            format!(r#"{{"name":"{name}","dsh":{dsh}}}"#),
        )
        .expect("write manifest");
    }
    assert!(discover_dev_internal_plugins_at(&root).is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_skips_private_manifest() {
    let root = temp_dev_root("private");
    // private: true 的包（bundler / 工具包 / 演示占位插件）即使含 dsh 也忽略
    std::fs::create_dir_all(root.join("placeholder")).expect("create dir");
    std::fs::write(
        root.join("placeholder").join("package.json"),
        r#"{"name":"placeholder","private":true,"dsh":{"client":{"inject":["x"]}}}"#,
    )
    .expect("write manifest");
    assert!(discover_dev_internal_plugins_at(&root).is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_discovers_real_package_name_regardless_of_dirname() {
    let root = temp_dev_root("name");
    // 目录名与真实 npm 包名不同：id/依赖键以 package.name 为准
    write_dev_manifest(&root.join("some-dir"), "@scope/dsh-plugin");
    let found = discover_dev_internal_plugins_at(&root);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].info.id, "@scope/dsh-plugin");
    assert_eq!(found[0].info.spec, "@scope/dsh-plugin");
    assert_eq!(found[0].info.package.as_deref(), Some("@scope/dsh-plugin"));
    assert!(found[0].info.internal);
    assert!(found[0].directory.ends_with("some-dir"));
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_dedups_by_package_name() {
    let root = temp_dev_root("dedup");
    // 两个目录声明同名包：后者被跳过（DEV_INTERNAL_PLUGIN_DUPLICATE）
    write_dev_manifest(&root.join("a"), "dsh-tauri");
    write_dev_manifest(&root.join("b"), "dsh-tauri");
    let found = discover_dev_internal_plugins_at(&root);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].info.id, "dsh-tauri");
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_sorts_by_directory_name() {
    let root = temp_dev_root("sort");
    write_dev_manifest(&root.join("b-plugin"), "b");
    write_dev_manifest(&root.join("a-plugin"), "a");
    let found = discover_dev_internal_plugins_at(&root);
    let ids: Vec<&str> = found.iter().map(|c| c.info.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_sets_repo_url_from_repository_object() {
    let root = temp_dev_root("repo");
    let dir = root.join("repo-plugin");
    std::fs::create_dir_all(&dir).expect("create dir");
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"repo-plugin","repository":{"url":"git+https://github.com/x/repo.git"},"dsh":{"client":{"inject":["x"]}}}"#,
    )
    .expect("write manifest");
    let found = discover_dev_internal_plugins_at(&root);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].info.repo_url, "https://github.com/x/repo");
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_discovery_merge_overrides_static_entry_and_appends_new() {
    let root = temp_dev_root("merge");
    // 静态清单：dsh-tauri（待被 dev 覆盖） + 缺失 dev 的 keep-static
    // dev 候选：dsh-tauri（覆盖） + brand-new（追加）
    write_dev_manifest(&root.join("dsh-tauri"), "dsh-tauri");
    write_dev_manifest(&root.join("brand-new"), "brand-new");
    let static_internal = vec![
        PreinstallPluginInfo {
            id: "dsh-tauri".into(),
            spec: "dsh-tauri".into(),
            internal: true,
            package: Some("dsh-tauri".into()),
            name: "dsh-tauri".into(),
            description: "static desc".into(),
            repo_url: "static".into(),
            recommended: false,
            fix: false,
            new: false,
            default_checked: false,
            default_unchecked: false,
            version: None,
            win_only: false,
        },
        PreinstallPluginInfo {
            id: "keep-static".into(),
            spec: "keep-static".into(),
            internal: true,
            package: Some("keep-static".into()),
            name: "keep-static".into(),
            description: String::new().into(),
            repo_url: String::new(),
            recommended: false,
            fix: false,
            new: false,
            default_checked: false,
            default_unchecked: false,
            version: None,
            win_only: false,
        },
    ];
    // 把 dev 扫描根临时指向临时目录，借助 discover 函数合并
    let merged = merge_dev_internal_plugins_at(&root, static_internal);
    let ids: std::collections::HashSet<&str> = merged.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids.len(), 3);
    let dsh = merged.iter().find(|p| p.id == "dsh-tauri").unwrap();
    assert_eq!(dsh.description, "desc".into()); // dev 覆盖静态
    assert!(merged.iter().any(|p| p.id == "brand-new")); // 追加上去
    assert!(merged.iter().any(|p| p.id == "keep-static")); // 静态未覆盖项保留
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(debug_assertions)]
#[test]
fn dev_merge_carries_static_version_declaration() {
    let root = temp_dev_root("merge-cap");
    write_dev_manifest(
        &root.join("dsh-tauri-experimental"),
        "dsh-tauri-experimental",
    );
    let declared = matrix(&[("^1.2.3", "^0.1.7-alpha.0")]);
    let static_internal = vec![PreinstallPluginInfo {
        id: "dsh-tauri-experimental".into(),
        spec: "dsh-tauri-experimental".into(),
        internal: true,
        package: Some("dsh-tauri-experimental".into()),
        name: "DSH Tauri Experimental".into(),
        description: String::new().into(),
        repo_url: String::new(),
        recommended: false,
        fix: false,
        new: false,
        default_checked: false,
        default_unchecked: false,
        version: Some(declared.clone()),
        win_only: false,
    }];

    let merged = merge_dev_internal_plugins_at(&root, static_internal);
    let renamed = merged
        .iter()
        .find(|p| p.id == "dsh-tauri-experimental")
        .expect("merged entry must exist");
    assert_eq!(renamed.version.as_ref(), Some(&declared));
    assert_eq!(renamed.spec, "dsh-tauri-experimental");
    assert_eq!(renamed.description, "desc".into());
    assert!(!renamed.unsupported_on(Some("0.1.7-alpha.0")));
    assert!(renamed.unsupported_on(Some("0.2.0")));
    // dev 覆盖语义不变：条目仍来自仓库源码
    assert!(renamed.internal);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn package_json_description_is_the_description_source() {
    assert_eq!(
        package_json_description(r#"{"description":"  hello  "}"#).as_deref(),
        Some("hello")
    );
    assert_eq!(package_json_description(r#"{"description":"   "}"#), None);
    assert_eq!(package_json_description(r#"{"name":"x"}"#), None);
    assert_eq!(package_json_description("not json"), None);
}

fn write_bundled_package(root: &Path, id: &str, version: &str) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).expect("create bundled package dir");
    std::fs::write(
        dir.join("package.json"),
        format!(r#"{{"name":"{id}","version":"{version}"}}"#),
    )
    .expect("write bundled package.json");
    dir
}

#[test]
fn stable_copy_keeps_plugins_usable_after_the_bundle_disappears() {
    let temp = tempfile::tempdir().unwrap();
    let resources = temp.path().join("resource_dir");
    let source = resources.join("resources").join("node_modules");
    write_bundled_package(&source, "dsh-a", "1.0.0");
    write_bundled_package(&source, "dsh-b", "1.0.0");
    let stable_root = temp
        .path()
        .join("app-data/internal-plugins")
        .join(env!("CARGO_PKG_VERSION"));

    let first = stable_bundled_dir(Some(&resources), &stable_root, "dsh-a");
    assert_eq!(first, Some(stable_root.join("node_modules").join("dsh-a")));
    std::fs::remove_dir_all(&resources).expect("remove mounted resources");

    assert_eq!(
        stable_bundled_plugin_dir(&stable_root, "dsh-a"),
        Some(stable_root.join("node_modules").join("dsh-a"))
    );
    assert_eq!(
        stable_bundled_plugin_dir(&stable_root, "dsh-b"),
        Some(stable_root.join("node_modules").join("dsh-b"))
    );
    assert!(
        std::fs::read_to_string(stable_root.join("node_modules/dsh-a/package.json"))
            .expect("read copied package.json")
            .contains("dsh-a")
    );
    let leftovers: Vec<String> = std::fs::read_dir(stable_root.parent().unwrap())
        .expect("list stable plugins root")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, vec![env!("CARGO_PKG_VERSION").to_string()]);
    assert_eq!(stable_bundled_plugin_dir(&stable_root, "dsh-missing"), None);
}

#[test]
fn ensure_stable_bundled_root_is_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("node_modules");
    write_bundled_package(&source, "dsh-a", "1.0.0");
    let stable_root = temp.path().join("stable/0.31.0");

    ensure_stable_bundled_root(&stable_root, &source).expect("first copy should succeed");
    let marker = stable_root.join("node_modules/dsh-a/marker.txt");
    std::fs::write(&marker, "kept").expect("write marker");

    ensure_stable_bundled_root(&stable_root, &source).expect("second copy should succeed");
    assert_eq!(
        std::fs::read_to_string(&marker).ok().as_deref(),
        Some("kept")
    );
}

#[test]
fn ensure_stable_bundled_root_recopies_for_a_new_version_directory() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("node_modules");
    write_bundled_package(&source, "dsh-a", "1.0.0");
    let old_root = temp.path().join("stable/0.30.0");
    ensure_stable_bundled_root(&old_root, &source).expect("copy old version");

    std::fs::write(
        source.join("dsh-a/package.json"),
        r#"{"name":"dsh-a","version":"2.0.0"}"#,
    )
    .expect("rewrite bundled package.json");
    let new_root = temp.path().join("stable/0.31.0");
    assert_eq!(
        stable_bundled_dir(Some(temp.path()), &new_root, "dsh-a"),
        Some(new_root.join("node_modules").join("dsh-a"))
    );

    let read = |root: &Path| {
        std::fs::read_to_string(root.join("node_modules/dsh-a/package.json"))
            .expect("read stable package.json")
    };
    assert!(read(&new_root).contains("2.0.0"));
    assert!(read(&old_root).contains("1.0.0"));
}

#[test]
fn appimage_stable_root_is_gated_by_the_appimage_runtime() {
    let base = Path::new("dsh-app-data");
    assert_eq!(appimage_bundled_root_from(false, base), None);
    assert_eq!(
        appimage_bundled_root_from(true, base),
        Some(
            base.join(BUNDLED_PLUGINS_DIR)
                .join(env!("CARGO_PKG_VERSION"))
        )
    );
}

#[test]
fn stale_stable_bundled_roots_exclude_current_version_and_files() {
    let temp = tempfile::tempdir().unwrap();
    let plugins_root = temp.path().join(BUNDLED_PLUGINS_DIR);
    for name in ["0.30.0", "0.31.0", "0.31.0.tmp-42"] {
        std::fs::create_dir_all(plugins_root.join(name)).expect("create version dir");
    }
    std::fs::write(plugins_root.join("notes.txt"), "keep").expect("write stray file");

    let mut stale: Vec<String> =
        stale_stable_bundled_roots(&plugins_root, "0.31.0", std::time::Duration::ZERO)
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
    stale.sort();
    assert_eq!(
        stale,
        vec!["0.30.0".to_string(), "0.31.0.tmp-42".to_string()]
    );
    assert!(
        stale_stable_bundled_roots(
            &temp.path().join("absent"),
            "0.31.0",
            std::time::Duration::ZERO
        )
        .is_empty()
    );
}

#[test]
fn stale_stable_bundled_roots_keep_copies_touched_within_the_grace_period() {
    let temp = tempfile::tempdir().unwrap();
    let plugins_root = temp.path().join(BUNDLED_PLUGINS_DIR);
    for name in ["0.30.0", "0.30.0.tmp-42"] {
        std::fs::create_dir_all(plugins_root.join(name)).expect("create version dir");
    }

    assert!(
        stale_stable_bundled_roots(
            &plugins_root,
            "0.31.0",
            std::time::Duration::from_secs(24 * 60 * 60)
        )
        .is_empty()
    );
}

#[test]
fn stale_stable_bundled_roots_cleanup_continues_after_one_failure() {
    let temp = tempfile::tempdir().unwrap();
    let plugins_root = temp.path().join(BUNDLED_PLUGINS_DIR);
    for name in ["0.29.0", "0.30.0", "0.31.0"] {
        std::fs::create_dir_all(plugins_root.join(name)).expect("create version dir");
    }
    let candidates =
        stale_stable_bundled_roots(&plugins_root, "0.31.0", std::time::Duration::ZERO);
    let locked = plugins_root.join("0.29.0");
    let mut attempted = Vec::new();

    let error = remove_legacy_candidates(candidates, |path| {
        attempted.push(path.to_path_buf());
        if path == locked {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "locked",
            ))
        } else {
            std::fs::remove_dir_all(path)
        }
    })
    .expect_err("one failed cleanup should be reported");

    assert_eq!(attempted.len(), 2);
    assert!(error.contains("LEGACY_PRESET_PLUGINS_REMOVE_FAILED"));
    assert!(error.contains(&locked.display().to_string()));
    assert!(locked.is_dir());
    assert!(!plugins_root.join("0.30.0").exists());
    assert!(plugins_root.join("0.31.0").is_dir());
}
