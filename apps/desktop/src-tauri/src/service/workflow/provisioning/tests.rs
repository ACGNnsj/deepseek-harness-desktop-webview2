use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::service::download::LatestDshPkg;
use crate::service::workflow::{InstallFailure, status::Status};

use super::{
    CoreInstallPlan, CoreTransitionAction, DeliveryMode, LocalStateSnapshot, ProvisioningHost,
    check_dsh_update, install_dependencies, pkg_directory_repair_pending, runtime_ready,
};

struct FakeHost {
    state: LocalStateSnapshot,
    redirection_guard_err: Option<String>,
    install_lock: tokio::sync::Mutex<()>,
    core_transition_busy: bool,
    latest_pkg: Result<LatestDshPkg, String>,
    pkg_tags: Result<Vec<(String, String)>, String>,
    pkg_release_tags: HashMap<String, Option<String>>,
    latest_npm: Result<Option<String>, String>,
    install_results: Mutex<VecDeque<Result<bool, InstallFailure>>>,

    recovered_commits: Mutex<usize>,
    transition_actions: Mutex<Vec<CoreTransitionAction>>,
    healed_identities: Mutex<Vec<(String, String)>>,
    marked_installed: Mutex<usize>,
    statuses: Mutex<Vec<Status>>,
    executed_plans: Mutex<Vec<CoreInstallPlan>>,
}

impl FakeHost {
    fn ready_core_asar(version: &str) -> Self {
        Self {
            state: LocalStateSnapshot {
                dsh_files_ok: true,
                npm_ok: true,
                pnpm_ok: true,
                git_ok: true,
                store_installed: true,
                delivery_mode: DeliveryMode::CoreAsar,
                format_pending: false,
                local_active: false,
                preview_active: false,
                active_version: Some(version.into()),
                installed_version: Some(version.into()),
                managed_version: Some(version.into()),
                record_commit: Some("oldcommit".into()),
                record_tag: Some(format!("dsh-{version}-oldcommit")),
                active_slot_is_managed_npm: false,
                active_slot_is_pkg_ready: false,
            },
            redirection_guard_err: None,
            install_lock: tokio::sync::Mutex::new(()),
            core_transition_busy: false,
            latest_pkg: Ok(pkg_release(version, "oldcommit", Some("sha256"))),
            pkg_tags: Ok(Vec::new()),
            pkg_release_tags: HashMap::new(),
            latest_npm: Ok(Some(version.into())),
            install_results: Mutex::new(VecDeque::from([Ok(true)])),
            recovered_commits: Mutex::new(0),
            transition_actions: Mutex::new(Vec::new()),
            healed_identities: Mutex::new(Vec::new()),
            marked_installed: Mutex::new(0),
            statuses: Mutex::new(Vec::new()),
            executed_plans: Mutex::new(Vec::new()),
        }
    }

    fn pkg_directory(version: Option<&str>, dsh_files_ok: bool, pkg_ready: bool) -> Self {
        let mut host = Self::ready_core_asar(version.unwrap_or("0.3.0-rc.5"));
        host.state.delivery_mode = DeliveryMode::PkgDirectory;
        host.state.dsh_files_ok = dsh_files_ok;
        host.state.active_version = version.map(str::to_string);
        host.state.installed_version = dsh_files_ok.then(|| version.map(str::to_string)).flatten();
        host.state.managed_version = version.map(str::to_string);
        host.state.active_slot_is_managed_npm = version.is_some();
        host.state.active_slot_is_pkg_ready = pkg_ready;
        host
    }

    fn npm_directory(version: Option<&str>, dsh_files_ok: bool) -> Self {
        let mut host = Self::ready_core_asar(version.unwrap_or("0.3.1"));
        host.state.delivery_mode = DeliveryMode::NpmDirectory;
        host.state.dsh_files_ok = dsh_files_ok;
        host.state.active_version = version.map(str::to_string);
        host.state.installed_version = dsh_files_ok.then(|| version.map(str::to_string)).flatten();
        host.state.managed_version = version.map(str::to_string);
        host
    }

    fn with_install_result(self, result: Result<bool, InstallFailure>) -> Self {
        *self.install_results.lock().unwrap() = VecDeque::from([result]);
        self
    }

