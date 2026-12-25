//! shim 脚本内容生成：`dsh` / `pnpm` 的 cmd、ps1、sh 包装脚本构建函数。
//! 各构建函数是纯函数（便于测试），落盘见 [`super::write`]。
//! shim 文本必须全英文：cmd/ps1 按系统代码页解析，中文注释会乱码成命令执行。

use std::path::{Path, PathBuf};
use super::escape_path_ps1;
use super::escape_path_sh;
use super::portable_path_cmd;
#[cfg(not(windows))]
use super::templates::SH_USER_DSH_PRECEDENCE;
#[cfg(not(windows))]
use super::templates::SH_USER_NODE_PRECEDENCE;
#[cfg(windows)]
use super::templates::ps1_tool_node_resolve;
use super::templates::{
    CMD_USER_DSH_PRECEDENCE, PS1_USER_DSH_PRECEDENCE, SH_NODE_RESOLVE, cmd_node_resolve,
    cmd_tool_node_resolve, cmd_user_node_precedence, ps1_node_resolve, ps1_pnpm_node_resolve,
};
/// shim 内烘焙的依赖路径：全部来自运行时解析（依赖映射表 + 清单 `entry`），
/// 因此 shim 不再假设 AppData 下的 `dependencies/<name>` 布局，也不依赖
/// `APP_DIR` 推导——依赖可以被映射到任意位置（含 `resources/*` 捆绑副本）。
#[derive(Debug, Clone)]
pub struct ShimPaths {
    /// node 可执行文件绝对路径
    pub node_bin: PathBuf,
    /// 选定工具链的 Node 可执行文件（工具 shim 使用；None 时回退 node_bin）
    pub tool_node: Option<PathBuf>,
    /// 选定工具 Node 是否就是随包 Electron（需要 ELECTRON_RUN_AS_NODE=1）
    pub tool_node_electron: bool,
    /// 解析后的 npm CLI 入口（npm-cli.js）
    pub npm_cli: Option<PathBuf>,
    /// 解析后的 pnpm CLI 入口（pnpm.cjs 或已验证的原生适配器）
    pub pnpm_cli: Option<PathBuf>,
    /// 选定的 pnpm 入口是否为原生可执行文件（直接执行，不经 Node）
    pub pnpm_native: bool,
    /// npm 解析时检查过的候选（错误信息用）
    pub npm_candidates: Vec<String>,
    /// pnpm 解析时检查过的候选（错误信息用）
    pub pnpm_candidates: Vec<String>,
    /// 各工具是否由 DSH 接管（检测到用户兼容工具时为 false）
    pub node_takeover: bool,
    pub npm_takeover: bool,
    pub pnpm_takeover: bool,
    /// dsh `bin.js` 绝对路径
    pub dsh_bin: PathBuf,
    /// pnpm `pnpm.cjs` 绝对路径
    pub pnpm_bin: PathBuf,
    /// 捆绑 MinGit 的 `cmd` 目录（系统 Git 缺 HTTPS helper 时注入 PATH）
    pub bundled_git_dir: Option<PathBuf>,
    /// 运行时是否认识 `--use-system-ca`（issue #1530）：由生成侧按 node 版本门槛定好，
    /// 构建函数只负责把它拼到各自 node 的 argv 上（issue #1731），不再经 NODE_OPTIONS
    /// 下传——环境变量会被 pnpm 派生的 lifecycle 子进程继承，那边的 node 可能不认识它。
    pub system_ca: bool,
    /// 本机版本兼容的原生 Node（优先于随包 Electron，issue #1739）；无则 None。
    pub user_node: Option<PathBuf>,
    /// node argv 是否挂隐藏控制台预载（Electron 是 GUI 镜像，issue #1739）。
    pub hide_console: bool,
}
impl ShimPaths {
    /// node 所在目录（注入 PATH 用）
    fn node_dir(&self) -> PathBuf {
        self.node_bin
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    fn git_dir(&self) -> PathBuf {
        self.bundled_git_dir.clone().unwrap_or_default()
    }

    pub fn tool_node_bin(&self) -> &Path {
        self.tool_node.as_deref().unwrap_or(&self.node_bin)
    }

    fn tool_node_dir(&self) -> PathBuf {
        self.tool_node_bin()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    fn tool_node_cmd(&self) -> String {
        portable_path_cmd(self.tool_node_bin())
    }

    fn tool_node_ps1(&self) -> String {
        escape_path_ps1(self.tool_node_bin())
    }

    fn tool_node_dir_cmd(&self) -> String {
        portable_path_cmd(&self.tool_node_dir())
    }

    fn tool_node_dir_ps1(&self) -> String {
        escape_path_ps1(&self.tool_node_dir())
    }

    fn npm_entry_for(&self, cli_file: &str) -> Option<PathBuf> {
        let base = self.npm_cli.as_ref()?;
        if cli_file == "npm-cli.js" {
            return Some(base.clone());
        }
        base.parent().map(|dir| dir.join(cli_file))
    }

    fn pnpm_cli_cmd(&self) -> String {
        self.pnpm_cli
            .as_deref()
            .map(portable_path_cmd)
            .unwrap_or_else(|| portable_path_cmd(&self.pnpm_bin))
    }

    fn pnpm_cli_ps1(&self) -> String {
        self.pnpm_cli
            .as_deref()
            .map(escape_path_ps1)
            .unwrap_or_else(|| escape_path_ps1(&self.pnpm_bin))
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn pnpm_cli_sh(&self) -> String {
        self.pnpm_cli
            .as_deref()
            .map(escape_path_sh)
            .unwrap_or_else(|| escape_path_sh(&self.pnpm_bin))
    }

    /// 系统信任库开关在 shim 里的内联形态：带前导空格，便于直接接在 `"%NODE%"` /
    /// `$node` / `"$NODE"` 之后；运行时不认识该开关时为空串（不认识会让 node 拒绝启动）。
    fn system_ca_flag(&self) -> &'static str {
        if self.system_ca { " --use-system-ca" } else { "" }
    }

    fn user_node_cmd(&self) -> Option<String> {
        self.user_node.as_deref().map(portable_path_cmd)
    }

    fn console_preload_cmd(&self) -> &'static str {
        if self.hide_console {
            r#" --require "%~dp0console-hide.cjs""#
        } else {
            ""
        }
    }

    fn console_preload_ps1(&self) -> &'static str {
        if self.hide_console {
            " --require (Join-Path $PSScriptRoot 'console-hide.cjs')"
        } else {
            ""
        }
    }
}
/// Windows `.cmd` 统一为 CRLF 行尾。
///
/// 批处理由 `cmd.exe` 按行解析，本文件被 `.gitattributes` 固定为 LF（`*.rs
/// text eol=lf`），Rust 多行字符串里的 LF 会原样落盘。LF-only 的 `.cmd` 在部分
/// Windows 环境下会让批处理 label/括号块的解析错位，命令以退出码 1 结束
/// （issue #581：`dsh plugin install` 因此全部失败）。所有 `.cmd` 内容在返回前
/// 转换，落盘即与手写的 Windows 批处理一致。
fn normalize_cmd_line_endings(content: String) -> String {
    content.replace("\r\n", "\n").replace('\n', "\r\n")
}
fn cmd_echo_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '%' => out.push_str("%%"),
            '&' | '|' | '<' | '>' | '^' => {
                out.push('^');
                out.push(ch);
            }
            '\r' | '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}
