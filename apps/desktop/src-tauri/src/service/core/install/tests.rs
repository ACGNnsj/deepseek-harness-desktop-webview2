use super::*;

#[test]
fn build_allowlist_keeps_native_modules_and_blocks_protobufjs() {
    for allowed in ["@deepseek-ai/dsh-subprocess-local", "koffi", "node-pty"] {
        assert!(
            ALLOW_BUILDS
                .lines()
                .any(|line| line.contains(allowed) && line.trim_end().ends_with(": true")),
            "{allowed} must be allowed"
        );
    }
    assert!(ALLOW_BUILDS.contains("protobufjs: false"));
}

#[test]
fn output_tail_keeps_the_last_twelve_lines() {
    let mut stdout = String::default();
    for index in 0..20 {
        stdout.push_str(&format!("line-{index}\n"));
    }
    let tail = output_tail(stdout.as_bytes(), b"");
    assert!(tail.contains("line-19"));
    assert!(!tail.contains("line-7"));
    assert!(tail.starts_with("line-8"));
}

#[test]
fn node_shim_root_handles_a_bare_relative_install_dir() {
    let install = tempfile::tempdir_in(".").unwrap();
    let relative_install = Path::new(install.path().file_name().unwrap());
    let root = node_shim_root(relative_install).unwrap();

    assert_eq!(root, std::env::current_dir().unwrap().canonicalize().unwrap());
    assert_ne!(root, relative_install.canonicalize().unwrap());
}

#[test]
fn pkg_directory_delivery_is_linux_only() {
    assert_eq!(
        directory_core_delivery_for_os("linux"),
        DirectoryCoreDelivery::PkgRelease
    );
    assert_eq!(
        directory_core_delivery_for_os("windows"),
        DirectoryCoreDelivery::PnpmRegistry
    );
    assert_eq!(
        directory_core_delivery_for_os("macos"),
        DirectoryCoreDelivery::PnpmRegistry
    );
}

#[test]
fn release_catalog_selects_the_pkg_tag_for_an_exact_version() {
    let metas = vec![
        download::DshPkgReleaseMeta {
            tag: "dsh-0.3.0-rc.5-999".into(),
            prerelease: false,
        },
        download::DshPkgReleaseMeta {
            tag: "dsh-0.3.0-rc.4-777".into(),
            prerelease: false,
        },
        download::DshPkgReleaseMeta {
            tag: "dsh-0.3.0-rc.5-888".into(),
            prerelease: false,
        },
    ];
    assert_eq!(
        release_tag_for_version(&metas, "0.3.0-rc.5").as_deref(),
        Some("dsh-0.3.0-rc.5-999")
    );
    assert_eq!(release_tag_for_version(&metas, "0.3.0-rc.6"), None);
    assert_eq!(
        directory_versions_from_releases(&metas),
        vec!["0.3.0-rc.5".to_string(), "0.3.0-rc.4".to_string()]
    );
}

#[test]
fn pkg_directory_marker_must_match_the_installed_manifest_version() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("0.3.0-rc.5");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"deepseek-harness-pkg","private":true,"dependencies":{"@deepseek-ai/dsh":"0.3.0-rc.5"}}"#,
    )
    .unwrap();
    assert!(!is_pkg_directory_slot(&dir));
    assert!(directory_slot_ready(&dir, DirectoryCoreDelivery::PnpmRegistry));
    assert!(!directory_slot_ready(&dir, DirectoryCoreDelivery::PkgRelease));
    std::fs::write(
        dir.join(PKG_DIRECTORY_MARKER),
        r#"{"tag":"dsh-0.3.0-rc.5-999","asset":"deepseek-harness-pkg-linux.zip","sha256":"abc"}"#,
    )
    .unwrap();
    assert!(is_pkg_directory_slot(&dir));
    assert!(directory_slot_ready(&dir, DirectoryCoreDelivery::PkgRelease));
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"deepseek-harness-pkg","private":true,"dependencies":{"@deepseek-ai/dsh":"0.3.0-rc.4"}}"#,
    )
    .unwrap();
    assert!(!is_pkg_directory_slot(&dir));
}