    fn executed_plans(&self) -> Vec<CoreInstallPlan> {
        self.executed_plans.lock().unwrap().clone()
    }

    fn statuses(&self) -> Vec<Status> {
        self.statuses.lock().unwrap().clone()
    }

    fn transition_actions(&self) -> Vec<CoreTransitionAction> {
        self.transition_actions.lock().unwrap().clone()
    }
}

fn pkg_release(version: &str, commit: &str, digest: Option<&str>) -> LatestDshPkg {
    LatestDshPkg {
        tag: format!("dsh-{version}-{commit}"),
        commit: commit.into(),
        asset_url: "https://example.invalid/core.asar.zip".into(),
        digest: digest.map(str::to_string),
    }
}

fn failure(
    committed: bool,
    service_was_running: bool,
    service_restored: bool,
    previous_core_runnable: bool,
) -> InstallFailure {
    InstallFailure {
        message: "boom".into(),
        committed,
        service_was_running,
        service_restored,
        previous_core_runnable,
    }
}

impl ProvisioningHost for FakeHost {
    type InstallGuard<'a>
        = tokio::sync::MutexGuard<'a, ()>
    where
        Self: 'a;

    fn escape_inherited_redirection_guard(&self) -> Result<(), String> {
        match &self.redirection_guard_err {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    fn try_lock_install(&self) -> Option<Self::InstallGuard<'_>> {
        self.install_lock.try_lock().ok()
    }

    async fn recover_interrupted_pkg_commits(&self) {
        *self.recovered_commits.lock().unwrap() += 1;
    }

    async fn inspect_local_state(&self) -> Result<LocalStateSnapshot, String> {
        Ok(self.state.clone())
    }

    async fn fetch_latest_pkg(&self) -> Result<LatestDshPkg, String> {
        self.latest_pkg.clone()
    }

    async fn fetch_pkg_tags(&self) -> Result<Vec<(String, String)>, String> {
        self.pkg_tags.clone()
    }

    async fn pkg_release_tag_for_version(&self, version: &str) -> Result<Option<String>, String> {
        Ok(self.pkg_release_tags.get(version).cloned().flatten())
    }

    async fn fetch_latest_npm(&self) -> Result<Option<String>, String> {
        self.latest_npm.clone()
    }

    fn try_with_core_transition(&self, action: CoreTransitionAction) -> bool {
        if self.core_transition_busy {
            return false;
        }
        self.transition_actions.lock().unwrap().push(action);
        true
    }

    fn heal_pkg_identity(&self, commit: String, tag: String) {
        self.healed_identities.lock().unwrap().push((commit, tag));
    }

    fn mark_store_installed(&self) {
        *self.marked_installed.lock().unwrap() += 1;
    }

    fn set_and_emit_status(&self, status: Status) {
        self.statuses.lock().unwrap().push(status);
    }

    async fn execute_install(&self, plan: CoreInstallPlan) -> Result<bool, InstallFailure> {
        self.executed_plans.lock().unwrap().push(plan);
        self.install_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(true))
    }
}

// --- runtime_ready ---

#[tokio::test]
async fn runtime_ready_recovers_commits_and_requires_all_four_runtimes() {
    let mut host = FakeHost::ready_core_asar("0.3.1");
    assert!(runtime_ready(&host).await.unwrap());
    assert_eq!(*host.recovered_commits.lock().unwrap(), 1);

    host.state.git_ok = false;
    assert!(!runtime_ready(&host).await.unwrap());
}

// --- check_dsh_update ---

#[tokio::test]
async fn check_dsh_update_compares_semver_against_active_core_and_respects_preview() {
    // Older or equal latest release is suppressed
    let mut host = FakeHost::ready_core_asar("0.2.0-rc.1");
    host.latest_pkg = Ok(pkg_release("0.1.7-rc.2", "c1", Some("d")));
    assert!(check_dsh_update(&host).await.unwrap().is_none());

    host.latest_pkg = Ok(pkg_release("0.2.0-rc.1", "c2", Some("d")));
    assert!(check_dsh_update(&host).await.unwrap().is_none());

    // Strictly newer semver rc (rc.10 > rc.9) prompts update with core_asar flag
    host.state.active_version = Some("0.1.7-rc.9".into());
    host.latest_pkg = Ok(pkg_release("0.1.7-rc.10", "c3", Some("d")));
    let info = check_dsh_update(&host).await.unwrap().unwrap();
    assert_eq!(info.version, "0.1.7-rc.10");
    assert!(info.core_asar);

    // Unparseable or missing active version still prompts rather than silently suppressing
    host.state.active_version = None;
    assert!(check_dsh_update(&host).await.unwrap().is_some());

    // Preview core active suppresses prompt
    host.state.active_version = Some("0.1.7-rc.9".into());
    host.state.preview_active = true;
    assert!(check_dsh_update(&host).await.unwrap().is_none());
}

