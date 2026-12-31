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