fn candidates_text(candidates: &[String]) -> String {
    if candidates.is_empty() {
        "(none)".to_string()
    } else {
        candidates.join("; ")
    }
}
fn sh_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
fn ps1_single_quote(text: &str) -> String {
    text.replace('\'', "''")
}

// ---------------------------------------------------------------------------
// dsh shim
// ---------------------------------------------------------------------------
/// Windows `dsh.cmd` 内容。`paths` 为解析后的依赖入口路径，`dsh_home` 为官方
/// `$DSH_HOME`（release 为 `~/.dsh`，生成时写死，与桌面端/官方一致）。
#[cfg_attr(debug_assertions, allow(dead_code))] // 仅 release 构建写入 dsh shim
pub fn build_cmd_shim(paths: &ShimPaths, dsh_home: &Path) -> String {
    let asar = crate::config::asar_ancestor(&paths.dsh_bin);
    normalize_cmd_line_endings(format!(
        r#"@echo off
rem DeepSeek Harness Desktop - dsh command shim (generated)
rem Do not edit: regenerated by the desktop app on install/startup.
setlocal
set "NODE_BIN={node_bin}"
set "NODE_DIR={node_dir}"
rem Use bundled MinGit only when system Git lacks its HTTPS transport helper.
rem Never export it as GIT_DIR: that variable names a repository, not a bin dir.
set "SYSTEM_GIT_WORKS="
for /f "delims=" %%g in ('git --exec-path 2^>nul') do if exist "%%g\git-remote-https.exe" set "SYSTEM_GIT_WORKS=1"
if not defined SYSTEM_GIT_WORKS if exist "{git_dir}\git.exe" set "PATH={git_dir};%PATH%"
rem Tools run with Electron's asar shim off (issue #1739); the CLI itself needs it
rem back to read the archived core, so this must precede user-dsh forwarding.
set "ELECTRON_NO_ASAR="
{user_dsh}
set "DSH_BIN={dsh_bin}"
set "DSH_HOME={dsh_home}"
set "DSH_TELEMETRY_DISABLED=1"
{node_resolve}
:launch
if not exist "{dsh_file}" goto :no_cli
"%NODE%"{native_bridge}{console_preload}{system_ca} --input-type=module "{carrier}" "%DSH_BIN%" %*
exit /b %ERRORLEVEL%

:no_cli
echo [dsh] Harness CLI not found. Please run DeepSeek Harness Desktop to install it first. 1>&2
exit /b 1

:no_node
echo [dsh] Node.js runtime not found. Please run DeepSeek Harness Desktop to install it first. 1>&2
exit /b 1
"#,
        node_bin = portable_path_cmd(&paths.node_bin),
        node_dir = portable_path_cmd(&paths.node_dir()),
        git_dir = portable_path_cmd(&paths.git_dir()),
        dsh_bin = portable_path_cmd(&paths.dsh_bin),
        dsh_file = portable_path_cmd(asar.unwrap_or(&paths.dsh_bin)),
        native_bridge = if asar.is_some() {
            r#" --require "%~dp0asar-native.cjs""#
        } else {
            ""
        },
        system_ca = paths.system_ca_flag(),
        dsh_home = portable_path_cmd(dsh_home),
        carrier = crate::service::profile::carrier_node_args(false)[1].to_string_lossy(),
        user_dsh = CMD_USER_DSH_PRECEDENCE,
        node_resolve = cmd_node_resolve(None),
        console_preload = paths.console_preload_cmd(),
    ))
}
/// Windows `dsh.ps1` 内容
#[cfg_attr(debug_assertions, allow(dead_code))] // 仅 release 构建写入 dsh shim
pub fn build_ps1_shim(paths: &ShimPaths, dsh_home: &Path) -> String {
    let asar = crate::config::asar_ancestor(&paths.dsh_bin);
    format!(
        r#"# DeepSeek Harness Desktop - dsh command shim (generated)
# Do not edit: regenerated by the desktop app on install/startup.
$ErrorActionPreference = "Stop"
$nodeBin = '{node_bin}'
$nodeDir = '{node_dir}'
$gitDir = '{git_dir}'
$dshBin = '{dsh_bin}'
# Use bundled MinGit only when system Git lacks its HTTPS transport helper.
$systemGitWorks = $false
try {{
    $gitExecPath = & git --exec-path 2> $null
    $systemGitWorks = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath (Join-Path $gitExecPath 'git-remote-https.exe'))
}} catch {{}}
if (-not $systemGitWorks -and $gitDir -and (Test-Path -LiteralPath (Join-Path $gitDir 'git.exe'))) {{
    $env:PATH = $gitDir + ';' + $env:PATH
}}
# Tools run with Electron's asar shim off (issue #1739); the CLI itself needs it back.
$env:ELECTRON_NO_ASAR = $null
{user_dsh}
$dshHome = '{dsh_home}'
$env:DSH_TELEMETRY_DISABLED = '1'
{node_resolve}
if (-not (Test-Path -LiteralPath '{dsh_file}')) {{
    Write-Error '[dsh] Harness CLI not found. Please run DeepSeek Harness Desktop to install it first.'
    exit 1
}}
$env:DSH_HOME = $dshHome
Invoke-DshNode{native_bridge}{console_preload}{system_ca} --input-type=module '{carrier}' $dshBin @args
exit $LASTEXITCODE
"#,
        node_bin = escape_path_ps1(&paths.node_bin),
        node_dir = escape_path_ps1(&paths.node_dir()),
        git_dir = escape_path_ps1(&paths.git_dir()),
        dsh_bin = escape_path_ps1(&paths.dsh_bin),
        dsh_file = escape_path_ps1(asar.unwrap_or(&paths.dsh_bin)),
        native_bridge = if asar.is_some() {
            " --require (Join-Path $PSScriptRoot 'asar-native.cjs')"
        } else {
            ""
        },
        system_ca = paths.system_ca_flag(),
        carrier = crate::service::profile::carrier_node_args(false)[1]
            .to_string_lossy()
            .replace('\'', "''"),
        user_dsh = PS1_USER_DSH_PRECEDENCE,
        node_resolve = ps1_node_resolve(None),
        console_preload = paths.console_preload_ps1(),
        dsh_home = escape_path_ps1(dsh_home),
    )
}
/// Unix `dsh` shell 脚本内容（POSIX sh）
#[cfg(not(windows))]
#[cfg_attr(debug_assertions, allow(dead_code))] // 仅 release 构建写入 dsh shim
pub fn build_sh_shim(paths: &ShimPaths, dsh_home: &Path) -> String {
    let asar = crate::config::asar_ancestor(&paths.dsh_bin);
    format!(
        r#"#!/bin/sh
# DeepSeek Harness Desktop - dsh command shim (generated)
# Do not edit: regenerated by the desktop app on install/startup.
NODE_BIN='{node_bin}'
NODE_DIR='{node_dir}'
DSH_BIN='{dsh_bin}'
{user_dsh}
export DSH_HOME='{dsh_home}'
export DSH_TELEMETRY_DISABLED=1
{node_resolve}
if [ ! -f '{dsh_file}' ]; then
  echo "[dsh] Harness CLI not found. Please run DeepSeek Harness Desktop to install it first." >&2
  exit 1
fi
exec "$NODE"{native_bridge}{system_ca} --input-type=module '{carrier}' "$DSH_BIN" "$@"
"#,
        node_bin = escape_path_sh(&paths.node_bin),
        node_dir = escape_path_sh(&paths.node_dir()),
        dsh_bin = escape_path_sh(&paths.dsh_bin),
        dsh_file = escape_path_sh(asar.unwrap_or(&paths.dsh_bin)),
        native_bridge = if asar.is_some() {
            r#" --require "$(dirname "$0")/asar-native.cjs""#
        } else {
            ""
        },
        system_ca = paths.system_ca_flag(),
        carrier = crate::service::profile::carrier_node_args(false)[1]
            .to_string_lossy()
            .replace('\'', "'\"'\"'"),
        user_dsh = SH_USER_DSH_PRECEDENCE,
        dsh_home = escape_path_sh(dsh_home),
        node_resolve = SH_NODE_RESOLVE,
    )
}

