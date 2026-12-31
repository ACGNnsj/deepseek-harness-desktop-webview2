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