#[tokio::test]
async fn check_dsh_update_routes_pkg_vs_npm_by_delivery_mode() {
    // PkgDirectory uses pkg feed and reports core_asar = false
    let mut pkg_host = FakeHost::pkg_directory(Some("0.3.0-rc.4"), true, true);
    pkg_host.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    pkg_host.latest_npm = Err("npm should not be called".into());
    let info = check_dsh_update(&pkg_host).await.unwrap().unwrap();
    assert_eq!(info.version, "0.3.0-rc.5");
    assert!(!info.core_asar);

    // NpmDirectory uses npm feed
    let mut npm_host = FakeHost::npm_directory(Some("0.3.1"), true);
    npm_host.latest_pkg = Err("pkg should not be called".into());
    npm_host.latest_npm = Ok(Some("0.3.2".into()));
    let info = check_dsh_update(&npm_host).await.unwrap().unwrap();
    assert_eq!(info.version, "0.3.2");
    assert!(!info.core_asar);

    // format_pending suppresses check
    npm_host.state.format_pending = true;
    assert!(check_dsh_update(&npm_host).await.unwrap().is_none());
}

// --- pkg_directory_repair_pending ---

#[tokio::test]
async fn pkg_directory_repair_pending_only_returns_true_when_repair_payload_exists() {
    // Same-version legacy npm slot with matching pkg release -> repair pending
    let mut host = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false);
    host.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert!(pkg_directory_repair_pending(&host).await);

    // Already pkg-ready -> not pending
    host.state.active_slot_is_pkg_ready = true;
    assert!(!pkg_directory_repair_pending(&host).await);

    // Higher installed version without published pkg release -> not pending (never downgrade)
    let mut higher = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false);
    higher.latest_pkg = Ok(pkg_release("0.3.0-rc.4", "c4", Some("d")));
    assert!(!pkg_directory_repair_pending(&higher).await);

    // Higher installed version WITH published pkg release -> pending
    higher
        .pkg_release_tags
        .insert("0.3.0-rc.5".into(), Some("dsh-0.3.0-rc.5-c5".into()));
    assert!(pkg_directory_repair_pending(&higher).await);

    // Network failure -> not pending
    higher.latest_pkg = Err("offline".into());
    assert!(!pkg_directory_repair_pending(&higher).await);
}

// --- install_dependencies: concurrency, Record Healing & Auxiliary Dependency ---

#[tokio::test]
async fn install_dependencies_skips_when_install_lock_is_already_held() {
    let host = FakeHost::ready_core_asar("0.3.1");
    let _held = host.install_lock.try_lock().unwrap();
    assert!(!install_dependencies(&host).await.unwrap());
    assert_eq!(*host.recovered_commits.lock().unwrap(), 0);
    assert!(host.executed_plans().is_empty());
}

#[tokio::test]
async fn install_dependencies_record_healing_shortcut_never_downloads_and_respects_transition_lock() {
    let mut host = FakeHost::ready_core_asar("0.3.1");
    host.state.store_installed = false;
    host.latest_pkg = Err("network must not be queried during Record Healing".into());

    assert!(!install_dependencies(&host).await.unwrap());
    assert!(host.executed_plans().is_empty());
    assert_eq!(
        host.transition_actions(),
        vec![
            CoreTransitionAction::RecordMappings,
            CoreTransitionAction::HealInstalledAndSyncCli,
        ]
    );

    // When core_transition is busy, heal is skipped gracefully without error
    let mut busy_host = FakeHost::ready_core_asar("0.3.1");
    busy_host.state.store_installed = false;
    busy_host.core_transition_busy = true;
    assert!(!install_dependencies(&busy_host).await.unwrap());
    assert!(busy_host.transition_actions().is_empty());
    assert!(busy_host.executed_plans().is_empty());
}