// ---------------------------------------------------------------------------
// pnpm shim（额外带"用户 pnpm 优先"逻辑，见各函数注释）
//
// `DSH_PREFER_BUNDLED_PNPM=1`（应用内部插件安装注入，见 service/plugin/install.rs）
// 时改为捆绑版优先：跳过用户 pnpm 直接运行捆绑 pnpm.cjs，仅当捆绑缺失时回退
// 用户 pnpm。默认（未设置）行为不变：用户 pnpm 优先。
// ---------------------------------------------------------------------------
/// Windows `pnpm.cmd` 内容：用显式交接的 Node + pnpm CLI 入口直接执行，
/// 不再搜索 PATH 或转发 `.cmd` 包装器；`DSH_PREFER_BUNDLED_PNPM=1` 时捆绑版优先。
///
/// 实现要点：
/// - 不用 `findstr` 匹配路径（`\` 会被当正则转义导致过滤失效）；
/// - 块内变量判断用 for 变量（`%%~xp`）而非 `%VAR%`（块解析时机陷阱）；
/// - 转发用户/选定 pnpm 时直接调用目标、**不得用 `call`**：批处理会把原始 `%*`
///   再展开一次，`call` 即多出一层解释，把调用方（execa 只按单层批处理转义）
///   已经转义好的 `^` 翻倍成 `^^`，`pnpm add "x@^0.21.1"` 因此整批失败
///   （issue #715）。Unix 侧用 `exec` 转发本就没有多余层，此处与之一致。
#[cfg_attr(all(not(windows), not(test)), allow(dead_code))] // 仅 Windows 的 shim 落盘与单测使用
pub fn build_pnpm_cmd_shim(paths: &ShimPaths) -> String {
    let pnpm_candidates = cmd_echo_text(&candidates_text(&paths.pnpm_candidates));
    // When the bundled package exists it is the local fallback; a resolved user
    // pnpm CLI entry (if any) is baked explicitly and never guessed from PATH.
    let resolved_cli = paths.pnpm_cli_cmd();
    let pnpm_native = if paths.pnpm_native { "1" } else { "0" };
    let node_resolve = if paths.tool_node.is_some() {
        cmd_tool_node_resolve(&paths.tool_node_cmd(), true, paths.tool_node_electron)
    } else {
        format!(
            "set \"NODE=\"\nset \"PNPM_NODE_FALLBACK=\"\nif defined DSH_NODE set \"NODE=%DSH_NODE%\"\nif not defined NODE goto :pnpm_node_ready\nif \"%NODE:~0,4%\"==\"\\\\?\\\" set \"NODE=%NODE:~4%\"\nif not exist \"%NODE%\" set \"NODE=\"\n:pnpm_node_ready\nif not defined NODE if exist \"{node_bin}\" set \"PNPM_NODE_FALLBACK=1\"\nif not defined NODE if exist \"{node_bin}\" set \"NODE={node_bin}\"\nif not defined NODE goto :no_node\nif \"%PNPM_NODE_FALLBACK%\"==\"1\" set \"ELECTRON_RUN_AS_NODE=1\"\nfor %%d in (\"%NODE%\") do set \"PATH=%%~dpd;%PATH%\"\n",
            node_bin = paths.tool_node_cmd(),
        )
    };
    normalize_cmd_line_endings(format!(
        r#"@echo off
rem DeepSeek Harness Desktop - pnpm command shim (generated)
rem Do not edit: regenerated by the desktop app on install/startup.
setlocal
set "NODE_BIN={node_bin}"
set "NODE_DIR={node_dir}"
set "PNPM_BIN={pnpm_bin}"
set "PNPM_CLI={pnpm_cli}"
set "PNPM_NATIVE={pnpm_native}"
rem Tools must not see Electron's asar shim (issue #1739): it reads any path
rem containing ".asar" as an archive, so a directory below one only yields ENOTDIR.
set "ELECTRON_NO_ASAR=1"
rem Runtime override: this file is read through the console code page, so a baked
rem path containing non-ASCII (e.g. user name) is corrupted on parse. The desktop
rem app passes the real path in DSH_PNPM_BIN, which arrives as UTF-16 and is safe.
if exist "%DSH_PNPM_BIN%" set "PNPM_BIN=%DSH_PNPM_BIN%"
rem Use bundled MinGit only when system Git lacks its HTTPS transport helper.
rem Never export it as GIT_DIR: that variable names a repository, not a bin dir.
set "SYSTEM_GIT_WORKS="
for /f "delims=" %%g in ('git --exec-path 2^>nul') do if exist "%%g\git-remote-https.exe" set "SYSTEM_GIT_WORKS=1"
if not defined SYSTEM_GIT_WORKS if exist "{git_dir}\git.exe" set "PATH={git_dir};%PATH%"
rem Explicit toolchain handoff wins; never search PATH or forward through .cmd.
if defined DSH_TOOLCHAIN_PNPM_CLI set "PNPM_CLI=%DSH_TOOLCHAIN_PNPM_CLI%"
if defined DSH_TOOLCHAIN_PNPM_CLI if exist "%DSH_TOOLCHAIN_PNPM_CLI%" if defined DSH_TOOLCHAIN_PNPM_NATIVE set "PNPM_NATIVE=1"
rem App-internal installs (DSH_PREFER_BUNDLED_PNPM=1) use the bundled pnpm,
rem falling back to the user's only when the bundled one is missing.
if "%DSH_PREFER_BUNDLED_PNPM%"=="1" if exist "%PNPM_BIN%" set "PNPM_CLI=%PNPM_BIN%"
if "%DSH_PREFER_BUNDLED_PNPM%"=="1" if exist "%PNPM_BIN%" set "PNPM_NATIVE=0"
if /I "%PNPM_CLI:~-3%"==".js" set "PNPM_NATIVE=0"
if /I "%PNPM_CLI:~-4%"==".cjs" set "PNPM_NATIVE=0"
if /I "%PNPM_CLI:~-4%"==".mjs" set "PNPM_NATIVE=0"
if "%PNPM_NATIVE%"=="1" goto :launch_native
{node_resolve}
:launch
if not exist "%PNPM_CLI%" goto :no_pnpm
if "%PNPM_NATIVE%"=="1" goto :launch_native
{node_resolve}
if not defined NODE goto :no_node
"%NODE%"{console_preload}{system_ca} "%PNPM_CLI%" %*
exit /b %ERRORLEVEL%

:launch_native
if not exist "%PNPM_CLI%" goto :no_pnpm
"%PNPM_CLI%" %*
exit /b %ERRORLEVEL%

:no_pnpm
echo [pnpm] pnpm entry not found: "%PNPM_CLI%" 1>&2
echo [pnpm] checked candidates: {pnpm_candidates} 1>&2
exit /b 1

:no_node
echo [pnpm] Node.js runtime not found. Please run DeepSeek Harness Desktop to install it first. 1>&2
echo [pnpm] resolved node: "%NODE%" 1>&2
exit /b 1
"#,
        node_bin = paths.tool_node_cmd(),
        node_dir = paths.tool_node_dir_cmd(),
        git_dir = portable_path_cmd(&paths.git_dir()),
        pnpm_bin = portable_path_cmd(&paths.pnpm_bin),
        pnpm_cli = resolved_cli,
        pnpm_native = pnpm_native,
        pnpm_candidates = pnpm_candidates,
        system_ca = paths.system_ca_flag(),
        node_resolve = node_resolve,
        console_preload = paths.console_preload_cmd(),
    ))
}
/// Windows `pnpm.ps1` 内容：与 cmd 版本一致，按显式路径直启 Node + pnpm 入口。
#[cfg_attr(all(not(windows), not(test)), allow(dead_code))] // 仅 Windows 的 shim 落盘与单测使用
pub fn build_pnpm_ps1_shim(paths: &ShimPaths) -> String {
    format!(
        r#"# DeepSeek Harness Desktop - pnpm command shim (generated)
# Do not edit: regenerated by the desktop app on install/startup.
$ErrorActionPreference = "Stop"
$nodeBin = '{node_bin}'
$nodeDir = '{node_dir}'
$gitDir = '{git_dir}'
$pnpmBin = '{pnpm_bin}'
$pnpmCli = '{pnpm_cli}'
$pnpmNative = {pnpm_native}
# Runtime override: the baked literal may be non-ASCII; the desktop app passes the
# real path in DSH_PNPM_BIN (see the cmd shim note).
if ($env:DSH_PNPM_BIN -and (Test-Path -LiteralPath $env:DSH_PNPM_BIN -PathType Leaf)) {{ $pnpmBin = $env:DSH_PNPM_BIN }}
# Use bundled MinGit only when system Git lacks its HTTPS transport helper.
$systemGitWorks = $false
try {{
    $gitExecPath = & git --exec-path 2> $null
    $systemGitWorks = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath (Join-Path $gitExecPath 'git-remote-https.exe'))
}} catch {{}}
if (-not $systemGitWorks -and $gitDir -and (Test-Path -LiteralPath (Join-Path $gitDir 'git.exe'))) {{
    $env:PATH = $gitDir + ';' + $env:PATH
}}
# Explicit toolchain handoff wins; never search PATH or forward through .cmd.
if ($env:DSH_TOOLCHAIN_PNPM_CLI -and (Test-Path -LiteralPath $env:DSH_TOOLCHAIN_PNPM_CLI -PathType Leaf)) {{ $pnpmCli = $env:DSH_TOOLCHAIN_PNPM_CLI }}
if ($env:DSH_TOOLCHAIN_PNPM_CLI -and (Test-Path -LiteralPath $env:DSH_TOOLCHAIN_PNPM_CLI -PathType Leaf) -and $env:DSH_TOOLCHAIN_PNPM_NATIVE) {{ $pnpmNative = $true }}
if ($env:DSH_PREFER_BUNDLED_PNPM -eq '1' -and (Test-Path -LiteralPath $pnpmBin -PathType Leaf)) {{ $pnpmCli = $pnpmBin }}
if ($env:DSH_PREFER_BUNDLED_PNPM -eq '1' -and (Test-Path -LiteralPath $pnpmBin -PathType Leaf)) {{ $pnpmNative = $false }}
if ($pnpmCli -match '\.(c|m)?js$') {{ $pnpmNative = $false }}

if ($pnpmNative) {{
    if (-not (Test-Path -LiteralPath $pnpmCli -PathType Leaf)) {{
        [Console]::Error.WriteLine("[pnpm] pnpm entry not found: $pnpmCli")
        exit 1
    }}
    & $pnpmCli @args
    exit $LASTEXITCODE
}}

{node_resolve}

if (-not (Test-Path -LiteralPath $pnpmCli -PathType Leaf)) {{
    [Console]::Error.WriteLine("[pnpm] pnpm entry not found: $pnpmCli")
    [Console]::Error.WriteLine("[pnpm] resolved node: $node")
    [Console]::Error.WriteLine('[pnpm] checked candidates: {pnpm_candidates}')
    exit 1
}}
if ($pnpmNative) {{
    & $pnpmCli @args
    exit $LASTEXITCODE
}}
{node_resolve}
Invoke-DshNode{console_preload}{system_ca} $pnpmCli @args
exit $LASTEXITCODE
"#,
        node_bin = escape_path_ps1(paths.tool_node_bin()),
        node_dir = paths.tool_node_dir_ps1(),
        git_dir = escape_path_ps1(&paths.git_dir()),
        pnpm_bin = escape_path_ps1(&paths.pnpm_bin),
        pnpm_cli = paths.pnpm_cli_ps1(),
        pnpm_native = if paths.pnpm_native { "$true" } else { "$false" },
        pnpm_candidates = ps1_single_quote(&candidates_text(&paths.pnpm_candidates)),
        system_ca = paths.system_ca_flag(),
        node_resolve = ps1_pnpm_node_resolve(
            &paths.tool_node_ps1(),
            paths.tool_node.is_some(),
            paths.tool_node_electron,
        ),
        console_preload = paths.console_preload_ps1(),
    )
}
/// Unix `pnpm` shell 脚本内容（POSIX sh）：按显式路径直启 Node + pnpm 入口。
#[allow(dead_code)]
pub fn build_pnpm_sh_shim(paths: &ShimPaths) -> String {
    let use_tool_node = paths.tool_node.is_some();
    let tool_node_baked = escape_path_sh(paths.tool_node_bin());
    let node_resolve = if use_tool_node {
        let electron_export = if paths.tool_node_electron {
            "\nexport ELECTRON_RUN_AS_NODE=1"
        } else {
            ""
        };
        format!(
            r#"NODE=""
if [ -n "$DSH_TOOLCHAIN_NODE" ] && [ -x "$DSH_TOOLCHAIN_NODE" ]; then
  NODE="$DSH_TOOLCHAIN_NODE"
fi
if [ -z "$NODE" ] && [ -x '{tool_node_baked}' ]; then
  NODE='{tool_node_baked}'
fi
if [ -z "$NODE" ]; then
  echo "Runtime not found. Please run DeepSeek Harness Desktop to install it first." >&2
  exit 1
fi
export PATH="$(dirname "$NODE"):$PATH"{electron_export}
"#,
            electron_export = electron_export,
        )
    } else {
        let node_bin_baked = escape_path_sh(paths.tool_node_bin());
        format!(
            r#"NODE=""
if [ -n "$DSH_NODE" ] && [ -x "$DSH_NODE" ]; then
  NODE="$DSH_NODE"
fi
if [ -z "$NODE" ] && [ -x '{node_bin_baked}' ]; then
  NODE='{node_bin_baked}'
  export ELECTRON_RUN_AS_NODE=1
  export PATH="$(dirname "$NODE"):$PATH"
fi
if [ -z "$NODE" ]; then
  echo "Runtime not found. Please run DeepSeek Harness Desktop to install it first." >&2
  exit 1
fi
"#
        )
    };
    format!(
        r#"#!/bin/sh
# DeepSeek Harness Desktop - pnpm command shim (generated)
# Do not edit: regenerated by the desktop app on install/startup.
NODE_BIN='{node_bin}'
NODE_DIR='{node_dir}'
PNPM_BIN='{pnpm_bin}'
PNPM_CLI='{pnpm_cli}'
PNPM_NATIVE={pnpm_native}
# Runtime override: the desktop app passes the real bundled pnpm path here.
if [ -n "$DSH_PNPM_BIN" ] && [ -f "$DSH_PNPM_BIN" ]; then PNPM_BIN="$DSH_PNPM_BIN"; fi
# Explicit toolchain handoff wins; never search PATH or forward through .cmd.
if [ -n "$DSH_TOOLCHAIN_PNPM_CLI" ] && [ -f "$DSH_TOOLCHAIN_PNPM_CLI" ]; then PNPM_CLI="$DSH_TOOLCHAIN_PNPM_CLI"; fi
if [ -n "$DSH_TOOLCHAIN_PNPM_CLI" ] && [ -f "$DSH_TOOLCHAIN_PNPM_CLI" ] && [ -n "$DSH_TOOLCHAIN_PNPM_NATIVE" ]; then PNPM_NATIVE=1; fi
if [ "$DSH_PREFER_BUNDLED_PNPM" = "1" ] && [ -f "$PNPM_BIN" ]; then PNPM_CLI="$PNPM_BIN"; fi
if [ "$DSH_PREFER_BUNDLED_PNPM" = "1" ] && [ -f "$PNPM_BIN" ]; then PNPM_NATIVE=0; fi
case "$PNPM_CLI" in *.js|*.cjs|*.mjs) PNPM_NATIVE=0 ;; esac

if [ "$PNPM_NATIVE" = "1" ]; then
  if [ ! -f "$PNPM_CLI" ]; then
    echo "[pnpm] pnpm entry not found: $PNPM_CLI" >&2
    exit 1
  fi
  exec "$PNPM_CLI" "$@"
fi

{node_resolve}

if [ ! -f "$PNPM_CLI" ]; then
  echo "[pnpm] pnpm entry not found: $PNPM_CLI" >&2
  echo "[pnpm] resolved node: $NODE" >&2
  printf '%s\n' {pnpm_candidates} >&2
  exit 1
fi
if [ "$PNPM_NATIVE" = "1" ]; then
  exec "$PNPM_CLI" "$@"
fi
{node_resolve}
exec "$NODE"{system_ca} "$PNPM_CLI" "$@"
"#,
        node_bin = escape_path_sh(paths.tool_node_bin()),
        node_dir = escape_path_sh(&paths.tool_node_dir()),
        pnpm_bin = escape_path_sh(&paths.pnpm_bin),
        pnpm_cli = paths.pnpm_cli_sh(),
        pnpm_native = if paths.pnpm_native { "1" } else { "0" },
        pnpm_candidates = sh_single_quote(&format!(
            "[pnpm] checked candidates: {}",
            candidates_text(&paths.pnpm_candidates)
        )),
        system_ca = paths.system_ca_flag(),
        node_resolve = node_resolve,
    )
}
// ---------------------------------------------------------------------------
// node 启动器（`node` / `node.cmd`）
//
// 没有独立 Node 运行时：dsh、pnpm 与包脚本仍会按名字解析 `node`。这里放一个
// 只做转发的启动器，把参数交给随包 Electron 的 Node 模式，与上游 desktop 的做法
// 一致（Windows 上是 node.cmd，不是 node.exe；Unix 上是 sh 脚本）。
// `--expose-internals` 是 Cordis loader 的要求：它用 Node 的内部 ESM loader，
// 而在 Electron 下原生 builtin accessor 找不到所需符号，必须显式开启。
//
// 解析顺序（issue #1486）：DSH_NODE → PATH 上用户自己的 node → 烘焙 Electron。
// 前两者之外的分支只在用户环境里走到，应用自己的子进程始终带 DSH_NODE，因此
// 用户终端/其它应用解析到的 `node` 仍是系统 node，不再被随包 Electron 顶替。
// ---------------------------------------------------------------------------
/// Windows `node.cmd` 内容。
#[cfg_attr(all(not(windows), not(test)), allow(dead_code))]
pub fn build_node_cmd_shim(paths: &ShimPaths) -> String {
    normalize_cmd_line_endings(format!(
        r#"@echo off
rem DeepSeek Harness Desktop - node launcher (generated)
rem Do not edit: regenerated by the desktop app on install/startup.
setlocal
set "NODE_BIN={node_bin}"
set "NODE_DIR={node_dir}"
{user_node}
if not exist "%NODE_BIN%" goto :no_node
set "NODE=%NODE_BIN%"
set "PATH=%NODE_DIR%;%PATH%"
:launch
rem The bundled Electron needs Node mode; without it, Electron starts its GUI.
set "ELECTRON_RUN_AS_NODE=1"
rem Tools must not see Electron's asar shim (issue #1739): it reads any path
rem containing ".asar" as an archive, so a directory below one only yields ENOTDIR.
set "ELECTRON_NO_ASAR=1"
"%NODE%"{console_preload} --expose-internals %*
exit /b %ERRORLEVEL%

:no_node
echo [node] Runtime not found: %NODE_BIN% 1>&2
exit /b 1
"#,
        node_bin = paths.tool_node_cmd(),
        node_dir = paths.tool_node_dir_cmd(),
        user_node = cmd_user_node_precedence(paths.user_node_cmd().as_deref()),
        console_preload = paths.console_preload_cmd(),
    ))
}
/// Unix `node` shell 脚本内容。
#[cfg(not(windows))]
pub fn build_node_sh_shim(paths: &ShimPaths) -> String {
    format!(
        r#"#!/bin/sh
# DeepSeek Harness Desktop - node launcher (generated)
# Do not edit: regenerated by the desktop app on install/startup.
# There is no standalone Node runtime: the bundled Electron in Node mode is the
# fallback. ELECTRON_RUN_AS_NODE is mandatory for it, otherwise Electron starts
# its GUI; a user-installed node on PATH runs with the caller arguments as-is.
NODE_BIN='{node_bin}'
{user_node}
export ELECTRON_RUN_AS_NODE=1
if [ -n "$NODE" ]; then
  exec "$NODE" --expose-internals "$@"
fi
exec "$NODE_BIN" --expose-internals "$@"
"#,
        node_bin = escape_path_sh(paths.tool_node_bin()),
        user_node = SH_USER_NODE_PRECEDENCE,
    )
}