#[derive(Clone, Copy)]
enum TestEntry {
    File,
    BrokenImports,
    Missing,
    Directory,
}

fn pkg_directory_zip(version: &str, entry: TestEntry) -> Vec<u8> {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;
    let sharp = r#"'use strict'
let sharp
const errors = []
if (!sharp && Boolean(process.versions.electron) && process.platform === 'linux') {
  try { sharp = require("@img/sharp-wasm32/sharp.node") } catch (err) { errors.push(err) }
}
if (!sharp) {
  try { sharp = require("@img/sharp-linux-x64/sharp.node") } catch (err) { errors.push(err) }
}
if (!sharp) {
  const error = new Error('Could not load the "sharp" module using the linux-x64 runtime')
  error.errors = errors
  throw error
}
module.exports = sharp
"#;
    let files = vec![
        (
            "package.json".to_string(),
            format!(
                r#"{{"name":"deepseek-harness-pkg","private":true,"dependencies":{{"@deepseek-ai/dsh":"{version}"}}}}"#
            ),
        ),
        (
            "node_modules/@deepseek-ai/dsh/package.json".to_string(),
            format!(r#"{{"name":"@deepseek-ai/dsh","version":"{version}","bin":{{"dsh":"lib/bin.js"}}}}"#),
        ),
        (
            "node_modules/sharp/package.json".into(),
            r#"{"name":"sharp","version":"0.35.5","main":"dist/sharp.cjs"}"#.into(),
        ),
        ("node_modules/sharp/dist/sharp.cjs".into(), sharp.into()),
        (
            "node_modules/@img/sharp-wasm32/package.json".into(),
            r#"{"name":"@img/sharp-wasm32","version":"0.35.5","main":"index.cjs","exports":{"./sharp.node":"./index.cjs","./package":"./package.json"}}"#.into(),
        ),
        (
            "node_modules/@img/sharp-wasm32/index.cjs".into(),
            "module.exports = { runtime: \"wasm\", sharpVersion: \"0.35.5\", vips: \"wasm-stub\" }\n".into(),
        ),
        (
            "node_modules/@img/sharp-linux-x64/package.json".into(),
            r#"{"name":"@img/sharp-linux-x64","version":"0.35.5"}"#.into(),
        ),
        (
            "node_modules/@img/sharp-linux-x64/sharp.node".into(),
            "native-trap".into(),
        ),
        (
            "node_modules/@emnapi/runtime/package.json".into(),
            r#"{"name":"@emnapi/runtime","version":"1.11.3","main":"index.js"}"#.into(),
        ),
        (
            "node_modules/@emnapi/runtime/index.js".into(),
            "module.exports = {}\n".into(),
        ),
        (
            "node_modules/tslib/package.json".into(),
            r#"{"name":"tslib","version":"2.8.1","main":"tslib.js"}"#.into(),
        ),
        ("node_modules/tslib/tslib.js".into(), "module.exports = {}\n".into()),
    ];
    let files: Vec<(String, String)> = files
        .into_iter()
        .map(|(path, content)| (path.to_string(), content))
        .collect();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, content) in files {
        writer
            .start_file(
                format!("deepseek-harness-pkg-linux/{path}"),
                SimpleFileOptions::default(),
            )
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    match entry {
        TestEntry::File => {
            writer
                .start_file(
                    "deepseek-harness-pkg-linux/node_modules/@deepseek-ai/dsh/lib/bin.js",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer
                .write_all(format!("console.log('{version}')\n").as_bytes())
                .unwrap();
        }
        TestEntry::BrokenImports => {
            writer
                .start_file(
                    "deepseek-harness-pkg-linux/node_modules/@deepseek-ai/dsh/lib/bin.js",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer
                .write_all(b"require('@deepseek-ai/dsh-missing-runtime-dependency')\n")
                .unwrap();
        }
        TestEntry::Directory => {
            writer
                .add_directory(
                    "deepseek-harness-pkg-linux/node_modules/@deepseek-ai/dsh/lib/bin.js/",
                    SimpleFileOptions::default(),
                )
                .unwrap();
        }
        TestEntry::Missing => {}
    }
    writer.finish().unwrap().into_inner()
}

struct TestPkgValidator;

#[async_trait]
impl<R: tauri::Runtime> PkgPayloadValidator<R> for TestPkgValidator {
    async fn validate_runnable(
        &self,
        _app: &AppHandle<R>,
        entry: &Path,
        version: &str,
    ) -> Result<(), String> {
        let output = std::process::Command::new("node")
            .arg(entry)
            .arg("--version")
            .output()
            .map_err(|error| format!("CORE_PAYLOAD_PROBE_FAILED: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "CORE_PAYLOAD_UNRUNNABLE: dsh {version} --version failed: {}",
                output_tail(&output.stdout, &output.stderr)
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.lines().any(|line| line.trim() == version) {
            return Err(format!(
                "CORE_PAYLOAD_VERSION_UNVERIFIED: expected dsh {version} from --version, got {}",
                stdout.trim()
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn pkg_directory_publish_extracts_verified_payload_that_loads_wasm_under_the_guard() {
    use sha2::{Digest, Sha256};
    let version = "0.3.0-rc.5";
    let tag = "dsh-0.3.0-rc.5-999";
    let asset = "deepseek-harness-pkg-linux.zip";
    let bytes = pkg_directory_zip(version, TestEntry::File);
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join(version);
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(
        &app,
        "main",
        tauri::WebviewUrl::default(),
    )
    .build()
    .unwrap();
    let window = window.as_ref().window();
    let tracker = download::ProgressTracker::new(&window, 1);
    let failed = publish_pkg_directory_payload(
        app.handle(),
        &dir,
        asset,
        bytes.clone(),
        &"0".repeat(64),
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap_err();
    assert!(failed.contains("CORE_INTEGRITY_FAILED"), "{failed}");
    assert!(!dir.exists());
    publish_pkg_directory_payload(
        app.handle(),
        &dir,
        asset,
        bytes,
        &digest,
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap();
    assert!(dir.join("node_modules/sharp/dist/sharp.cjs").is_file());
    assert!(dir.join("node_modules/@deepseek-ai/dsh/lib/bin.js").is_file());
    assert!(is_pkg_directory_slot(&dir));
    let existing = scratch.path().join("existing");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(existing.join("old-core.txt"), "old runnable core").unwrap();
    let wrong_bytes = pkg_directory_zip("0.3.0-rc.4", TestEntry::File);
    let mismatch = publish_pkg_directory_payload(
        app.handle(),
        &existing,
        asset,
        wrong_bytes.clone(),
        &format!("{:x}", Sha256::digest(&wrong_bytes)),
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap_err();
    assert!(mismatch.contains("CORE_INSTALL_VERSION_MISMATCH"), "{mismatch}");
    assert_eq!(
        std::fs::read_to_string(existing.join("old-core.txt")).unwrap(),
        "old runnable core"
    );
    assert!(!existing.join("package.json").exists());
    assert!(!existing.join(PKG_DIRECTORY_MARKER).exists());
    let missing_entry = pkg_directory_zip(version, TestEntry::Missing);
    let incomplete = publish_pkg_directory_payload(
        app.handle(),
        &existing,
        asset,
        missing_entry.clone(),
        &format!("{:x}", Sha256::digest(&missing_entry)),
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap_err();
    assert!(incomplete.contains("CORE_INSTALL_INCOMPLETE"), "{incomplete}");
    assert_eq!(
        std::fs::read_to_string(existing.join("old-core.txt")).unwrap(),
        "old runnable core"
    );
    let directory_entry = pkg_directory_zip(version, TestEntry::Directory);
    let incomplete_dir = publish_pkg_directory_payload(
        app.handle(),
        &existing,
        asset,
        directory_entry.clone(),
        &format!("{:x}", Sha256::digest(&directory_entry)),
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap_err();
    assert!(
        incomplete_dir.contains("CORE_INSTALL_INCOMPLETE"),
        "{incomplete_dir}"
    );
    assert_eq!(
        std::fs::read_to_string(existing.join("old-core.txt")).unwrap(),
        "old runnable core"
    );
    assert!(!existing.join("package.json").exists());
    let broken_entry = pkg_directory_zip(version, TestEntry::BrokenImports);
    let unrunnable = publish_pkg_directory_payload(
        app.handle(),
        &existing,
        asset,
        broken_entry.clone(),
        &format!("{:x}", Sha256::digest(&broken_entry)),
        tag,
        version,
        &tracker,
        PkgCommitProtection::CallerSerialized,
        &TestPkgValidator,
    )
    .await
    .unwrap_err();
    assert!(unrunnable.contains("CORE_PAYLOAD_UNRUNNABLE"), "{unrunnable}");
    assert_eq!(
        std::fs::read_to_string(existing.join("old-core.txt")).unwrap(),
        "old runnable core"
    );
    assert!(!existing.join("package.json").exists());
    assert!(!existing.join(PKG_DIRECTORY_MARKER).exists());
    let probe = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/service/core/pkg-directory-core.probe.cjs");
    let output = std::process::Command::new("node")
        .arg(&probe)
        .arg(&dir)
        .output()
        .expect("node is required to verify the Electron Linux sharp guard");
    assert!(
        output.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["runtime"], "wasm");
    assert_eq!(report["sharpVersion"], "0.35.5");
    assert_eq!(report["refusedNativeCode"], "ERR_DSH_SHARP_ELECTRON_LINUX");
    assert_eq!(report["dlopens"], serde_json::json!([]));
    assert_eq!(report["loadError"], serde_json::Value::Null);
}

struct FakePkgService {
    events: std::sync::Mutex<Vec<&'static str>>,
    owned: std::sync::atomic::AtomicBool,
    exclusive_error: std::sync::Mutex<Option<String>>,
    transition: std::sync::Arc<tokio::sync::Mutex<()>>,
    slot_dir: std::sync::Mutex<Option<std::path::PathBuf>>,
}

impl FakePkgService {
    fn new(owned: bool) -> Self {
        Self {
            events: std::sync::Mutex::new(Vec::new()),
            owned: std::sync::atomic::AtomicBool::new(owned),
            exclusive_error: std::sync::Mutex::new(None),
            transition: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            slot_dir: std::sync::Mutex::new(None),
        }
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }

    fn is_owned(&self) -> bool {
        self.owned.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl<R: tauri::Runtime> PkgSlotService<R> for FakePkgService {
    async fn acquire_core_transition(&self) -> Result<OwnedMutexGuard<()>, String> {
        self.events.lock().unwrap().push("transition");
        Ok(self.transition.clone().lock_owned().await)
    }

    fn require_exclusive_profile(&self) -> Result<(), String> {
        self.events.lock().unwrap().push("exclusive");
        match self.exclusive_error.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn has_owned_process(&self) -> bool {
        self.is_owned()
    }

    async fn stop(&self, _app: AppHandle<R>) -> Result<(), String> {
        let transition_held = self.transition.try_lock().is_err();
        let slot_held = self
            .slot_dir
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|dir| download::slot_lock(dir).try_lock().is_err());
        self.events.lock().unwrap().push(if transition_held && slot_held {
            "stop(locked)"
        } else {
            "stop(unlocked)"
        });
        self.owned
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn terminate_stale(&self, _app: AppHandle<R>) -> Result<(), String> {
        self.events.lock().unwrap().push("terminate");
        Ok(())
    }

    async fn start(&self, _app: AppHandle<R>) -> Result<(), String> {
        self.events.lock().unwrap().push("start");
        self.owned
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

fn standalone_commit_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    tauri::App<tauri::test::MockRuntime>,
) {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("0.3.0-rc.5");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old-core.txt"), "old working core").unwrap();
    std::fs::write(dir.join("entry.js"), "// old entry\n").unwrap();
    let staged = scratch.path().join("staged");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("new-core.txt"), "new pkg payload").unwrap();
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    (scratch, dir, staged, app)
}

#[tokio::test]
async fn standalone_active_slot_commit_holds_transition_and_slot_lock_through_stop() {
    let (_scratch, dir, staged, app) = standalone_commit_fixture();
    let service = FakePkgService::new(true);
    *service.slot_dir.lock().unwrap() = Some(dir.clone());
    let checked_under_locks = std::sync::atomic::AtomicBool::new(false);
    let is_active = || {
        let transition_held = service.transition.try_lock().is_err();
        let slot_held = download::slot_lock(&dir).try_lock().is_err();
        checked_under_locks.store(transition_held && slot_held, std::sync::atomic::Ordering::SeqCst);
        true
    };
    commit_pkg_payload_guarded(
        app.handle().clone(),
        &service,
        &staged,
        &dir,
        is_active,
        dir.join("entry.js"),
    )
    .await
    .unwrap();
    assert!(checked_under_locks.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        service.events(),
        vec!["transition", "exclusive", "stop(locked)", "terminate", "start"]
    );
    assert!(dir.join("new-core.txt").is_file());
    assert!(!dir.join("old-core.txt").exists());
    assert!(service.is_owned());
    assert!(service.transition.try_lock().is_ok());
    assert!(download::slot_lock(&dir).try_lock().is_ok());
}

#[tokio::test]
async fn standalone_inactive_slot_commit_does_not_stop_or_activate_the_running_core() {
    let (_scratch, dir, staged, app) = standalone_commit_fixture();
    let service = FakePkgService::new(true);
    *service.slot_dir.lock().unwrap() = Some(dir.clone());
    let checked_under_locks = std::sync::atomic::AtomicBool::new(false);
    let is_active = || {
        let transition_held = service.transition.try_lock().is_err();
        let slot_held = download::slot_lock(&dir).try_lock().is_err();
        checked_under_locks.store(transition_held && slot_held, std::sync::atomic::Ordering::SeqCst);
        false
    };
    commit_pkg_payload_guarded(
        app.handle().clone(),
        &service,
        &staged,
        &dir,
        is_active,
        dir.join("entry.js"),
    )
    .await
    .unwrap();
    assert!(checked_under_locks.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(service.events(), vec!["transition"]);
    assert!(dir.join("new-core.txt").is_file());
    assert!(service.is_owned());
    assert!(download::slot_lock(&dir).try_lock().is_ok());
}

#[tokio::test]
async fn standalone_active_slot_commit_refuses_to_stop_when_exclusive_check_rejects() {
    let (_scratch, dir, staged, app) = standalone_commit_fixture();
    let service = FakePkgService::new(true);
    *service.exclusive_error.lock().unwrap() = Some("CORE_IN_USE: other profile".into());
    let error = commit_pkg_payload_guarded(
        app.handle().clone(),
        &service,
        &staged,
        &dir,
        || true,
        dir.join("entry.js"),
    )
    .await
    .unwrap_err();
    assert!(error.contains("CORE_IN_USE"), "{error}");
    assert_eq!(service.events(), vec!["transition", "exclusive"]);
    assert!(dir.join("old-core.txt").is_file());
    assert!(!dir.join("new-core.txt").exists());
    assert!(service.is_owned());
}

#[tokio::test]
async fn standalone_active_slot_commit_restarts_old_core_when_commit_fails_after_stop() {
    let (_scratch, dir, _staged, app) = standalone_commit_fixture();
    let missing_staged = dir.parent().unwrap().join("missing-staged");
    let service = FakePkgService::new(true);
    *service.slot_dir.lock().unwrap() = Some(dir.clone());
    let error = commit_pkg_payload_guarded(
        app.handle().clone(),
        &service,
        &missing_staged,
        &dir,
        || true,
        dir.join("entry.js"),
    )
    .await
    .unwrap_err();
    assert!(error.contains("INSTALL_COMMIT_FAILED"), "{error}");
    assert_eq!(
        service.events(),
        vec!["transition", "exclusive", "stop(locked)", "terminate", "start"]
    );
    assert!(dir.join("old-core.txt").is_file());
    assert!(dir.join("entry.js").is_file());
    assert!(!dir.join("new-core.txt").exists());
    assert!(service.is_owned());
    assert!(download::slot_lock(&dir).try_lock().is_ok());
}