#[tokio::test]
async fn install_dependencies_auxiliary_dependency_shortcut_skips_core_update_check() {
    let mut host = FakeHost::ready_core_asar("0.3.1").with_install_result(Ok(false));
    host.state.git_ok = false;
    host.latest_pkg = Err("must not check core updates when only git/npm is missing".into());

    assert!(!install_dependencies(&host).await.unwrap());
    assert!(matches!(host.executed_plans().as_slice(), [CoreInstallPlan::AuxiliaryOnly]));
    assert_eq!(host.statuses(), vec![Status::Installing]);
    assert_eq!(
        host.transition_actions(),
        vec![
            CoreTransitionAction::RecordMappings,
            CoreTransitionAction::SyncCliLink,
        ]
    );

    // Auxiliary install failure resets status to Stopped
    let mut failing = FakeHost::ready_core_asar("0.3.1")
        .with_install_result(Err(failure(false, false, false, true)));
    failing.state.npm_ok = false;
    let err = install_dependencies(&failing).await.unwrap_err();
    assert_eq!(err, "boom");
    assert_eq!(failing.statuses(), vec![Status::Installing, Status::Stopped]);
}

// --- install_dependencies: CoreAsar ---

#[tokio::test]
async fn install_dependencies_core_asar_preserves_newer_installed_or_managed_version() {
    // Installed 0.1.1-rc.3 > latest 0.1.1-rc.2 -> no downgrade
    let mut host = FakeHost::ready_core_asar("0.1.1-rc.3");
    host.latest_pkg = Ok(pkg_release("0.1.1-rc.2", "c2", Some("d")));
    assert!(!install_dependencies(&host).await.unwrap());
    assert!(host.executed_plans().is_empty());

    // Local active 0.3.1 but managed preview 0.4.0 > latest 0.3.2 -> no downgrade
    let mut local_host = FakeHost::ready_core_asar("0.3.1");
    local_host.state.local_active = true;
    local_host.state.managed_version = Some("0.4.0".into());
    local_host.latest_pkg = Ok(pkg_release("0.3.2", "c3", Some("d")));
    assert!(!install_dependencies(&local_host).await.unwrap());
    assert!(local_host.executed_plans().is_empty());
}

#[tokio::test]
async fn install_dependencies_core_asar_handles_local_core_stale_record_and_missing_digest() {
    // Local active at 0.3.1 with stale managed record -> same version 0.3.1 is NOT re-downloaded
    let mut host = FakeHost::ready_core_asar("0.3.1");
    host.state.local_active = true;
    host.state.record_commit = Some("oldcommit".into());
    host.state.record_tag = Some("dsh-0.3.1-oldcommit".into());
    host.latest_pkg = Ok(pkg_release("0.3.1", "newcommit", Some("d")));
    assert!(!install_dependencies(&host).await.unwrap());
    assert!(host.executed_plans().is_empty());
    assert!(host.healed_identities.lock().unwrap().is_empty());

    // Managed (non-local) at 0.3.1 with older commit -> updates
    host.state.local_active = false;
    assert!(install_dependencies(&host).await.unwrap());
    assert!(matches!(
        host.executed_plans().as_slice(),
        [CoreInstallPlan::CoreAsar(Some(_))]
    ));
    assert_eq!(*host.marked_installed.lock().unwrap(), 1);

    // Rate-limited (missing digest) -> keeps local install, does not execute
    let mut rate_limited = FakeHost::ready_core_asar("0.3.1");
    rate_limited.latest_pkg = Ok(pkg_release("0.3.2", "newcommit", None));
    assert!(!install_dependencies(&rate_limited).await.unwrap());
    assert!(rate_limited.executed_plans().is_empty());
}

// --- install_dependencies: PkgDirectory ---

