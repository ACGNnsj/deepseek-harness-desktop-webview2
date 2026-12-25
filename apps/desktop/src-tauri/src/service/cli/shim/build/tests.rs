use super::*;

#[cfg(test)]
pub(super) mod tests {
    use super::super::super::test_util::{
        sample_app_dir, sample_dsh_home, sample_shim_paths, shim_paths_for, temp_dir,
    };
    use super::super::*;
    use std::path::PathBuf;

    fn sample_local_node() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\nodejs\node.exe")
        } else {
            PathBuf::from("/usr/local/bin/node")
        }
    }


    #[test]
    fn dsh_shim_keeps_the_bundled_electron_runtime() {
        let mut paths = sample_shim_paths();
        let local = sample_local_node();
        paths.user_node = Some(local.clone());
        let content = build_cmd_shim(&paths, &sample_dsh_home());
        assert!(!content.contains(&portable_path_cmd(&local)), "{content}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_shims_hide_the_electron_console() {
        // nosemgrep
        let dir = temp_dir("console-preload");
        let bin_dir = dir.join("bin");
        let paths = shim_paths_for(&dir.join("app"));
        super::super::super::write::write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        let preload =
            std::fs::read_to_string(bin_dir.join(super::super::super::CONSOLE_PRELOAD_NAME)).unwrap();
        assert!(preload.starts_with("// DeepSeek Harness Desktop - hidden console preload"), "{preload}");
        assert!(preload.contains("process.versions.electron === undefined"), "{preload}");
        assert!(preload.contains("AllocConsole"), "{preload}");
        assert!(preload.contains("ShowWindow"), "{preload}");
        assert!(preload.contains("koffi"), "{preload}");

        for name in [
            super::super::super::NODE_SHIM_CMD_NAME,
            super::super::super::PNPM_SHIM_CMD_NAME,
        ] {
            let content = std::fs::read_to_string(bin_dir.join(name)).unwrap();
            assert!(content.contains(r#"--require "%~dp0console-hide.cjs""#), "{name}: {content}");
        }
    }
    #[test]
    fn dsh_shims_omit_native_bridge_for_directory_core() {
        let paths = sample_shim_paths();
        for content in [
            build_cmd_shim(&paths, &sample_dsh_home()),
            build_ps1_shim(&paths, &sample_dsh_home()),
            #[cfg(not(windows))]
            build_sh_shim(&paths, &sample_dsh_home()),
        ] {
            assert!(!content.contains("--require"), "{content}");
            assert!(!content.contains("asar-native.cjs"), "{content}");
            assert!(content.contains("--input-type=module"), "{content}");
        }
    }

    #[test]
    fn dsh_shims_require_native_bridge_for_asar_core() {
        let mut paths = sample_shim_paths();
        paths.dsh_bin = sample_app_dir().join("core.asar/lib/bin.js");
        for (content, launch) in [
            (
                build_cmd_shim(&paths, &sample_dsh_home()),
                r#""%NODE%" --require "%~dp0asar-native.cjs" --input-type=module"#,
            ),
            (
                build_ps1_shim(&paths, &sample_dsh_home()),
                "Invoke-DshNode --require (Join-Path $PSScriptRoot 'asar-native.cjs') --input-type=module",
            ),
            #[cfg(not(windows))]
            (
                build_sh_shim(&paths, &sample_dsh_home()),
                r#"exec "$NODE" --require "$(dirname "$0")/asar-native.cjs" --input-type=module"#,
            ),
        ] {
            assert!(content.contains(launch), "{content}");
        }
    }

    /// 工具进程按普通 Node 语义处理文件：命令垫片给整棵工具树关掉 asar 垫片
    /// （issue #1739），否则含 .asar 的路径下建目录只剩 ENOTDIR。
    #[test]
    fn tool_shims_disable_the_electron_asar_shim() {
        let paths = sample_shim_paths();
        for content in [
            build_node_cmd_shim(&paths),
            build_pnpm_cmd_shim(&paths),
            build_npm_cmd_shim(&paths),
            build_npx_cmd_shim(&paths),
        ] {
            assert!(content.contains(r#"set "ELECTRON_NO_ASAR=1""#), "{content}");
        }
    }

    /// 工具树带着 ELECTRON_NO_ASAR（issue #1739），CLI 自己要读归档核心，
    /// 启动前必须把这个开关清掉，否则归档里的路径全部 ENOTDIR。
    #[test]
    fn dsh_shims_restore_asar_support_for_the_cli() {
        let paths = sample_shim_paths();
        let cmd = build_cmd_shim(&paths, &sample_dsh_home());
        assert!(cmd.contains(r#"set "ELECTRON_NO_ASAR=""#), "{cmd}");
        let ps1 = build_ps1_shim(&paths, &sample_dsh_home());
        assert!(ps1.contains("$env:ELECTRON_NO_ASAR = $null"), "{ps1}");
    }

    #[cfg(windows)]
    #[test]
    fn cmd_shim_contains_baked_paths() {
        let paths = sample_shim_paths();
        let content = build_cmd_shim(&paths, &sample_dsh_home());
        assert!(content.contains(r"C:\Users\test\AppData\Roaming"));
        // 解析后的依赖入口直接烘焙进 shim（不再有 APP_DIR 相对拼接）
        assert!(content.contains(&paths.dsh_bin.to_string_lossy().to_string()));
        assert!(content.contains(&paths.node_bin.to_string_lossy().to_string()));
        assert!(content.contains(r"C:\Users\test\.dsh"));
        assert!(!content.contains("data/dsh"));
        assert!(content.contains("%*"));
    }

    #[test]
    fn cmd_shim_escapes_percent() {
        let dir = PathBuf::from(r"C:\Users\100%test\AppData\Roaming\dsh-tauri");
        let content = build_cmd_shim(&shim_paths_for(&dir), &sample_dsh_home());
        assert!(content.contains("100%%test"));
        assert!(!content.contains(r#"set "APP_DIR=C:\Users\100%test""#));
    }

    #[cfg(windows)]
    #[test]
    fn node_cmd_shim_strips_verbatim_prefix() {
        let mut paths = sample_shim_paths();
        paths.node_bin =
            PathBuf::from(r"\\?\G:\Deepseek Harness Desktop\runtime\win32-x64\DSH Tauri.exe");
        let content = build_node_cmd_shim(&paths);
        assert!(content.contains(
            r#"set "NODE_BIN=G:\Deepseek Harness Desktop\runtime\win32-x64\DSH Tauri.exe""#
        ));
        assert!(!content.contains(r#"set "NODE_BIN=\\?\"#));
    }

    /// 真实执行生成的 `node.cmd`：解析顺序为 DSH_NODE → PATH 上用户自己的
    /// node（排除自身 shim 目录）→ 烘焙 Electron。
    /// issue #1486：没有 DSH_NODE 的终端/其它应用必须落回系统 node，而不是被
    /// 随包 Electron 接管；转发用户 node 时不得追加 `--expose-internals`，也不得
    /// 让 `ELECTRON_RUN_AS_NODE` 泄漏给它拉起的 Electron 应用。
    #[cfg(windows)]
    #[tokio::test]
    async fn node_cmd_shim_resolves_runtime_in_real_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let selected = root.join("selected node.cmd");
        let unicode = root.join("运行时");
        std::fs::create_dir(&unicode).unwrap();
        let unicode_node = unicode.join("node.cmd");
        let baked = root.join("baked node.cmd");
        let path_dir = root.join("path");
        std::fs::create_dir(&path_dir).unwrap();
        let path_node = path_dir.join("node.cmd");
        for (node, marker) in [
            (&selected, "SELECTED"),
            (&unicode_node, "UNICODE"),
            (&baked, "BAKED"),
        ] {
            std::fs::write(
                node,
                format!("@echo off\r\necho {marker} %ELECTRON_RUN_AS_NODE% %*\r\nexit /b 37\r\n"),
            )
            .unwrap();
        }
        std::fs::write(
            &path_node,
            "@echo off\r\necho USER_NODE [%ELECTRON_RUN_AS_NODE%] %*\r\nexit /b 37\r\n",
        )
        .unwrap();
        let missing = root.join("missing.exe");
        let verbatim = std::fs::canonicalize(&unicode_node).unwrap();
        let shim = root.join("node.cmd");
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        // 自身 shim 目录（root）始终排在 PATH 首位：解析必须先跳过它再取用户 node。
        for (override_node, baked_node, with_user_node, expected) in [
            (
                Some(selected.as_path()),
                baked.as_path(),
                true,
                "SELECTED 1 --expose-internals probe-1452 \"two words\"",
            ),
            (
                Some(selected.as_path()),
                missing.as_path(),
                true,
                "SELECTED 1 --expose-internals probe-1452 \"two words\"",
            ),
            (
                Some(verbatim.as_path()),
                missing.as_path(),
                true,
                "UNICODE 1 --expose-internals probe-1452 \"two words\"",
            ),
            (
                None,
                baked.as_path(),
                false,
                "BAKED 1 --expose-internals probe-1452 \"two words\"",
            ),
            (
                Some(missing.as_path()),
                baked.as_path(),
                false,
                "BAKED 1 --expose-internals probe-1452 \"two words\"",
            ),
            (
                None,
                baked.as_path(),
                true,
                "USER_NODE [] probe-1452 \"two words\"",
            ),
            (
                None,
                missing.as_path(),
                true,
                "USER_NODE [] probe-1452 \"two words\"",
            ),
            (None, missing.as_path(), false, ""),
            (Some(missing.as_path()), missing.as_path(), false, ""),
        ] {
            let mut paths = shim_paths_for(&root);
            paths.node_bin = baked_node.to_path_buf();
            std::fs::write(&shim, build_node_cmd_shim(&paths)).unwrap();
            let path = if with_user_node {
                std::env::join_paths([&root, &path_dir, &system32]).unwrap()
            } else {
                std::env::join_paths([&root, &system32]).unwrap()
            };
            let mut command = tokio::process::Command::new(system32.join("cmd.exe"));
            command
                .args(["/d", "/c"])
                .arg(&shim)
                .args(["probe-1452", "two words"])
                .env("PATH", path)
                .env_remove("DSH_NODE")
                .env_remove("ELECTRON_RUN_AS_NODE")
                .kill_on_drop(true);
            if let Some(node) = override_node {
                command.env("DSH_NODE", node);
            }
            let output = tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
                .await
                .expect("node.cmd must terminate")
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if expected.is_empty() {
                assert_eq!(output.status.code(), Some(1), "{stdout} {stderr}");
                assert!(stderr.contains("[node] Runtime not found"), "{stderr}");
            } else {
                assert_eq!(
                    output.status.code(),
                    Some(37),
                    "{expected}: {stdout} {stderr}"
                );
                assert_eq!(stdout.trim(), expected, "{stdout} {stderr}");
            }
        }
    }

    #[test]
    fn cmd_shims_use_crlf_line_endings() {
        for (name, content) in [
            (
                "dsh.cmd",
                build_cmd_shim(&sample_shim_paths(), &sample_dsh_home()),
            ),
            ("node.cmd", build_node_cmd_shim(&sample_shim_paths())),
            ("pnpm.cmd", build_pnpm_cmd_shim(&sample_shim_paths())),
            ("npx.cmd", build_npx_cmd_shim(&sample_shim_paths())),
            ("npm.cmd", build_npm_cmd_shim(&sample_shim_paths())),
        ] {
            assert!(content.contains("@echo off"), "{name}: missing header");
            let bytes = content.as_bytes();
            for (index, byte) in bytes.iter().enumerate() {
                if *byte == b'\n' {
                    assert!(
                        index > 0 && bytes[index - 1] == b'\r',
                        "{name}: unpaired LF at byte {index}"
                    );
                }
                if *byte == b'\r' {
                    assert_eq!(
                        bytes.get(index + 1),
                        Some(&b'\n'),
                        "{name}: unpaired CR at byte {index}"
                    );
                }
            }
        }
    }

    #[test]
    fn normalize_cmd_line_endings_converts_lone_lf_and_is_idempotent() {
        assert_eq!(normalize_cmd_line_endings("a\nb".into()), "a\r\nb");
        assert_eq!(normalize_cmd_line_endings("a\r\nb".into()), "a\r\nb");
        assert_eq!(
            normalize_cmd_line_endings("a\r\nb\nc".into()),
            "a\r\nb\r\nc"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_shims_configure_bundled_git_without_shadowing_system_git() {
        let dsh_cmd = build_cmd_shim(&sample_shim_paths(), &sample_dsh_home());
        let dsh_ps1 = build_ps1_shim(&sample_shim_paths(), &sample_dsh_home());
        let pnpm_cmd = build_pnpm_cmd_shim(&sample_shim_paths());
        let pnpm_ps1 = build_pnpm_ps1_shim(&sample_shim_paths());

        let git_dir = sample_shim_paths()
            .bundled_git_dir
            .expect("bundled MinGit dir");
        let git_dir_text = git_dir.to_string_lossy().to_string();
        for content in [&dsh_cmd, &pnpm_cmd] {
            assert!(content.contains("git --exec-path 2^>nul"));
            assert!(content.contains("git-remote-https.exe"));
            // 捆绑 Git 目录直接内联进 PATH 注入行：导出 GIT_DIR 会污染子进程
            // （Git 把该变量当成仓库目录，`git init`/`git status` 直接失败）
            assert!(!content.contains("set \"GIT_DIR="));
            assert!(!content.contains("%GIT_DIR%"));
            assert!(content.contains(&format!("if exist \"{git_dir_text}\\git.exe\"")));
            assert!(content.contains(&format!("set \"PATH={git_dir_text};%PATH%\"")));
            assert!(content.contains(&git_dir_text));
            let system_probe = content.find("git --exec-path").expect("system Git probe");
            // 捆绑 Git 只在系统 Git 缺 HTTPS helper 时才注入 PATH：探测必须在前
            let bundled_git = content
                .find("if not defined SYSTEM_GIT_WORKS")
                .expect("bundled Git activation");
            assert!(system_probe < bundled_git);
        }
        for content in [&dsh_ps1, &pnpm_ps1] {
            assert!(content.contains("& git --exec-path 2> $null"));
            assert!(content.contains("git-remote-https.exe"));
            assert!(content.contains(&git_dir_text));
            assert!(content.contains("$env:PATH = $gitDir + ';' + $env:PATH"));
        }
    }

    /// 生成的 `dsh.cmd` 必须能真正跑起来，且不给子进程留下 `GIT_DIR`。
    ///
    /// 内联捆绑 Git 目录后，批处理里不再有 `set "GIT_DIR=..."`：`setlocal` 对未定义
    /// 变量不做展开，残留的 `%GIT_DIR%` 会让判断行退化成相对当前盘根的空路径。
    /// 这里用真实的 `cmd.exe` 跑一遍生成的 shim，由替身 node 回报它看到的变量值。
    #[cfg(windows)]
    #[test]
    fn generated_dsh_cmd_runs_and_leaves_no_git_dir() {
        // nosemgrep
        let dir = temp_dir("cmd-git-dir");
        let paths = shim_paths_for(&dir);
        let git_dir = paths.bundled_git_dir.clone().expect("bundled MinGit dir");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("git.exe"), b"MZ").unwrap();
        std::fs::create_dir_all(paths.dsh_bin.parent().unwrap()).unwrap();
        std::fs::write(&paths.dsh_bin, "// stub").unwrap();

        let node = dir.join("fake-node.cmd");
        std::fs::write(
            &node,
            "@echo off\r\necho GIT_DIR=[%GIT_DIR%]\r\nexit /b 0\r\n",
        )
        .unwrap();

        let shim = dir.join("dsh.cmd");
        std::fs::write(&shim, build_cmd_shim(&paths, &sample_dsh_home())).unwrap();

        let mut command = std::process::Command::new("cmd");
        command.args(["/C", shim.to_str().unwrap(), "--print-git-dir"]);
        // 父进程带哨兵值：shim 若还导出捆绑目录，子进程看到的就不是它。
        // PATH 只留 System32：本机安装的 dsh shim 会被优先转发（用户优先级），
        // 那样测的就不是本次生成的脚本了。
        command.env("GIT_DIR", "sentinel-from-parent");
        command.env("DSH_NODE", &node);
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        command.env("PATH", Path::new(&system_root).join("System32"));
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(
            output.status.success(),
            "generated dsh.cmd exited with {:?}: {stdout}",
            output.status
        );
        assert!(
            stdout.contains("GIT_DIR=[sentinel-from-parent]"),
            "the shim rewrote GIT_DIR of its child process: {stdout}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }



    #[cfg(windows)]
    #[tokio::test]
    async fn pnpm_ps1_waits_for_gui_runtime_and_returns_its_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let mut paths = shim_paths_for(&root);
        paths.node_bin = root.join("Test Runtime.exe");
        paths.pnpm_bin = root.join("test cli.cjs");
        std::fs::write(&paths.pnpm_bin, "").unwrap();
        std::fs::write(root.join("pnpm.ps1"), format!("\u{feff}{}", build_pnpm_ps1_shim(&paths))).unwrap();
        std::fs::write(
            root.join("driver.ps1"),
            r#"$ErrorActionPreference = 'Stop'
Add-Type -OutputAssembly "$pwd\Test Runtime.exe" -OutputType WindowsApplication -TypeDefinition @'
using System;
public class Probe {
    public static int Main(string[] args) {
        args[0] = System.IO.Path.GetFileName(args[0]);
        Console.WriteLine(String.Join("|", args));
        return 7;
    }
}
'@
$global:LASTEXITCODE = 0
& .\pnpm.ps1 'two words' 'a&b' 'a"b' '' 'end\'
Write-Output "returned=$LASTEXITCODE"
$captured = & .\pnpm.ps1 'captured' '%PATH%' '!TEMP!' '^|<>'
Write-Output "value=$captured"
& .\pnpm.ps1 'redirected' > stdout.txt
Write-Output "file=$(Get-Content stdout.txt)"
exit $LASTEXITCODE
"#,
        )
        .unwrap();
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            tokio::process::Command::new(system32.join("WindowsPowerShell/v1.0/powershell.exe"))
                .creation_flags(0x08000000)
                .current_dir(&root)
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "driver.ps1"])
                .env("PATH", &system32)
                .env("DSH_PREFER_BUNDLED_PNPM", "1")
                .env_remove("DSH_NODE")
                .env_remove("DSH_PNPM_BIN")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("pnpm.ps1 must finish")
        .unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).lines().collect::<Vec<_>>(),
            [
                r#"test cli.cjs|two words|a&b|a"b||end\"#,
                "returned=7",
                "value=test cli.cjs|captured|%PATH%|!TEMP!|^|<>",
                "file=test cli.cjs|redirected",
            ]
        );
    }













    /// 回归：`DSH_PNPM` 指向的 shim 若按 PATH 解析回本 shim（mise shims 的真实
    /// 行为，见 `cli::path::pnpm` 的 mise 目录回退），没有重入保护时两者会互相
    /// `exec` 形成死循环——安装子进程永不退出，应用表现为永久卡在
    /// 「Loading internal plugins…」且后端日志一行输出都没有。有保护时必须有界
    /// 结束并回退捆绑 pnpm。
    #[cfg(unix)]
    #[test]
    fn pnpm_sh_shim_breaks_self_referential_forward_loop() {
        use std::os::unix::fs::PermissionsExt;

        // nosemgrep
        let dir = temp_dir("pnpm-sh-reentry");
        let app_dir = dir.join("app");
        let pnpm_bin = app_dir.join("dependencies/pnpm/bin/pnpm.cjs");
        std::fs::create_dir_all(pnpm_bin.parent().unwrap()).unwrap();
        std::fs::write(&pnpm_bin, "fixture").unwrap();

        let bin_dir = dir.join("bin");
        let loop_dir = dir.join("loop-bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&loop_dir).unwrap();

        let node = dir.join("node");
        std::fs::write(&node, "#!/bin/sh\necho BUNDLED \"$@\"\n").unwrap();
        // 本 shim 落在 PATH 中，等价于桌面端把自身 shim 目录前置到子进程 PATH。
        let shim = bin_dir.join("pnpm");
        std::fs::write(&shim, build_pnpm_sh_shim(&shim_paths_for(&app_dir))).unwrap();
        // 模拟 mise shim：自身没有实现，只把调用交回 PATH 上的 pnpm。
        let forwarder = loop_dir.join("pnpm");
        std::fs::write(&forwarder, "#!/bin/sh\nexec pnpm \"$@\"\n").unwrap();

        for path in [&node, &shim, &forwarder] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o700);
            std::fs::set_permissions(path, permissions).unwrap();
        }

        let path_env = std::env::join_paths([
            bin_dir.clone(),
            loop_dir.clone(),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])
        .unwrap();
        let child = std::process::Command::new(&shim)
            .arg("reentry")
            .env("PATH", &path_env)
            .env("DSH_NODE", &node)
            .env("DSH_PNPM", &forwarder)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // exec 保留 pid，因此超时后按 pid 一定杀得中循环中的那个进程。
        let pid = child.id();

        let (sender, receiver) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let output = child.wait_with_output();
            let _ = sender.send(output);
        });
        let output = match receiver.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(output) => output.unwrap(),
            Err(_) => {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status();
                let _ = waiter.join();
                let _ = std::fs::remove_dir_all(&dir);
                panic!(
                    "self-referential pnpm shim chain must terminate instead of looping forever"
                );
            }
        };
        let _ = waiter.join();

        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("BUNDLED"),
            "re-entered shim must fall back to the bundled pnpm"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// issue #1486：没有 DSH_NODE 时 Unix 启动器转发 PATH 上用户自己的 node
    /// （跳过自身 shim 目录），转发时不带 `--expose-internals`、不置
    /// `ELECTRON_RUN_AS_NODE`——那两个开关属于随包 Electron。
    #[cfg(unix)]
    #[test]
    fn node_sh_shim_forwards_to_the_user_node_on_path_without_dsh_node() {
        use std::os::unix::fs::PermissionsExt;

        // nosemgrep
        let dir = temp_dir("node-sh-user-node");
        let bin_dir = dir.join("bin");
        let user_dir = dir.join("user");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();
        let baked = dir.join("baked-node");
        std::fs::write(&baked, "#!/bin/sh\necho BAKED \"$@\"\n").unwrap();
        let user_node = user_dir.join("node");
        std::fs::write(
            &user_node,
            "#!/bin/sh\necho USER_NODE \"[${ELECTRON_RUN_AS_NODE-}]\" \"$@\"\nexit 37\n",
        )
        .unwrap();
        let shim = bin_dir.join("node");
        let mut paths = shim_paths_for(&dir.join("app"));
        paths.node_bin = baked.clone();
        std::fs::write(&shim, build_node_sh_shim(&paths)).unwrap();
        for path in [&baked, &user_node, &shim] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o700);
            std::fs::set_permissions(path, permissions).unwrap();
        }

        let output = std::process::Command::new(&shim)
            .args(["probe", "two words"])
            .env(
                "PATH",
                std::env::join_paths([
                    bin_dir.clone(),
                    user_dir.clone(),
                    PathBuf::from("/usr/bin"),
                    PathBuf::from("/bin"),
                ])
                .unwrap(),
            )
            .env_remove("DSH_NODE")
            .env_remove("ELECTRON_RUN_AS_NODE")
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(37));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "USER_NODE [] probe two words\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// issue #121：桌面端注入的 DSH_NODE（预检解析出的 node 路径）必须在
    /// 本地 node / 捆绑运行时解析之前被采用——shim 与应用预检保持一致。
    #[test]
    fn ps1_shim_prefers_dsh_node_before_local_node() {
        let content = build_ps1_shim(&sample_shim_paths(), &sample_dsh_home());
        let dsh_node_at = content.find("$env:DSH_NODE").unwrap();
        let baked_at = content.find("$node = $nodeBin").unwrap();
        assert!(
            dsh_node_at < baked_at,
            "DSH_NODE must be checked before the baked runtime"
        );
        // Same verbatim-prefix stripping as the CMD shim.
        assert!(content.contains("StartsWith"));
        assert!(content.contains("Substring(4)"));
    }

    #[test]
    fn dsh_ps1_shim_does_not_use_toolchain_node() {
        let content = build_ps1_shim(&sample_shim_paths(), &sample_dsh_home());
        assert!(!content.contains("DSH_TOOLCHAIN_NODE"));
    }

    #[test]
    fn npx_shim_converts_npm_handoff_to_npx_cli() {
        let cmd = build_npx_cmd_shim(&sample_shim_paths());
        assert!(cmd.contains("set \"NPM_CLI=%%~dpfnpx-cli.js\""), "{cmd}");
        #[cfg(windows)]
        {
            let ps1 = build_npx_ps1_shim(&sample_shim_paths());
            assert!(ps1.contains("'npx-cli.js'"), "{ps1}");
        }
    }

    #[test]
    fn pnpm_shims_honor_native_adapter_flag() {
        let mut paths = shim_paths_for(&sample_app_dir());
        paths.pnpm_native = true;
        paths.pnpm_cli = Some(sample_app_dir().join("dependencies/pnpm/pnpm.exe"));
        let cmd = build_pnpm_cmd_shim(&paths);
        assert!(cmd.contains("set \"PNPM_NATIVE=1\""), "{cmd}");
        assert!(cmd.contains("goto :launch_native"), "{cmd}");
        let ps1 = build_pnpm_ps1_shim(&paths);
        assert!(ps1.contains("$pnpmNative = $true"), "{ps1}");
        assert!(ps1.contains("& $pnpmCli @args"), "{ps1}");
        let sh = build_pnpm_sh_shim(&paths);
        assert!(sh.contains("PNPM_NATIVE=1"), "{sh}");
        assert!(sh.contains("exec \"$PNPM_CLI\" \"$@\""), "{sh}");
        assert!(
            cmd.contains(
                "if defined DSH_TOOLCHAIN_PNPM_CLI if exist \"%DSH_TOOLCHAIN_PNPM_CLI%\" if defined DSH_TOOLCHAIN_PNPM_NATIVE"
            ),
            "{cmd}"
        );
        assert!(
            cmd.find("if \"%PNPM_NATIVE%\"==\"1\" goto :launch_native").unwrap()
                < cmd.find("if not defined NODE goto :no_node").unwrap()
        );
        assert!(ps1.find("if ($pnpmNative)").unwrap() < ps1.find("$node = $null").unwrap());
        assert!(sh.find("if [ \"$PNPM_NATIVE\" = \"1\" ]; then").unwrap() < sh.find("NODE=\"\"").unwrap());
    }

    #[test]
    fn bundled_electron_tool_node_sets_node_mode_in_tool_shims() {
        let mut paths = sample_shim_paths();
        paths.tool_node = Some(paths.node_bin.clone());
        paths.tool_node_electron = true;
        let npm_cmd = build_npm_cmd_shim(&paths);
        assert!(npm_cmd.contains("set \"ELECTRON_RUN_AS_NODE=1\""), "{npm_cmd}");
        let pnpm_cmd = build_pnpm_cmd_shim(&paths);
        assert!(pnpm_cmd.contains("set \"ELECTRON_RUN_AS_NODE=1\""), "{pnpm_cmd}");
        let pnpm_ps1 = build_pnpm_ps1_shim(&paths);
        assert!(
            pnpm_ps1.contains("$env:ELECTRON_RUN_AS_NODE = '1'"),
            "{pnpm_ps1}"
        );
        let pnpm_sh = build_pnpm_sh_shim(&paths);
        assert!(
            pnpm_sh.contains("export ELECTRON_RUN_AS_NODE=1"),
            "{pnpm_sh}"
        );
        #[cfg(windows)]
        {
            let npm_ps1 = build_npm_ps1_shim(&paths);
            assert!(
                npm_ps1.contains("$env:ELECTRON_RUN_AS_NODE = '1'"),
                "{npm_ps1}"
            );
        }
    }

    #[test]
    fn pnpm_candidate_diagnostics_are_shell_literals() {
        let mut paths = shim_paths_for(&sample_app_dir());
        paths.pnpm_candidates = vec![
            "C:\\$(touch marker)\\pnpm.cjs".to_string(),
            "C:\\o'brien\\pnpm.cjs".to_string(),
        ];

        let ps1 = build_pnpm_ps1_shim(&paths);
        assert!(
            ps1.contains("[Console]::Error.WriteLine('[pnpm] checked candidates: C:\\$(touch marker)\\pnpm.cjs; C:\\o''brien\\pnpm.cjs')"),
            "{ps1}"
        );
        let sh = build_pnpm_sh_shim(&paths);
        assert!(
            sh.contains("printf '%s\\n' '[pnpm] checked candidates: C:\\$(touch marker)\\pnpm.cjs; C:\\o'\\''brien\\pnpm.cjs'"),
            "{sh}"
        );
    }

    #[test]
    fn pnpm_shims_only_enter_electron_node_mode_for_the_baked_fallback() {
        let mut paths = shim_paths_for(&sample_app_dir());
        let ps1_fallback = build_pnpm_ps1_shim(&paths);
        assert!(ps1_fallback.contains("$env:ELECTRON_RUN_AS_NODE = '1'"));
        let sh_fallback = build_pnpm_sh_shim(&paths);
        assert!(sh_fallback.contains("export ELECTRON_RUN_AS_NODE=1"));

        paths.tool_node = Some(sample_app_dir().join("runtime/node.exe"));
        let ps1_tool = build_pnpm_ps1_shim(&paths);
        assert!(!ps1_tool.contains("ELECTRON_RUN_AS_NODE"), "{ps1_tool}");
        let sh_tool = build_pnpm_sh_shim(&paths);
        assert!(!sh_tool.contains("ELECTRON_RUN_AS_NODE"), "{sh_tool}");
    }

    #[test]
    fn sh_shim_prefers_dsh_node_before_local_node() {
        #[cfg(not(windows))]
        {
            let content = build_sh_shim(&sample_shim_paths(), &sample_dsh_home());
            let dsh_node_at = content.find("$DSH_NODE").unwrap();
            let baked_at = content.find(r#"$NODE_BIN"#).unwrap();
            assert!(
                dsh_node_at < baked_at,
                "DSH_NODE must be checked before the baked runtime"
            );
            assert!(content.contains("export ELECTRON_RUN_AS_NODE=1"));
        }
    }

    /// 三种 shim 的版本门槛必须与应用预检及当前 DSH engines 保持一致。
    /// cmd shim 不得把 Node 预发布版本误判为满足稳定版 engines 范围。
    #[cfg(windows)]
    #[test]
    fn ps1_shim_escapes_quotes() {
        let dir = PathBuf::from(r"C:\Users\o'brien\AppData\Roaming\dsh-tauri");
        let content = build_ps1_shim(&shim_paths_for(&dir), &sample_dsh_home());
        assert!(content.contains(r"o''brien"));
        // dsh_home 同样走 ps1 转义
        assert!(content.contains(r"C:\Users\test\.dsh"));
    }

    #[test]
    fn cmd_shim_prefers_user_dsh() {
        let content = build_cmd_shim(&sample_shim_paths(), &sample_dsh_home());
        assert!(content.contains("USER_DSH"));
        assert!(content.contains(r#"call "%USER_DSH%" %*"#));
        assert!(content.contains("SELF_PREFIX"));
        // 用户 dsh 优先转发应出现在烘焙运行时启动之前
        let user_at = content.find("USER_DSH").unwrap();
        let launch_at = content.find("\n:launch").unwrap();
        assert!(user_at < launch_at);
        // 运行时是 Electron：必须显式进入 Node 模式，否则会拉起 GUI。
        assert!(content.contains(r#"set "ELECTRON_RUN_AS_NODE=1""#));
    }

    #[test]
    fn ps1_shim_prefers_user_dsh() {
        let content = build_ps1_shim(&sample_shim_paths(), &sample_dsh_home());
        assert!(content.contains("Get-Command dsh -All"));
        assert!(content.contains("$userDsh.Source"));
        assert!(content.contains("$PSScriptRoot"));
        // DSH_HOME 绑定只在捆绑启动分支注入（转发用户 dsh 时保留用户环境）
        let user_at = content.find("$userDsh").unwrap();
        let home_at = content.find("$env:DSH_HOME = $dshHome").unwrap();
        assert!(user_at < home_at);
    }

    #[test]
    fn sh_shim_prefers_user_dsh() {
        #[cfg(not(windows))]
        {
            let content = build_sh_shim(&sample_shim_paths(), &sample_dsh_home());
            assert!(content.contains(r#"exec "$dir/dsh" "$@""#));
            assert!(content.contains(r#"[ "$dir/dsh" -ef "$0" ]"#));
            // 用户 dsh 优先 > 注入 DSH_HOME
            let user_at = content.find(r#""$dir/dsh""#).unwrap();
            let home_at = content.find("export DSH_HOME").unwrap();
            assert!(user_at < home_at);
        }
    }

    /// issue #1731：系统信任库开关必须落在各 shim 自己 node 的 argv 上，而不是
    /// 写进 NODE_OPTIONS。后者是进程级环境变量，会原样传给 pnpm 派生的 lifecycle
    /// 子进程；那些子进程按 PATH 解析到用户自己的 node，早于 22.15 的 node 不认识
    /// 这个开关，`postinstall` 直接以退出码 9 失败（issue #1530 的代理对齐因此反向
    /// 打断了所有带 lifecycle 脚本的安装）。argv 只作用于本进程。
    #[test]
    fn shims_pass_the_system_ca_switch_on_the_node_argv() {
        let mut paths = sample_shim_paths();
        paths.system_ca = true;
        for (content, launch) in [
            (
                build_cmd_shim(&paths, &sample_dsh_home()),
                r#""%NODE%" --use-system-ca --input-type=module"#,
            ),
            (
                build_pnpm_cmd_shim(&paths),
                r#""%NODE%" --use-system-ca "%PNPM_CLI%" %*"#,
            ),
            (
                build_npm_cli_cmd_shim(&paths, "npm", "npm-cli.js"),
                r#""%NODE%" --use-system-ca "%NPM_CLI%" %*"#,
            ),
            (
                build_ps1_shim(&paths, &sample_dsh_home()),
                "Invoke-DshNode --use-system-ca --input-type=module",
            ),
            (
                build_pnpm_ps1_shim(&paths),
                "Invoke-DshNode --use-system-ca $pnpmCli @args",
            ),
            #[cfg(windows)]
            (
                build_npm_cli_ps1_shim(&paths, "npm", "npm-cli.js"),
                "Invoke-DshNode --use-system-ca $npmCli @args",
            ),
            #[cfg(not(windows))]
            (
                build_sh_shim(&paths, &sample_dsh_home()),
                r#"exec "$NODE" --use-system-ca --input-type=module"#,
            ),
            #[cfg(not(windows))]
            (
                build_pnpm_sh_shim(&paths),
                r#"exec "$NODE" --use-system-ca "$PNPM_CLI" "$@""#,
            ),
        ] {
            assert!(content.contains(launch), "{content}");
        }
    }

    /// 运行时不认识这个开关时一个都不许带：未知开关会让 node 以 "bad option"
    /// 直接退出（版本门槛与核心进程共用 [`config::proxy::node_supports_system_ca`]）。
    #[test]
    fn shims_omit_the_system_ca_switch_when_the_runtime_refuses_it() {
        let paths = sample_shim_paths();
        assert!(!paths.system_ca);
        for content in [
            build_cmd_shim(&paths, &sample_dsh_home()),
            build_ps1_shim(&paths, &sample_dsh_home()),
            build_pnpm_cmd_shim(&paths),
            build_pnpm_ps1_shim(&paths),
            build_npm_cli_cmd_shim(&paths, "npm", "npm-cli.js"),
            #[cfg(not(windows))]
            build_sh_shim(&paths, &sample_dsh_home()),
            #[cfg(not(windows))]
            build_pnpm_sh_shim(&paths),
        ] {
            assert!(!content.contains("--use-system-ca"), "{content}");
        }
    }

    /// 任何 shim 都不许读写 NODE_OPTIONS：它是进程级的，改了会跟着 pnpm 派生的
    /// lifecycle 子进程走（issue #1731）。转发用户 npm/pnpm 的分支因此不再需要
    /// 「记住并还原调用者的原值」那套逻辑。
    #[test]
    fn shims_never_touch_node_options() {
        let mut paths = sample_shim_paths();
        paths.system_ca = true;
        for content in [
            build_cmd_shim(&paths, &sample_dsh_home()),
            build_ps1_shim(&paths, &sample_dsh_home()),
            build_pnpm_cmd_shim(&paths),
            build_pnpm_ps1_shim(&paths),
            build_npm_cli_cmd_shim(&paths, "npm", "npm-cli.js"),
            build_npm_cli_cmd_shim(&paths, "npx", "npx-cli.js"),
            #[cfg(windows)]
            build_npm_cli_ps1_shim(&paths, "npm", "npm-cli.js"),
            #[cfg(windows)]
            build_npm_cli_ps1_shim(&paths, "npx", "npx-cli.js"),
            #[cfg(not(windows))]
            build_sh_shim(&paths, &sample_dsh_home()),
            #[cfg(not(windows))]
            build_pnpm_sh_shim(&paths),
        ] {
            assert!(!content.contains("NODE_OPTIONS"), "{content}");
        }
    }

    /// 真实执行生成的 `pnpm.cmd`：捆绑 pnpm 的 node argv 带系统信任库开关，
    /// 而交给 pnpm 的环境里没有 NODE_OPTIONS —— lifecycle 子进程因此拿不到这个
    /// 开关（issue #1731）。
    #[cfg(windows)]
    #[test]
    fn pnpm_cmd_shim_keeps_the_system_ca_switch_off_the_environment() {
        // nosemgrep
        let dir = dunce::canonicalize(temp_dir("pnpm-system-ca")).unwrap();
        let mut paths = shim_paths_for(&dir.join("app"));
        paths.node_bin = dir.join("node-stub.cmd");
        std::fs::write(
            &paths.node_bin,
            "@echo off\r\necho NODE_ARGV=%*\r\necho NODE_OPTIONS=[%NODE_OPTIONS%]\r\n",
        )
        .unwrap();
        paths.pnpm_bin = dir.join("pnpm-stub.cjs");
        std::fs::write(&paths.pnpm_bin, "").unwrap();
        paths.system_ca = true;
        let shim = dir.join("pnpm.cmd");
        std::fs::write(&shim, build_pnpm_cmd_shim(&paths)).unwrap();
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let system32 = PathBuf::from(&system_root).join("System32");
        let output = std::process::Command::new(system32.join("cmd.exe"))
            .args(["/d", "/c"])
            .arg(&shim)
            .arg("install")
            .env("PATH", std::env::join_paths([&dir, &system32]).unwrap())
            .env("SystemRoot", &system_root)
            .env_remove("NODE_OPTIONS")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(
            stdout.contains(&format!(
                "NODE_ARGV=--use-system-ca \"{}\" install",
                paths.pnpm_bin.display()
            )),
            "unexpected stdout: {stdout:?} stderr: {stderr:?} status: {:?}",
            output.status
        );
        assert!(
            stdout.contains("NODE_OPTIONS=[]"),
            "the switch must not leak through NODE_OPTIONS: {stdout:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    fn npm_shim_fixture(root: &std::path::Path) -> (ShimPaths, PathBuf, PathBuf) {
        let node = root.join("node-stub.cmd");
        std::fs::write(
            &node,
            "@echo off\r\necho NODE_ARGS=[%*] ELECTRON_RUN_AS_NODE=[%ELECTRON_RUN_AS_NODE%]\r\nexit /b 37\r\n",
        )
        .unwrap();
        let cli = root.join("npm-cli.js");
        std::fs::write(&cli, "// fixture").unwrap();
        let mut paths = shim_paths_for(&root.join("app"));
        paths.tool_node = Some(node.clone());
        paths.npm_cli = Some(cli.clone());
        paths.npm_candidates = vec![
            cli.to_string_lossy().into_owned(),
            root.join("missing/npm-cli.js").to_string_lossy().into_owned(),
        ];
        (paths, node, cli)
    }

    #[cfg(windows)]
    fn run_cmd_shim(shim: &Path, extra_env: &[(&str, &std::ffi::OsStr)]) -> std::process::Output {
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let system32 = PathBuf::from(&system_root).join("System32");
        let mut command = std::process::Command::new(system32.join("cmd.exe"));
        command
            .args(["/d", "/c"])
            .arg(shim)
            .args(["--version", "arg with space"])
            .env("PATH", &system32)
            .env("SystemRoot", &system_root)
            .env_remove("DSH_TOOLCHAIN_NODE")
            .env_remove("DSH_TOOLCHAIN_NPM_CLI")
            .env_remove("DSH_NODE");
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn npm_shim_runs_resolved_node_and_cli_directly_and_forwards_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let (paths, node, cli) = npm_shim_fixture(&root);
        let shim = root.join("npm.cmd");
        std::fs::write(&shim, build_npm_cmd_shim(&paths)).unwrap();
        let content = build_npm_cmd_shim(&paths);
        assert!(!content.contains("where npm"), "{content}");

        let output = run_cmd_shim(&shim, &[]);
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        assert_eq!(output.status.code(), Some(37), "{stdout} {stderr}");
        assert!(
            stdout.contains(&format!(
                "NODE_ARGS=[\"{}\" --version \"arg with space\"]",
                cli.display()
            )),
            "unexpected stdout: {stdout:?} stderr: {stderr:?}"
        );
        assert!(node.is_file());
    }

    #[cfg(windows)]
    #[test]
    fn npm_shim_honors_explicit_handoff_and_ignores_legacy_electron_dsh_node() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let (paths, _node, cli) = npm_shim_fixture(&root);
        let override_node = root.join("override-node.cmd");
        std::fs::write(
            &override_node,
            "@echo off\r\necho OVERRIDE_NODE=[%*]\r\nexit /b 7\r\n",
        )
        .unwrap();
        let override_cli = root.join("override-npm-cli.js");
        std::fs::write(&override_cli, "// override").unwrap();
        let legacy_node = root.join("electron-node.cmd");
        std::fs::write(
            &legacy_node,
            "@echo off\r\necho LEGACY_DSH_NODE_USED\r\nexit /b 9\r\n",
        )
        .unwrap();
        let shim = root.join("npm.cmd");
        std::fs::write(&shim, build_npm_cmd_shim(&paths)).unwrap();

        let output = run_cmd_shim(
            &shim,
            &[
                ("DSH_TOOLCHAIN_NODE", override_node.as_os_str()),
                ("DSH_TOOLCHAIN_NPM_CLI", override_cli.as_os_str()),
                ("DSH_NODE", legacy_node.as_os_str()),
            ],
        );
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        assert_eq!(output.status.code(), Some(7), "{stdout}");
        assert!(
            stdout.contains(&format!(
                "OVERRIDE_NODE=[\"{}\" --version \"arg with space\"]",
                override_cli.display()
            )),
            "{stdout}"
        );
        assert!(!stdout.contains("LEGACY_DSH_NODE_USED"), "{stdout}");

        // 未设置工具链交接时也必须使用烘焙的选定 Node，而不是回退到 DSH_NODE Electron。
        let output = run_cmd_shim(&shim, &[("DSH_NODE", legacy_node.as_os_str())]);
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        assert_eq!(output.status.code(), Some(37), "{stdout}");
        assert!(stdout.contains(&cli.display().to_string()), "{stdout}");
        assert!(!stdout.contains("LEGACY_DSH_NODE_USED"), "{stdout}");
    }

    #[cfg(windows)]
    #[test]
    fn npm_shim_failure_lists_resolved_paths_candidates_and_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let (paths, node, cli) = npm_shim_fixture(&root);
        std::fs::remove_file(&cli).unwrap();
        let shim = root.join("npm.cmd");
        std::fs::write(&shim, build_npm_cmd_shim(&paths)).unwrap();

        let output = run_cmd_shim(&shim, &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&cli.display().to_string()), "{stderr}");
        assert!(stderr.contains(&node.display().to_string()), "{stderr}");
        assert!(stderr.contains("checked candidates"), "{stderr}");
        assert!(stderr.contains("missing/npm-cli.js"), "{stderr}");
    }


}