// ---------------------------------------------------------------------------
// npx / npm shim（用 node 运行 npm 自带的 cli 入口）
//
// 这两个名字在应用自身 bin 目录里必须存在：插件安装器与 MCP 服务端常以
// `cmd /c npx -y <pkg>` 拉起，而用户 PATH 上的 npx 可能是 npm 官方安装器留
// 下的相对路径包装（`%~dp0` 自指），一旦 node 不在同一目录就会静默失败或
// 长时间卡住。cli 入口按「与所选 node 同目录的 npm 安装」→「应用捆绑 node 的
// 同级 npm」→「PATH 上的用户 npx」顺序解析，全部只依赖已烘焙的绝对路径。
// ---------------------------------------------------------------------------
fn build_npm_cli_cmd_shim(paths: &ShimPaths, shim_name: &str, cli_file: &str) -> String {
    let baked_cli = paths
        .npm_entry_for(cli_file)
        .as_deref()
        .map(portable_path_cmd)
        .unwrap_or_default();
    let cli_display = if baked_cli.is_empty() {
        format!("(no npm cli resolved for {cli_file})")
    } else {
        baked_cli.clone()
    };
    let npm_candidates = cmd_echo_text(&candidates_text(&paths.npm_candidates));
    let handoff = if cli_file == "npm-cli.js" {
        "if defined DSH_TOOLCHAIN_NPM_CLI set \"NPM_CLI=%DSH_TOOLCHAIN_NPM_CLI%\"".to_string()
    } else {
        format!(
            "if defined DSH_TOOLCHAIN_NPM_CLI for %%f in (\"%DSH_TOOLCHAIN_NPM_CLI%\") do set \"NPM_CLI=%%~dpf{cli_file}\""
        )
    };
    normalize_cmd_line_endings(format!(
        r#"@echo off
rem DeepSeek Harness Desktop - {shim_name} command shim (generated)
rem Do not edit: regenerated by the desktop app on install/startup.
setlocal
set "NODE_BIN={node_bin}"
set "NODE_DIR={node_dir}"
set "NPM_CLI={npm_cli}"
rem Use bundled MinGit only when system Git lacks its HTTPS transport helper.
rem Never export it as GIT_DIR: that variable names a repository, not a bin dir.
set "SYSTEM_GIT_WORKS="
for /f "delims=" %%g in ('git --exec-path 2^>nul') do if exist "%%g\git-remote-https.exe" set "SYSTEM_GIT_WORKS=1"
if not defined SYSTEM_GIT_WORKS if exist "{git_dir}\git.exe" set "PATH={git_dir};%PATH%"
rem Tools must not see Electron's asar shim (issue #1739): it reads any path
rem containing ".asar" as an archive, so a directory below one only yields ENOTDIR.
set "ELECTRON_NO_ASAR=1"
{node_resolve}
:launch
rem Resolve the npm CLI from the explicit toolchain handoff; never guess it by
rem searching PATH or reading a wrapper's text.
{handoff}
if not exist "%NPM_CLI%" goto :no_npm
if not defined NODE goto :no_node
"%NODE%"{console_preload}{system_ca} "%NPM_CLI%" %*
exit /b %ERRORLEVEL%

:no_npm
echo [{shim_name}] npm cli not found: "%NPM_CLI%" 1>&2
echo [{shim_name}] resolved node: "%NODE%" 1>&2
echo [{shim_name}] checked candidates: {npm_candidates} 1>&2
exit /b 1

:no_node
echo [{shim_name}] Node.js runtime not found. Please run DeepSeek Harness Desktop to install it first. 1>&2
echo [{shim_name}] resolved node: "%NODE%" 1>&2
exit /b 1
"#,
        node_bin = paths.tool_node_cmd(),
        node_dir = paths.tool_node_dir_cmd(),
        git_dir = portable_path_cmd(&paths.git_dir()),
        shim_name = shim_name,
        npm_cli = cli_display,
        handoff = handoff,
        npm_candidates = npm_candidates,
        system_ca = paths.system_ca_flag(),
        node_resolve = cmd_tool_node_resolve(
            &paths.tool_node_cmd(),
            paths.tool_node.is_some(),
            paths.tool_node_electron,
        ),
        console_preload = paths.console_preload_cmd(),
    ))
}
/// Windows `npx.cmd` 内容（见 npx/npm shim 段注释）。
#[cfg_attr(all(not(windows), not(test)), allow(dead_code))]
pub fn build_npx_cmd_shim(paths: &ShimPaths) -> String {
    build_npm_cli_cmd_shim(paths, "npx", "npx-cli.js")
}
/// Windows `npm.cmd` 内容（见 npx/npm shim 段注释）。
#[cfg_attr(all(not(windows), not(test)), allow(dead_code))]
pub fn build_npm_cmd_shim(paths: &ShimPaths) -> String {
    build_npm_cli_cmd_shim(paths, "npm", "npm-cli.js")
}
#[cfg(windows)]
fn build_npm_cli_ps1_shim(paths: &ShimPaths, shim_name: &str, cli_file: &str) -> String {
    let baked_cli = paths
        .npm_entry_for(cli_file)
        .as_deref()
        .map(escape_path_ps1)
        .unwrap_or_default();
    let cli_display = if baked_cli.is_empty() {
        format!("(no npm cli resolved for {cli_file})")
    } else {
        baked_cli.clone()
    };
    let handoff = if cli_file == "npm-cli.js" {
        "if ($env:DSH_TOOLCHAIN_NPM_CLI -and (Test-Path -LiteralPath $env:DSH_TOOLCHAIN_NPM_CLI -PathType Leaf)) { $npmCli = $env:DSH_TOOLCHAIN_NPM_CLI }".to_string()
    } else {
        format!(
            "if ($env:DSH_TOOLCHAIN_NPM_CLI -and (Test-Path -LiteralPath $env:DSH_TOOLCHAIN_NPM_CLI -PathType Leaf)) {{ $npmCli = Join-Path (Split-Path -Parent $env:DSH_TOOLCHAIN_NPM_CLI) '{cli_file}' }}"
        )
    };
    format!(
        r#"# DeepSeek Harness Desktop - {shim_name} command shim (generated)
# Do not edit: regenerated by the desktop app on install/startup.
$ErrorActionPreference = "Stop"
$nodeBin = '{node_bin}'
$nodeDir = '{node_dir}'
$gitDir = '{git_dir}'
$npmCli = '{npm_cli}'
# Use bundled MinGit only when system Git lacks its HTTPS transport helper.
$systemGitWorks = $false
try {{
    $gitExecPath = & git --exec-path 2> $null
    $systemGitWorks = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath (Join-Path $gitExecPath 'git-remote-https.exe'))
}} catch {{}}
if (-not $systemGitWorks -and $gitDir -and (Test-Path -LiteralPath (Join-Path $gitDir 'git.exe'))) {{
    $env:PATH = $gitDir + ';' + $env:PATH
}}
# Resolve the npm CLI from the explicit toolchain handoff; never guess it via
# PATH or a .cmd wrapper's text.
{handoff}
{node_resolve}
if (-not (Test-Path -LiteralPath $npmCli -PathType Leaf)) {{
    [Console]::Error.WriteLine("[{shim_name}] npm cli not found: $npmCli")
    [Console]::Error.WriteLine("[{shim_name}] resolved node: $node")
    [Console]::Error.WriteLine('[{shim_name}] checked candidates: {npm_candidates}')
    exit 1
}}
Invoke-DshNode{console_preload}{system_ca} $npmCli @args
exit $LASTEXITCODE
"#,
        node_bin = escape_path_ps1(paths.tool_node_bin()),
        node_dir = paths.tool_node_dir_ps1(),
        git_dir = escape_path_ps1(&paths.git_dir()),
        shim_name = shim_name,
        npm_cli = cli_display,
        handoff = handoff,
        npm_candidates = ps1_single_quote(&candidates_text(&paths.npm_candidates)),
        system_ca = paths.system_ca_flag(),
        node_resolve = ps1_tool_node_resolve(
            &paths.tool_node_ps1(),
            paths.tool_node.is_some(),
            paths.tool_node_electron,
        ),
        console_preload = paths.console_preload_ps1(),
    )
}
/// Windows `npx.ps1` 内容（见 npx/npm shim 段注释）。
#[cfg(windows)]
pub fn build_npx_ps1_shim(paths: &ShimPaths) -> String {
    build_npm_cli_ps1_shim(paths, "npx", "npx-cli.js")
}
/// Windows `npm.ps1` 内容（见 npx/npm shim 段注释）。
#[cfg(windows)]
pub fn build_npm_ps1_shim(paths: &ShimPaths) -> String {
    build_npm_cli_ps1_shim(paths, "npm", "npm-cli.js")
}
/// Windows：Electron 运行时的隐藏控制台预载脚本内容。
///
/// 随包 Electron 是 GUI 子系统镜像、进程没有控制台；pnpm 的 shell: true 与 .cmd
/// 垫片会让 Windows 为每个 console 子进程新建一个可见控制台（issue #1739）。预载
/// 在 Electron 进程里 AllocConsole + SW_HIDE，后代逐级继承这一条隐藏控制台；本机
/// Node 自带控制台，直接空转。koffi 解析失败时同样空转——预载绝不能拖垮 CLI。
#[cfg(windows)]
pub fn build_console_preload(paths: &ShimPaths) -> String {
    let baked = serde_json::to_string(&console_preload_candidates(paths))
        .unwrap_or_else(|_| "[]".to_string());
    let mut script = String::from("// DeepSeek Harness Desktop - hidden console preload (generated)\n// Do not edit: regenerated by the desktop app on install/startup.\n'use strict'\n");
    script.push_str("const candidates = ");
    script.push_str(&baked);
    script.push('\n');
    script.push_str(CONSOLE_PRELOAD_BODY);
    script
}
#[cfg(windows)]
const CONSOLE_PRELOAD_BODY: &str = r#"
function loadKoffi() {
  const { createRequire } = require('node:module')
  for (const candidate of candidates) {
    try {
      const koffi = createRequire(candidate)('koffi')
      if (koffi) return koffi
    } catch {
      continue
    }
  }
  return undefined
}

