# DeepSeek Harness Desktop

Desktop shell and runtime host for installing, updating, and operating DeepSeek Harness on Windows, macOS, and Linux.

## Language

### Core Provisioning

**Harness Core**:
The managed or local DeepSeek Harness runtime package executed by the desktop application.
_Avoid_: dsh, runtime core

**Auxiliary Dependency**:
A supporting runtime required alongside **Harness Core**, specifically npm, pnpm, and (on Windows) Git.
_Avoid_: helper deps, env deps

**Delivery Mode**:
The distribution format through which a **Harness Core** is fetched and stored: `CoreAsar` (packaged archive), `PkgDirectory` (verified directory payload with provenance), or `NpmDirectory` (npm-installed directory).
_Avoid_: core format, install branch

**Record Healing**:
Reconciling stale local store metadata with an already-intact **Harness Core** on disk without re-downloading files.
_Avoid_: auto-repair, silent fix

**Directory Repair**:
Replacing a legacy npm-managed directory slot that lacks pkg provenance with a verified `PkgDirectory` payload.
_Avoid_: pkg heal, legacy upgrade

**Core Provisioning**:
The orchestration that assesses local readiness, checks for updates or **Directory Repair**, performs **Record Healing**, and executes installation of **Harness Core** and **Auxiliary Dependency** runtimes.
_Avoid_: dependency installer, lifecycle helper

**Toolchain Resolution**:
The pure-logic runtime selection pipeline (`service::toolchain::resolve`) that separates user/override binary detection (`detect`) from mode-aware priority resolution (`resolve_with_probe`) across Node, npm, and pnpm without shell side effects.
_Avoid_: node finder, binary resolver

**Staged Install**:
The slot-locked, atomic archive extraction and publish pipeline (`service::download::core::staging`) that extracts into a unique sibling staging directory, swaps the destination via retryable rename with an `.install-backup` fallback, and auto-recovers interrupted commits without network access.
_Avoid_: temp extract swap, download unpacker

### Remote Gateway

**Remote Gateway**:
The local HTTP and WebSocket reverse proxy that enforces source admission, session authentication, and credential injection between remote or local clients and an upstream **Harness Core**.
_Avoid_: proxy service, gateway context

**Gateway Entry**:
A single listening endpoint managed by **Remote Gateway** (`inbound`, `tunnel`, or `outbound`) bound to a local port and targeting one upstream origin.
_Avoid_: listener record, proxy slot

**Minted Cookie**:
An upstream **Harness Core** session cookie obtained on demand via a token provider and cached per **Gateway Entry** authority so authenticated remote requests can be forwarded seamlessly.
_Avoid_: cached token, upstream auth header

**Device Session**:
A signed credential valid for 90 days by default, issued by **Remote Gateway** to an already-authenticated client for re-establishing browser or mobile sessions without re-entering a pairing code.
_Avoid_: mobile token, auth ticket

### Remote Machine

**Remote Machine**:
A managed remote host accessed over SSH (or another configured transport) that runs an upstream **Harness Core** instance and is controlled through a single lifecycle state machine.
_Avoid_: ssh target, machine slot

**Machine Profile**:
The connection and launch configuration for a **Remote Machine** (host, credentials, remote port, profile name, and optional custom start command), either manually saved or discovered from `~/.ssh/config`.
_Avoid_: ssh config entry, machine row

**Machine Generation**:
A monotonically increasing counter per **Remote Machine** incremented on disconnect or teardown so stale in-flight connect, install, restart, and reconnect callbacks cannot overwrite newer state or open orphaned tunnels.
_Avoid_: attempt epoch, cancel token

**Outbound Tunnel**:
The local loopback stream and **Remote Gateway** outbound entry pairing a **Remote Machine**'s remote **Harness Core** port to a local URL for desktop windows.
_Avoid_: forward leg, ssh proxy

### Setting Transaction

**Setting Transaction**:
A two-phase commit boundary that stages only the **Staged Diff** of a desktop setting mutation, applies paired external resources (such as CLI shims and user PATH entries), rolls back the setting diff before restoring resources on failure, and emits `setting_updated` only after both phases succeed.
_Avoid_: staged save dance, manual rollback block

**Staged Diff**:
The minimal field-level delta between a transaction's initial setting snapshot and its attempted target state, applied or restored against the latest store value so concurrent writes to unrelated settings are never overwritten.
_Avoid_: partial snapshot, patch blob

**CLI Sync Scope**:
The zero-sized lock proof passed into `cli::with_cli_sync` closures whose methods serialize **Setting Transaction** commits, shim/PATH synchronization, and full CLI revocation under `CLI_SYNC_LOCK` without exposing unlocked or re-entrant `*_locked` helpers.
_Avoid_: sync lock guard, locked helper

**Bundled Manifest**:
The embedded `manifest.jsonc` compatibility specification (`config::manifest`) that defines supported **Harness Core** version ranges, builtin plugin version matrices, and toolchain constraints.
_Avoid_: manifest json, plugin matrix config

### Desktop Cleanup

**Desktop Cleanup**:
The desktop-layer orchestration (`desktop::cleanup`) that pairs inactive **Harness Core** slot reclamation with idle WebView browser-guest cache removal behind a two-method `preview()` / `execute()` interface.
_Avoid_: core cleanup command, guest purge helper