#[tokio::test]
async fn install_dependencies_pkg_directory_repairs_updates_and_rejects_unrepairable_damage() {
    // Fresh install -> DirectoryCore(Some(latest))
    let mut fresh = FakeHost::pkg_directory(None, false, false);
    fresh.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert!(install_dependencies(&fresh).await.unwrap());
    assert!(matches!(
        fresh.executed_plans().as_slice(),
        [CoreInstallPlan::DirectoryCore(Some(v))] if v == "0.3.0-rc.5"
    ));

    // Damaged higher managed core with NO matching pkg release -> CORE_REPAIR_UNAVAILABLE
    let mut damaged = FakeHost::pkg_directory(Some("0.3.0-rc.5"), false, false);
    damaged.latest_pkg = Ok(pkg_release("0.3.0-rc.4", "c4", Some("d")));
    let err = install_dependencies(&damaged).await.unwrap_err();
    assert!(err.starts_with("CORE_REPAIR_UNAVAILABLE:"));
    assert!(damaged.executed_plans().is_empty());

    // Damaged higher managed core WITH matching pkg release -> repairs exact version
    damaged
        .pkg_release_tags
        .insert("0.3.0-rc.5".into(), Some("dsh-0.3.0-rc.5-c5".into()));
    assert!(install_dependencies(&damaged).await.unwrap());
    assert!(matches!(
        damaged.executed_plans().as_slice(),
        [CoreInstallPlan::DirectoryCore(Some(v))] if v == "0.3.0-rc.5"
    ));
}

#[tokio::test]
async fn install_dependencies_optional_pkg_repair_defers_only_when_uncommitted_and_restored() {
    // Uncommitted + service restored + previous core runnable -> deferred Ok(false) & Running status
    let mut host = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false)
        .with_install_result(Err(failure(false, true, true, true)));
    host.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert!(!install_dependencies(&host).await.unwrap());
    assert_eq!(host.statuses(), vec![Status::Installing, Status::Running]);

    // Uncommitted + service was not running + previous core runnable -> deferred Ok(false) & Stopped
    let mut stopped_host = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false)
        .with_install_result(Err(failure(false, false, false, true)));
    stopped_host.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert!(!install_dependencies(&stopped_host).await.unwrap());
    assert_eq!(
        stopped_host.statuses(),
        vec![Status::Installing, Status::Stopped]
    );

    // Already committed -> must NOT defer
    let mut committed = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false)
        .with_install_result(Err(failure(true, true, true, true)));
    committed.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert_eq!(install_dependencies(&committed).await.unwrap_err(), "boom");
    assert_eq!(
        committed.statuses(),
        vec![Status::Installing, Status::Running]
    );

    // Service was running but NOT restored -> must NOT defer and resets to Stopped
    let mut not_restored = FakeHost::pkg_directory(Some("0.3.0-rc.5"), true, false)
        .with_install_result(Err(failure(false, true, false, true)));
    not_restored.latest_pkg = Ok(pkg_release("0.3.0-rc.5", "c5", Some("d")));
    assert_eq!(
        install_dependencies(&not_restored).await.unwrap_err(),
        "boom"
    );
    assert_eq!(
        not_restored.statuses(),
        vec![Status::Installing, Status::Stopped]
    );
}

// --- install_dependencies: NpmDirectory ---

#[tokio::test]
async fn install_dependencies_npm_directory_preserves_higher_version_and_updates_when_newer() {
    let mut host = FakeHost::npm_directory(Some("0.3.2"), true);
    host.latest_npm = Ok(Some("0.3.1".into()));
    assert!(!install_dependencies(&host).await.unwrap());
    assert!(host.executed_plans().is_empty());

    host.latest_npm = Ok(Some("0.3.3".into()));
    assert!(install_dependencies(&host).await.unwrap());
    assert!(matches!(
        host.executed_plans().as_slice(),
        [CoreInstallPlan::DirectoryCore(Some(v))] if v == "0.3.3"
    ));
}

#[tokio::test]
async fn install_dependencies_pkg_directory_uses_managed_version_when_local_core_is_active() {
    let mut host = FakeHost::pkg_directory(Some("0.3.1"), true, true);
    host.state.local_active = true;
    host.state.managed_version = Some("0.3.2".into());
    host.latest_pkg = Ok(pkg_release("0.3.2", "c32", Some("d")));
    assert!(!install_dependencies(&host).await.unwrap());
    assert!(host.executed_plans().is_empty());
}
