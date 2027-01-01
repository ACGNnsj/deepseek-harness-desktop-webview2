use std::io::{Read, Write};
use super::*;
use super::archive::*;

#[cfg(unix)]
#[test]
fn snapshot_round_trip_preserves_executable_and_private_file_modes() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("source");
    fs::create_dir_all(package.join("private")).unwrap();
    for (name, mode) in [("helper", 0o751), ("private/config", 0o600)] {
        let path = package.join(name);
        fs::write(&path, b"original").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fs::set_permissions(&package, fs::Permissions::from_mode(0o750)).unwrap();
    fs::set_permissions(package.join("private"), fs::Permissions::from_mode(0o700)).unwrap();
    let archive = root.path().join("snapshot.tgz");
    let encoder = flate2::write::GzEncoder::new(
        fs::File::create(&archive).unwrap(),
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(encoder);
    append_package_tree(&mut builder, &package, Path::new("package")).unwrap();
    builder.into_inner().unwrap().finish().unwrap();
    let target = root.path().join("restored");
    crate::service::backup::archive::extract_archive_gzip(&archive, &target).unwrap();
    for (name, expected) in [("helper", 0o751), ("private/config", 0o600)] {
        let restored = target.join("package").join(name);
        assert_eq!(fs::read(&restored).unwrap(), b"original");
        assert_eq!(
            fs::metadata(restored).unwrap().permissions().mode() & 0o7777,
            expected,
            "{name}"
        );
    }
    for (name, expected) in [("package", 0o750), ("package/private", 0o700)] {
        assert_eq!(
            fs::metadata(target.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            expected,
            "{name}"
        );
    }
}

/// 构造临时 node_modules 下插件包目录（真实目录形态，非 pnpm 链接）。
fn setup_package(root: &Path, name: &str) {
    let pkg = root.join("node_modules").join(name);
    fs::create_dir_all(&pkg).unwrap();
    fs::write(
        pkg.join("package.json"),
        format!(r#"{{"name":"{name}","version":"1.0.0","main":"lib/index.js"}}"#),
    )
    .unwrap();
    fs::create_dir_all(pkg.join("lib")).unwrap();
    fs::write(pkg.join("lib").join("index.js"), "module.exports = {};").unwrap();
}

#[test]
fn filename_sanitizes_scoped_and_rejects_traversal() {
    assert_eq!(snapshot_filename("dsh-market").unwrap(), "dsh-market.tgz");
    assert_eq!(snapshot_filename("@scope/pkg").unwrap(), "_scope_pkg.tgz");
    assert!(snapshot_filename("..").is_err());
    assert!(snapshot_filename("").is_err());
    assert!(snapshot_filename("../x").is_err());
    assert!(snapshot_filename("a/b").is_ok()); // 净化后合法
}

#[test]
fn count_tree_skips_symlinks() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-count-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("a.txt"), "hello").unwrap();
    fs::write(dir.join("sub").join("b.txt"), "world").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("link.txt")).unwrap();
    }
    let (files, size) = count_tree(&dir);
    assert_eq!(files, 2);
    assert_eq!(size, 10);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_round_trip_creates_and_reads_manifest() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-rt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    setup_package(&dir, "dsh-market");
    let real = resolve_real_target(&dir.join("node_modules"), "dsh-market").unwrap();
    let (entry_count, archive_size) = count_tree(&real);
    let manifest = SnapshotManifest {
        plugin_id: "dsh-market".to_string(),
        created: "2026-08-30T12-00-00".to_string(),
        include_config: false,
        spec: "dsh-market".to_string(),
        patches: Vec::new(),
        entry_count,
        archive_size,
    };
    let archive = dir.join("snap.tgz");
    write_archive_atomic(&archive, |tmp| {
        let file = fs::File::create(tmp).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(enc);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, MANIFEST_NAME, &bytes[..])
            .unwrap();
        append_package_tree(&mut builder, &real, Path::new(PACKAGE_PREFIX)).unwrap();
        builder.finish().unwrap();
        Ok(())
    })
    .unwrap();

    let read = read_manifest(&archive).unwrap();
    assert_eq!(read.plugin_id, "dsh-market");
    assert_eq!(read.entry_count, entry_count);
    assert_eq!(read.archive_size, archive_size);
    verify_archive_integrity(&archive, &read).unwrap();

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_round_trip_restores_package_content() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-ext-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    setup_package(&dir, "dsh-market");
    let real = resolve_real_target(&dir.join("node_modules"), "dsh-market").unwrap();
    let (entry_count, archive_size) = count_tree(&real);
    let manifest = SnapshotManifest {
        plugin_id: "dsh-market".to_string(),
        created: "2026-08-30T12-00-00".to_string(),
        include_config: false,
        spec: "dsh-market".to_string(),
        patches: Vec::new(),
        entry_count,
        archive_size,
    };
    let archive = dir.join("snap.tgz");
    write_archive_atomic(&archive, |tmp| {
        let file = fs::File::create(tmp).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(enc);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, MANIFEST_NAME, &bytes[..])
            .unwrap();
        append_package_tree(&mut builder, &real, Path::new(PACKAGE_PREFIX)).unwrap();
        builder.finish().unwrap();
        Ok(())
    })
    .unwrap();

    // 还原到新目录（快照归档为 gzip，用 extract_archive_gzip 解压）
    let target = dir.join("restored");
    crate::service::backup::archive::extract_archive_gzip(&archive, &target).unwrap();
    let pkg = target.join(PACKAGE_PREFIX);
    assert!(pkg.join("package.json").is_file());
    assert!(pkg.join("lib").join("index.js").is_file());
    let text = fs::read_to_string(pkg.join("package.json")).unwrap();
    assert!(text.contains("dsh-market"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolve_restore_target_handles_real_dir_and_missing() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-tgt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("node_modules")).unwrap();
    setup_package(&dir, "pkg-a");
    // 真实目录
    let t = resolve_restore_target(&dir.join("node_modules"), "pkg-a").unwrap();
    assert_eq!(t, dir.join("node_modules").join("pkg-a"));
    // 未安装：返回目标路径（不报错）
    let t2 = resolve_restore_target(&dir.join("node_modules"), "pkg-b").unwrap();
    assert_eq!(t2, dir.join("node_modules").join("pkg-b"));
    let _ = fs::remove_dir_all(&dir);
}

fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(format!("mklink /J \"{}\" \"{}\"", link.display(), target.display()))
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn restore_target_rejects_links_to_home_and_node_modules_root() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-escape-{}", std::process::id()));
    fs::create_dir_all(dir.join("profiles/web/node_modules")).unwrap();
    fs::create_dir_all(dir.join("sessions")).unwrap();
    fs::write(dir.join("sessions/session.jsonl"), "turn 484").unwrap();
    let node_modules = dir.join("profiles/web/node_modules");
    link_directory(&dir, &node_modules.join("home-alias"));
    link_directory(&node_modules, &node_modules.join("root-alias"));
    let home_result = resolve_restore_target(&node_modules, "home-alias");
    let root_result = resolve_restore_target(&node_modules, "root-alias");
    assert_eq!(fs::read_to_string(dir.join("sessions/session.jsonl")).unwrap(), "turn 484");
    fs::remove_dir_all(&dir).unwrap();
    assert!(home_result.unwrap_err().starts_with("SNAPSHOT_TARGET_ESCAPE:"));
    assert!(root_result.unwrap_err().starts_with("SNAPSHOT_TARGET_ESCAPE:"));
}

#[test]
fn restore_target_rejects_scoped_parent_link_escape() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-scope-{}", std::process::id()));
    let node_modules = dir.join("profile/node_modules");
    let outside = dir.join("outside");
    fs::create_dir_all(&node_modules).unwrap();
    fs::create_dir_all(outside.join("pkg")).unwrap();
    link_directory(&outside, &node_modules.join("@scope"));
    let existing = resolve_restore_target(&node_modules, "@scope/pkg");
    let missing = resolve_restore_target(&node_modules, "@scope/missing");
    fs::remove_dir_all(&dir).unwrap();
    assert!(existing.unwrap_err().starts_with("SNAPSHOT_TARGET_ESCAPE:"));
    assert!(missing.unwrap_err().starts_with("SNAPSHOT_TARGET_ESCAPE:"));
}

#[test]
fn restore_target_accepts_pnpm_link_within_node_modules() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-pnpm-{}", std::process::id()));
    let node_modules = dir.join("node_modules");
    let package = node_modules.join(".pnpm/pkg@1.0.0/node_modules/pkg");
    fs::create_dir_all(&package).unwrap();
    link_directory(&package, &node_modules.join("pkg"));
    let expected = dunce::canonicalize(&package).unwrap();
    let result = resolve_restore_target(&node_modules, "pkg");
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(result.unwrap(), expected);
}

#[test]
fn write_back_manifest_refs_restores_deps_and_bundles() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-wb-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let manifest_path = dir.join("package.json");
    fs::write(
        &manifest_path,
        r#"{"name":"dsh-profile-web","dependencies":{},"dsh":{"profile":{"bundles":[]}}}"#,
    )
    .unwrap();

    // 写回引用：dependencies + bundles 都应补入
    write_back_manifest_refs_at(&manifest_path, "dsh-market", "dsh-market");
    let content = fs::read_to_string(&manifest_path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(value["dependencies"]["dsh-market"], "dsh-market");
    assert_eq!(value["dsh"]["profile"]["bundles"][0], "dsh-market");

    // 幂等：再次写回不重复追加
    write_back_manifest_refs_at(&manifest_path, "dsh-market", "dsh-market");
    let content = fs::read_to_string(&manifest_path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(value["dependencies"].as_object().unwrap().len(), 1);
    assert_eq!(
        value["dsh"]["profile"]["bundles"].as_array().unwrap().len(),
        1
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn write_back_manifest_refs_creates_sections_when_missing() {
    let dir = std::env::temp_dir().join(format!("dsh-snap-wb2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let manifest_path = dir.join("package.json");
    fs::write(&manifest_path, r#"{"name":"dsh-profile-web"}"#).unwrap();

    // 无 dependencies / dsh 段：应整体创建，spec 为空时版本回落 `*`
    write_back_manifest_refs_at(&manifest_path, "@scope/pkg", "");
    let content = fs::read_to_string(&manifest_path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(value["dependencies"]["@scope/pkg"], "*");
    assert_eq!(value["dsh"]["profile"]["bundles"][0], "@scope/pkg");

    let _ = fs::remove_dir_all(&dir);
}