**Cleanup Scope Guard**:
The pre-deletion count check in **Desktop Cleanup** that acquires the core-transition lock, re-scans inactive core slots and idle guest directories, and aborts with `CLEANUP_SCOPE_CHANGED` before deleting anything if the candidate counts drift from the user-confirmed preview.
_Avoid_: scope check, count assert

### Wire Contract

**Wire Contract**:
The shared cross-package protocol module (`packages/builtin-plugin-config/src/wire.ts`, imported as `dsh-tauri-config/wire` in desktop plugins and `@dsh/wire` in `apps/native`) that serves as the single source of truth for signed session/device ticket formats, **Notification Tag** patterns, notification bridge event names, and 31-bit notification ID hashing.
_Avoid_: shared protocol helper, cross-app constants

**Notification Tag**:
The structured identifier (`dsh-notification[-pending]-<sessionId>-<sequence>`) formatted and parsed through **Wire Contract** to correlate desktop and mobile notifications with their owning session, kind, and click/dismiss callbacks.
_Avoid_: toast tag, notify key

### Remote Host Bridge

**Remote Host Bridge**:
The desktop-layer orchestration module (`desktop::remote`) that fronts whitelisted loopback RPC forwarding to the local remote plugin, ticket-gated remote/local Harness navigation, and profile-isolated remote window lifecycle management behind thin `bridge/remote.rs` IPC commands.
_Avoid_: remote ipc handler, remote proxy bridge

**Remote Shell Capability**:
A dynamically registered Tauri capability scoped to a single webview and exact loopback tunnel origin (`http://127.0.0.1:<port>/*`) that replaces `allow-shell-commands` and local directory reveal permissions with `allow-remote-shell-commands`, and restores exact-origin local shell permissions when navigating back to the local **Harness Core**.
_Avoid_: dynamic cap json, remote permission patch

### Clipboard & Drop Host

**Protected Clipboard**:
The host clipboard state (`desktop::clipboard::ClipboardState`) that tracks recently written sensitive credentials (such as local login links) and hides them from subsequent `read_clipboard_text` calls while keeping X11 writes alive on a persistent Linux owner thread (`x11_owner`).
_Avoid_: secret clipboard cache, login link buffer

**Drop Grant**:
A short-lived, webview-scoped, single-use read authorization (`desktop::drop::DropGrantStore`) issued on `DragDropEvent::Drop` that binds each canonicalized file path to its platform file identity (Unix `(dev, ino)` or Windows `(VolumeSerialNumber, 128-bit FileId)`) and verifies that identity on the opened handle before returning bytes.
_Avoid_: drop whitelist, drag token

### Harness Boot State Machine

**Boot Token**:
A monotonically incremented generation counter (`runtime.bootToken` in `store/modules/harness`) checked at every asynchronous startup boundary so cancelled or superseded boot/launch sequences never overwrite newer UI state or mount stale webviews.
_Avoid_: startup id, launch counter

**Readiness Commit**:
The final atomic transition (`commitReadiness` in `store/modules/harness/boot-commit.ts`) after readiness polling succeeds that re-verifies backend process ownership, adopts the final `service_url`, clears startup diagnostics, resets recovery/reload gates, and invalidates cached runtime queries.
_Avoid_: ready finalizer, boot finish helper

### Plugin Lifecycle & Update

**Plugin Writer Lock**:
The cross-process file lock (`<profile>/package.json.lock` managed by `service::plugin::process::writer_lock`) that serializes profile manifest writes, detects exited owner PIDs, and atomically takes over orphaned locks before running `dsh plugin` subprocesses.
_Avoid_: package lock file, plugin mutex file

**Plugin Snapshot**:
An atomic, self-contained `.tgz` backup (`$DSH_HOME/.plugin-backups/<id>.tgz` managed by `service::plugin::snapshot`) embedding a verified `manifest.json` (`entryCount` / `archiveSize` / `spec`) and real package tree so third-party plugins can be staged, integrity-checked, and rolled back safely across upgrades or recovery.
_Avoid_: plugin backup zip, tgz cache

### Shell Builder & Harness Window

**Shell Chrome**:
The window-construction appearance layer (`desktop::builder::appearance`) that configures per-platform transparency, DWM/macOS vibrancy materials, custom window frames, traffic-light geometry, and Windows EXE icon handles uniformly across main and secondary shell windows.
_Avoid_: window styling helper, chrome config

**Harness Restart Operation**:
The tracked multi-phase state machine (`desktop::window::harness::restart`, transitioning through `Leaving` -> `Stopping` -> `Loading`) that coordinates shell navigation back to the bootstrap origin, serialized **Harness Core** shutdown, and target document re-attachment without racing concurrent restart calls.
_Avoid_: restart slot, reload tracker

### Workflow Supervision & Windows Spawn

**Harness Supervisor**:
The workflow launch supervision module (`service::workflow::launch::supervise`) that coordinates pre-spawn environment preparation (`prepare`), Unix process-group/log-relay spawning (`unix_spawn`), readiness probing, fatal-report capture, and orderly process-tree teardown across restarts.
_Avoid_: launch watcher, child monitor

**Process Job**:
The Windows Job Object wrapper (`service::workflow::win_spawn::ProcessJob`) configured with `KILL_ON_JOB_CLOSE` that binds spawned hidden-console **Harness Core** processes and short-lived probes so parent exit or job drop atomically reaps the entire descendant tree.
_Avoid_: win32 job handle, console job