function hideConsole() {
  if (process.platform !== 'win32') return
  if (process.versions.electron === undefined) return
  const koffi = loadKoffi()
  if (!koffi) return
  try {
    const kernel32 = koffi.load('kernel32.dll')
    const getConsoleWindow = kernel32.func('GetConsoleWindow', 'void*', [])
    if (getConsoleWindow()) return
    const allocConsole = kernel32.func('AllocConsole', 'bool', [])
    if (!allocConsole()) return
    const window = getConsoleWindow()
    if (!window) return
    const user32 = koffi.load('user32.dll')
    const showWindow = user32.func('ShowWindow', 'bool', ['void*', 'int'])
    showWindow(window, 0)
  } catch {
    return
  }
}

hideConsole()
"#;
/// 预载脚本可用的 koffi 解析入口：载荷里的 FFI 包 + dsh 入口本身。
#[cfg(windows)]
fn console_preload_candidates(paths: &ShimPaths) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(root) = core_root(&paths.dsh_bin) {
        for relative in [
            "node_modules/@deepseek-ai/dsh-win32-process/lib/index.js",
            "node_modules/koffi/index.js",
        ] {
            candidates.push(root.join(relative).to_string_lossy().into_owned());
        }
    }
    candidates.push(paths.dsh_bin.to_string_lossy().into_owned());
    candidates
}
/// 核心根：asar 归档本身，或目录核心里 `node_modules` 的父目录。
#[cfg(windows)]
fn core_root(dsh_bin: &Path) -> Option<PathBuf> {
    if let Some(archive) = crate::config::asar_ancestor(dsh_bin) {
        return Some(archive.to_path_buf());
    }
    dsh_bin
        .ancestors()
        .find(|candidate| candidate.file_name().is_some_and(|name| name == "node_modules"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests;
