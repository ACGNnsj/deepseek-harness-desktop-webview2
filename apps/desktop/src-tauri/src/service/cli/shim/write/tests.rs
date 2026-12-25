use super::*;

#[cfg(test)]
pub(super) mod tests {
    use super::super::super::test_util::{sample_dsh_home, sample_shim_paths, shim_paths_for};
    use super::super::*;

    #[test]
    fn write_shims_at_writes_runtime_shims_for_directory_core_when_bridge_is_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let bridge = bin_dir.join("asar-native.cjs");
        std::fs::create_dir_all(&bridge).unwrap();
        let paths = shim_paths_for(&dir.path().join("app"));

        write_shims_at(&bin_dir, &paths, &dir.path().join("home")).unwrap();

        #[cfg(windows)]
        let names = [NODE_SHIM_CMD_NAME, PNPM_SHIM_CMD_NAME, PNPM_SHIM_PS1_NAME];
        #[cfg(not(windows))]
        let names = [NODE_SHIM_SH_NAME, PNPM_SHIM_SH_NAME];
        for name in names {
            let path = bin_dir.join(name);
            assert!(is_generated_shim(&path), "{name} was not written");
            let content = std::fs::read_to_string(path).unwrap();
            // 目录核心不挂 asar 桥；Windows 上只有隐藏控制台预载会带 --require
            // （issue #1739），这里按「没有 asar 桥」判定。
            assert!(!content.contains("asar-native.cjs"), "{name}: {content}");
        }
        assert!(bridge.is_dir());
    }

    #[test]
    fn write_shims_at_fails_for_asar_core_when_bridge_is_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(bin_dir.join("asar-native.cjs")).unwrap();
        let mut paths = shim_paths_for(&dir.path().join("app"));
        paths.dsh_bin = dir.path().join("core.asar/lib/bin.js");

        let error = write_shims_at(&bin_dir, &paths, &dir.path().join("home")).unwrap_err();

        assert!(
            error.starts_with("CORE_NATIVE_BOOTSTRAP_WRITE_FAILED:"),
            "{error}"
        );
    }

    #[test]
    fn foreign_file_detection() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-shim-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 用户手动放置的 dsh 脚本 -> 视为 foreign，不应被覆盖
        let user_dsh = dir.join(if cfg!(windows) { "dsh.cmd" } else { "dsh" });
        std::fs::write(&user_dsh, "#!/bin/sh\necho my real dsh\n").unwrap();
        assert!(
            is_foreign_file(&user_dsh),
            "user file must be treated as foreign"
        );

        // 本应用生成的 shim -> 不是 foreign，可覆盖
        #[cfg(not(windows))]
        let generated = build_sh_shim(&sample_shim_paths(), &sample_dsh_home());
        #[cfg(windows)]
        let generated = build_cmd_shim(&sample_shim_paths(), &sample_dsh_home());
        std::fs::write(&user_dsh, generated).unwrap();
        assert!(
            !is_foreign_file(&user_dsh),
            "generated shim must not be foreign"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------
    // write_shim_file 目标文件处理（悬空符号链接 / 用户文件保留 / 生成文件覆盖）
    // ------------------------------------------------------------------

    /// 独立的临时目录，避免测试间互相干扰
    // nosemgrep
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dsh-shim-write-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 悬空符号链接（官方 dsh 安装器残留 `~/.local/bin/dsh -> ~/.dsh/source/current/bin/dsh`
    /// 且目标已消失）时：先移除失效链接，再正常写入生成 shim——修复原报错
    /// `write ... failed: No such file or directory (os error 2)`
    #[test]
    #[cfg(unix)]
    fn write_shim_file_removes_dangling_symlink() {
        use std::os::unix::fs::symlink;

        // nosemgrep
        let dir = temp_dir("dangling");
        let target = dir.join("dsh");
        symlink(dir.join("missing/source/current/bin/dsh"), &target).unwrap();
        assert!(is_dangling_symlink(&target));

        write_shim_file(&target, "#!/bin/sh\ngenerated shim\n").unwrap();

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "#!/bin/sh\ngenerated shim\n"
        );
        assert!(
            !std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink(),
            "dangling symlink must be replaced by a regular file"
        );
        assert!(!is_dangling_symlink(&target));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 指向真实用户 dsh 的符号链接（目标仍存在）→ 视为用户文件，保留不动
    #[test]
    #[cfg(unix)]
    fn write_shim_file_preserves_valid_user_symlink() {
        use std::os::unix::fs::symlink;

        // nosemgrep
        let dir = temp_dir("userlink");
        let real = dir.join("real-dsh");
        std::fs::write(&real, "#!/bin/sh\necho my real dsh\n").unwrap();
        let target = dir.join("dsh");
        symlink(&real, &target).unwrap();

        write_shim_file(&target, "#!/bin/sh\ngenerated shim\n").unwrap();

        assert!(
            std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink(),
            "valid user symlink must be preserved"
        );
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            "#!/bin/sh\necho my real dsh\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 用户文件只在正文提到生成短语（非头部）→ 仍视为 foreign，不得覆盖
    #[test]
    fn generated_phrase_outside_header_is_not_generated_shim() {
        let dir =
            // nosemgrep
            std::env::temp_dir().join(format!("dsh-shim-header-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join(if cfg!(windows) { "dsh.cmd" } else { "dsh" });
        // 前两行不是标记（用户脚本），正文（第三行）却提到"DeepSeek Harness Desktop - "
        std::fs::write(
            &target,
            "@echo off\necho user shim\necho see DeepSeek Harness Desktop - readme note here\n",
        )
        .unwrap();
        assert!(
            is_foreign_file(&target),
            "phrase outside the header must not mark a user file as generated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 本应用生成的 shim → 覆盖自愈内容
    #[test]
    fn write_shim_file_overwrites_generated_shim() {
        // nosemgrep
        let dir = temp_dir("overwrite");
        let target = dir.join("dsh");
        std::fs::write(
            &target,
            "#!/bin/sh\n# DeepSeek Harness Desktop - old shim\n",
        )
        .unwrap();

        write_shim_file(
            &target,
            "#!/bin/sh\n# DeepSeek Harness Desktop - new shim\n",
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "#!/bin/sh\n# DeepSeek Harness Desktop - new shim\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// issue #581：旧版本落盘的 LF-only `.cmd` 仍带生成标记（可被覆盖），
    /// 下一次 `ensure_shims` 必须把它升级为 CRLF 版本。
    #[test]
    fn write_shim_file_migrates_legacy_lf_only_cmd_shim() {
        // nosemgrep
        let dir = temp_dir("legacy-lf-cmd");
        let target = dir.join("pnpm.cmd");
        let current = build_pnpm_cmd_shim(&shim_paths_for(&dir.join("app")));
        assert!(current.contains("\r\n"));
        std::fs::write(&target, current.replace("\r\n", "\n")).unwrap();
        assert!(
            !is_foreign_file(&target),
            "legacy generated shim must stay overwritable"
        );

        write_shim_file(&target, &current).unwrap();

        let content = std::fs::read_to_string(&target).unwrap();
        assert_eq!(content, current);
        assert_eq!(
            content.matches('\n').count(),
            content.matches("\r\n").count(),
            "migrated shim must not keep unpaired LF"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 非 ASCII 路径（用户名 `小蔡`）必须按 cmd.exe 的解析代码页落盘，
    /// 否则 `if exist "%PNPM_BIN%"` 判定落空、shim 以退出码 1 结束。
    #[test]
    #[cfg(windows)]
    fn cmd_shim_with_non_ascii_path_uses_console_code_page() {
        // nosemgrep
        let dir = temp_dir("non-ascii-cmd");
        let target = dir.join("pnpm.cmd");
        let content = "@echo off\r\nrem DeepSeek Harness Desktop - pnpm command shim (generated)\r\nset \"PNPM_BIN=C:\\Users\\小蔡\\pnpm.cjs\"\r\n";
        assert!(!content.is_ascii());

        write_shim_file(&target, content).unwrap();

        let bytes = std::fs::read(&target).unwrap();
        let codepage = crate::utils::console_code_page();
        match crate::utils::encode_multibyte(content, codepage) {
            Some(encoded) => {
                assert_ne!(
                    bytes,
                    content.as_bytes(),
                    "non-ascii cmd shim must not be written as raw utf-8"
                );
                assert_eq!(bytes, encoded);
                assert_eq!(
                    crate::utils::decode_multibyte(&bytes, codepage).as_deref(),
                    Some(content),
                    "cmd shim must round-trip through the console code page"
                );
            }
            // 英文系统（CP437）表示不了中文用户名：只能退回原字节，应用侧靠
            // DSH_PNPM_BIN 与 portable_path_cmd 的 ASCII 令牌兜底。
            None => assert_eq!(bytes, content.as_bytes()),
        }
        assert!(
            !is_foreign_file(&target),
            "code-page encoded shim must still be recognised as generated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PowerShell 5.1 只认带 BOM 的 UTF-8；无 BOM 的非 ASCII `.ps1` 会按 ANSI 读成乱码。
    #[test]
    #[cfg(windows)]
    fn ps1_shim_with_non_ascii_path_gets_utf8_bom() {
        // nosemgrep
        let dir = temp_dir("non-ascii-ps1");
        let target = dir.join("pnpm.ps1");
        let content = "# DeepSeek Harness Desktop - pnpm command shim (generated)\r\n$pnpmBin = 'C:\\Users\\小蔡\\pnpm.cjs'\r\n";

        write_shim_file(&target, content).unwrap();

        let bytes = std::fs::read(&target).unwrap();
        assert_eq!(
            &bytes[..3],
            &[0xEF, 0xBB, 0xBF],
            "ps1 shim needs a utf-8 bom"
        );
        assert_eq!(
            std::fs::read_to_string(&target)
                .unwrap()
                .trim_start_matches('\u{feff}'),
            content
        );
        assert!(!is_foreign_file(&target));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ASCII 内容必须逐字节保持原样：历史落盘文件与既有断言都不受影响。
    #[test]
    fn ascii_shim_bytes_are_unchanged() {
        // nosemgrep
        let dir = temp_dir("ascii-bytes");
        let target = dir.join("pnpm.cmd");
        let content = "@echo off\r\nset \"PNPM_BIN=C:\\tools\\pnpm.cjs\"\r\n";

        write_shim_file(&target, content).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), content.as_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 代码页编码后仍是本应用生成的文件，下一次 `ensure_shims` 才能覆盖自愈。
    #[test]
    #[cfg(windows)]
    fn code_page_encoded_shim_stays_overwritable() {
        // nosemgrep
        let dir = temp_dir("codepage-overwrite");
        let target = dir.join("pnpm.cmd");
        let header =
            "@echo off\r\nrem DeepSeek Harness Desktop - pnpm command shim (generated)\r\n";
        write_shim_file(&target, &format!("{header}rem C:\\Users\\小蔡\r\n")).unwrap();
        assert!(!is_foreign_file(&target));

        write_shim_file(&target, &format!("{header}rem C:\\Users\\小蔡\\fixed\r\n")).unwrap();

        let codepage = crate::utils::console_code_page();
        let fixed = format!("{header}rem C:\\Users\\小蔡\\fixed\r\n");
        let expected = crate::utils::encode_multibyte(&fixed, codepage)
            .unwrap_or_else(|| fixed.as_bytes().to_vec());
        assert_eq!(std::fs::read(&target).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// 生产入口 `write_shims` 的落盘编排：pnpm/npx/npm 的 cmd 与 ps1 shim 必须一并
    /// 写入 bin 目录——这些 shim 是 dsh plugin 子进程解析 npx 的唯一可靠来源。
    /// 用 mock app 走真实入口，保证「接线断了」这类事故会被测试挡住。
    #[test]
    #[cfg(windows)]
    fn write_shims_writes_npx_and_npm_shims() {
        // nosemgrep
        let dir = temp_dir("write-npx-npm");
        let _ = std::fs::remove_dir_all(&dir);
        let bin_dir = dir.join("bin");
        write_shims_at(&bin_dir, &sample_shim_paths(), &sample_dsh_home()).unwrap();

        for name in [
            "node.cmd", "pnpm.cmd", "pnpm.ps1", "npx.cmd", "npx.ps1", "npm.cmd", "npm.ps1",
        ] {
            let path = bin_dir.join(name);
            assert!(path.is_file(), "{name} was not written");
            assert!(!is_foreign_file(&path), "{name} must be a generated shim");
        }

        let npx = std::fs::read_to_string(bin_dir.join("npx.cmd")).unwrap();
        assert!(
            npx.contains("npx-cli.js"),
            "npx.cmd must bake the npm cli entry: {npx}"
        );
        assert!(
            npx.contains("npx command shim (generated)"),
            "npx.cmd lost its generated marker: {npx}"
        );
        assert!(!bin_dir.join("dsh.cmd").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// issue #1486：关闭命令行集成必须连 `node` 启动器一起删除。
    ///
    /// 残留的 `node.cmd` / `node` 会让用户终端与其它应用继续解析到随包
    /// Electron（macOS 上还会多出 Dock 的 exec 图标），因此删除清单必须与
    /// [`write_shims_at`] 的写入清单一一对应。
    #[test]
    fn remove_shims_deletes_the_node_launcher_alongside_every_other_shim() {
        // nosemgrep
        let dir = temp_dir("remove-shims");
        let bin_dir = dir.join("bin");
        write_shims_at(
            &bin_dir,
            &shim_paths_for(&dir.join("app")),
            &dir.join("home"),
        )
        .unwrap();

        #[cfg(windows)]
        let names = [
            CONSOLE_PRELOAD_NAME,
            NODE_SHIM_CMD_NAME,
            PNPM_SHIM_CMD_NAME,
            PNPM_SHIM_PS1_NAME,
            NPX_SHIM_CMD_NAME,
            NPX_SHIM_PS1_NAME,
            NPM_SHIM_CMD_NAME,
            NPM_SHIM_PS1_NAME,
        ];
        #[cfg(not(windows))]
        let names = [NODE_SHIM_SH_NAME, PNPM_SHIM_SH_NAME];
        for name in names {
            assert!(
                bin_dir.join(name).is_file(),
                "{name} must exist before the removal runs"
            );
        }

        remove_shims(&bin_dir).unwrap();

        for name in names {
            assert!(
                !bin_dir.join(name).exists(),
                "{name} survived disabling the CLI integration"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// issue #1486：删除只看生成标记，用户自己放在 bin 目录下的同名文件必须保留。
    ///
    /// `~/.local/bin/node` 是用户自装运行时的常见位置；写入侧遇到非本应用文件会跳过，
    /// 删除侧若无条件删除就会把它删掉。
    #[test]
    fn remove_shims_preserves_user_files_that_were_never_generated() {
        // nosemgrep
        let dir = temp_dir("remove-shims-foreign");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        #[cfg(windows)]
        let user_node = bin_dir.join(NODE_SHIM_CMD_NAME);
        #[cfg(not(windows))]
        let user_node = bin_dir.join(NODE_SHIM_SH_NAME);
        std::fs::write(&user_node, "#!/bin/sh\nexec /opt/node/bin/node \"$@\"\n").unwrap();

        remove_shims(&bin_dir).unwrap();

        assert!(
            user_node.is_file(),
            "a user-installed node launcher must survive disabling the CLI integration"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_shims_keeps_generated_shim_modified_after_dsh_wrote_it() {
        // nosemgrep
        let dir = temp_dir("remove-modified");
        let bin_dir = dir.join("bin");
        write_shims_at(
            &bin_dir,
            &shim_paths_for(&dir.join("app")),
            &dir.join("home"),
        )
        .unwrap();
        #[cfg(windows)]
        let (modified_name, other_name) = (NPM_SHIM_CMD_NAME, NODE_SHIM_CMD_NAME);
        #[cfg(not(windows))]
        let (modified_name, other_name) = (PNPM_SHIM_SH_NAME, NODE_SHIM_SH_NAME);
        let modified = bin_dir.join(modified_name);
        let original = std::fs::read_to_string(&modified).unwrap();
        std::fs::write(&modified, format!("{original}\r\nrem user edit\r\n")).unwrap();

        remove_shims(&bin_dir).unwrap();

        assert!(modified.is_file(), "modified shim must not be deleted");
        assert!(!bin_dir.join(other_name).exists(), "untouched shim must be removed");
        let ownership = crate::service::cli::ownership::read_ownership(&bin_dir);
        assert!(
            ownership
                .diffs
                .iter()
                .any(|diff| diff.contains(modified_name))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_shims_deletes_legacy_generated_shim_without_manifest() {
        // nosemgrep
        let dir = temp_dir("remove-legacy");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        #[cfg(windows)]
        let name = NODE_SHIM_CMD_NAME;
        #[cfg(not(windows))]
        let name = NODE_SHIM_SH_NAME;
        std::fs::write(
            bin_dir.join(name),
            "@echo off\r\nrem DeepSeek Harness Desktop - node launcher (generated)\r\nexit /b 0\r\n",
        )
        .unwrap();

        remove_shims(&bin_dir).unwrap();

        assert!(!bin_dir.join(name).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_shims_at_removes_only_disabled_tool_shims_when_takeover_turns_off() {
        // nosemgrep
        let dir = temp_dir("takeover-off");
        let bin_dir = dir.join("bin");
        let mut paths = shim_paths_for(&dir.join("app"));
        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();
        paths.npm_takeover = false;
        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        #[cfg(windows)]
        {
            assert!(!bin_dir.join(NPM_SHIM_CMD_NAME).exists());
            assert!(!bin_dir.join(NPM_SHIM_PS1_NAME).exists());
            assert!(!bin_dir.join(NPX_SHIM_CMD_NAME).exists());
            assert!(bin_dir.join(NODE_SHIM_CMD_NAME).is_file());
            assert!(bin_dir.join(PNPM_SHIM_CMD_NAME).is_file());
        }
        #[cfg(not(windows))]
        {
            assert!(bin_dir.join(NODE_SHIM_SH_NAME).is_file());
            assert!(bin_dir.join(PNPM_SHIM_SH_NAME).is_file());
        }
        let ownership = crate::service::cli::ownership::read_ownership(&bin_dir);
        assert!(ownership.last_applied_at.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_shims_at_preserves_user_command_replaced_for_takeover_name() {
        // nosemgrep
        let dir = temp_dir("foreign-command");
        let bin_dir = dir.join("bin");
        let paths = shim_paths_for(&dir.join("app"));
        std::fs::create_dir_all(&bin_dir).unwrap();
        #[cfg(windows)]
        let user_cmd = bin_dir.join(NPM_SHIM_CMD_NAME);
        #[cfg(not(windows))]
        let user_cmd = bin_dir.join(PNPM_SHIM_SH_NAME);
        std::fs::write(&user_cmd, "#!/bin/sh\necho user command\n").unwrap();

        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        assert_eq!(
            std::fs::read_to_string(&user_cmd).unwrap(),
            "#!/bin/sh\necho user command\n"
        );
        let ownership = crate::service::cli::ownership::read_ownership(&bin_dir);
        assert!(
            ownership
                .diffs
                .iter()
                .any(|diff| diff.contains("owned by another program"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_shims_at_does_not_overwrite_modified_registered_shim() {
        // nosemgrep
        let dir = temp_dir("modified-write");
        let bin_dir = dir.join("bin");
        let paths = shim_paths_for(&dir.join("app"));
        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();
        #[cfg(windows)]
        let name = NPM_SHIM_CMD_NAME;
        #[cfg(not(windows))]
        let name = PNPM_SHIM_SH_NAME;
        let target = bin_dir.join(name);
        let original = std::fs::read_to_string(&target).unwrap();
        let edited = format!("{original}\n# user edit\n");
        std::fs::write(&target, &edited).unwrap();

        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), edited);
        let ownership = crate::service::cli::ownership::read_ownership(&bin_dir);
        assert!(
            ownership
                .diffs
                .iter()
                .any(|diff| diff.contains("modified after DSH created it"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ownership_commit_failure_restores_previous_shim_bytes() {
        use std::os::unix::fs::PermissionsExt;

        // nosemgrep
        let dir = temp_dir("ownership-commit-rollback");
        let bin_dir = dir.join("bin");
        let paths = shim_paths_for(&dir.join("app"));
        std::fs::create_dir_all(&bin_dir).unwrap();
        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();
        let target = bin_dir.join(PNPM_SHIM_SH_NAME);
        let before = std::fs::read(&target).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = write_registered_shim(
            &bin_dir,
            &target,
            "changed shim\n",
            PNPM_SHIM_SH_NAME,
            "pnpm",
            None,
        );

        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn remove_shims_preserves_unowned_dangling_symlink() {
        use std::os::unix::fs::symlink;

        // nosemgrep
        let dir = temp_dir("dangling-unowned");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let target = bin_dir.join(NODE_SHIM_SH_NAME);
        symlink(dir.join("missing-target"), &target).unwrap();

        remove_shims(&bin_dir).unwrap();

        assert!(
            std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let ownership = crate::service::cli::ownership::read_ownership(&bin_dir);
        assert!(
            ownership
                .diffs
                .iter()
                .any(|diff| diff.contains("dangling symlink"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_shims_at_reports_only_actually_generated_shims() {
        // nosemgrep
        let dir = temp_dir("write-report");
        let bin_dir = dir.join("bin");
        let mut paths = shim_paths_for(&dir.join("app"));
        paths.node_takeover = false;
        paths.npm_takeover = false;
        paths.pnpm_takeover = false;

        let written = write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        assert!(
            !written.iter().any(|name| name.contains("pnpm")),
            "{written:?}"
        );
        if cfg!(debug_assertions) {
            assert!(written.is_empty(), "{written:?}");
        }
        #[cfg(windows)]
        {
            assert!(!bin_dir.join(PNPM_SHIM_CMD_NAME).exists());
            assert!(!bin_dir.join(PNPM_SHIM_PS1_NAME).exists());
        }
        #[cfg(not(windows))]
        assert!(!bin_dir.join(PNPM_SHIM_SH_NAME).exists());

        paths.pnpm_takeover = true;
        let written = write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();
        #[cfg(windows)]
        for expected in ["pnpm.cmd", "pnpm.ps1"] {
            assert!(written.iter().any(|name| name == expected), "{written:?}");
        }
        #[cfg(not(windows))]
        assert!(written.iter().any(|name| name == "pnpm"), "{written:?}");
        assert!(
            !written.iter().any(|name| name.starts_with("node") || name.starts_with("npm") || name.starts_with("npx")),
            "{written:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn internal_pnpm_shim_runs_bundled_when_takeover_is_off_and_proxy_is_broken() {
        // nosemgrep
        let dir = temp_dir("internal-shim-runtime");
        let root = dunce::canonicalize(&dir).unwrap_or(dir);
        let app_dir = root.join("Deepseek Harness Desktop");
        let user_bin = root.join("deepseek-harness").join("bin");
        let mut paths = shim_paths_for(&app_dir);
        paths.node_takeover = false;
        paths.npm_takeover = false;
        paths.pnpm_takeover = false;

        let written = write_shims_at(&user_bin, &paths, &root.join("home")).unwrap();
        assert!(
            !written.iter().any(|name| name.contains("pnpm")),
            "takeover-off user shims must not include pnpm: {written:?}"
        );

        let bundled = app_dir
            .join("dependencies")
            .join("pnpm")
            .join("bin")
            .join("pnpm.cjs");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, "// bundled pnpm fixture").unwrap();

        #[cfg(windows)]
        let fake_node = app_dir.join("fake node.cmd");
        #[cfg(unix)]
        let fake_node = app_dir.join("fake node");
        let nvm_dir = root.join("Author Software").join("nvm").join(".shim");
        std::fs::create_dir_all(&nvm_dir).unwrap();
        #[cfg(windows)]
        let nvm_proxy = nvm_dir.join("pnpm.cmd");
        #[cfg(unix)]
        let nvm_proxy = nvm_dir.join("pnpm");
        #[cfg(windows)]
        {
            std::fs::write(
                &fake_node,
                "@echo off\r\necho FAKE_NODE %*\r\nexit /b 0\r\n",
            )
            .unwrap();
            std::fs::write(
                &nvm_proxy,
                "@echo off\r\necho NVM_PROXY_RAN %*\r\nexit /b 1\r\n",
            )
            .unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &fake_node,
                "#!/bin/sh\nprintf 'FAKE_NODE'\nfor arg in \"$@\"; do printf ' [%s]' \"$arg\"; done\nprintf '\\n'\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake_node, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(
                &nvm_proxy,
                "#!/bin/sh\nprintf 'NVM_PROXY_RAN %s\\n' \"$*\"\nexit 1\n",
            )
            .unwrap();
            std::fs::set_permissions(&nvm_proxy, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        paths.node_bin = fake_node.clone();
        paths.pnpm_bin = bundled.clone();
        paths.pnpm_cli = None;
        paths.pnpm_native = false;
        paths.tool_node = None;
        paths.user_node = None;
        paths.system_ca = false;
        let internal_dir = user_bin.join(super::super::super::INTERNAL_PNPM_SHIM_DIR_NAME);
        let internal_written = write_internal_pnpm_shim_at(&internal_dir, &paths).unwrap();
        assert!(
            internal_written.iter().any(|name| name.contains("pnpm")),
            "{internal_written:?}"
        );
        #[cfg(windows)]
        assert!(internal_dir.join(PNPM_SHIM_CMD_NAME).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let internal_shim = internal_dir.join(PNPM_SHIM_SH_NAME);
            assert!(internal_shim.is_file());
            assert_ne!(
                std::fs::metadata(&internal_shim)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o111,
                0,
                "internal pnpm shim must be executable before replacement"
            );
        }

        #[cfg(windows)]
        let system32 = {
            let system_root =
                std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
            PathBuf::from(system_root).join("System32")
        };
        #[cfg(windows)]
        let path_env = std::env::join_paths([
            internal_dir.as_path(),
            user_bin.as_path(),
            nvm_dir.as_path(),
            system32.as_path(),
        ])
        .unwrap();
        #[cfg(unix)]
        let path_env = std::env::join_paths([
            internal_dir.as_path(),
            user_bin.as_path(),
            nvm_dir.as_path(),
            Path::new("/usr/bin"),
            Path::new("/bin"),
        ])
        .unwrap();

        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new(system32.join("cmd.exe"));
            command.args(["/D", "/C", "pnpm", "add", "with space"]);
            command
        };
        #[cfg(unix)]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "pnpm add 'with space'"]);
            command
        };
        command
            .env("PATH", path_env)
            .env("DSH_NODE", &fake_node)
            .env("DSH_PNPM_BIN", &bundled)
            .env("DSH_PREFER_BUNDLED_PNPM", "1")
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("DSH_TOOLCHAIN_PNPM_CLI", &nvm_proxy)
            .env("DSH_TOOLCHAIN_PNPM_NATIVE", "1")
            .env("DSH_PNPM", &nvm_proxy);
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");

        assert!(output.status.success(), "{combined}");
        assert!(combined.contains("FAKE_NODE"), "{combined}");
        assert!(
            combined.contains(&bundled.to_string_lossy().to_string()),
            "{combined}"
        );
        assert!(combined.contains("with space"), "{combined}");
        assert!(!combined.contains("NVM_PROXY_RAN"), "{combined}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn has_temp_shim_files(dir: &Path) -> bool {
        fs::read_dir(dir)
            .map(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".tmp")
                })
            })
            .unwrap_or(false)
    }

    #[test]
    fn failed_atomic_shim_write_preserves_existing_target_and_removes_temp_file() {
        // nosemgrep
        let dir = temp_dir("atomic-preserve");
        let target = dir.join("pnpm.cmd");
        fs::write(&target, b"old shim content").unwrap();

        let error = write_shim_file_atomic_with(&target, |temp| {
            fs::write(temp, b"partial")?;
            Err(std::io::Error::other("injected write failure"))
        })
        .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert_eq!(fs::read(&target).unwrap(), b"old shim content");
        assert!(!has_temp_shim_files(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_first_atomic_shim_write_leaves_no_foreign_target_and_retry_succeeds() {
        // nosemgrep
        let dir = temp_dir("atomic-first-failure");
        let target = dir.join("pnpm.cmd");

        write_shim_file_atomic_with(&target, |temp| {
            fs::write(temp, b"partial")?;
            Err(std::io::Error::other("injected write failure"))
        })
        .unwrap_err();

        assert!(!target.exists());
        assert!(!has_temp_shim_files(&dir));

        write_shim_file_atomic(&target, b"fresh shim").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"fresh shim");
        assert!(!has_temp_shim_files(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_atomic_shim_replace_keeps_existing_target_and_removes_temp_file() {
        // nosemgrep
        let dir = temp_dir("atomic-replace-failure");
        let target = dir.join("target-directory");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"existing").unwrap();

        write_shim_file_atomic(&target, b"new shim").unwrap_err();

        assert!(target.is_dir());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"existing");
        assert!(!has_temp_shim_files(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_shim_write_installs_executable_permissions_before_replace() {
        use std::os::unix::fs::PermissionsExt;

        // nosemgrep
        let dir = temp_dir("atomic-exec-mode");
        let target = dir.join("pnpm");
        std::fs::write(&target, b"old shim").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();

        write_shim_file_atomic(&target, b"new shim").unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new shim");
        assert_eq!(
            std::fs::metadata(&target)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert!(!has_temp_shim_files(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_shims_at_marks_all_generated_unix_shims_executable() {
        use std::os::unix::fs::PermissionsExt;

        // nosemgrep
        let dir = temp_dir("unix-exec-shims");
        let bin_dir = dir.join("bin");
        let mut paths = shim_paths_for(&dir.join("app"));
        paths.node_takeover = true;
        paths.pnpm_takeover = true;

        let written = write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();

        assert!(written.iter().any(|name| name == "pnpm"), "{written:?}");
        for name in written {
            let mode = std::fs::metadata(bin_dir.join(&name))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "{name} must be executable: {mode:o}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trusted_public_pnpm_shim_dir_requires_generated_pnpm_shims() {
        // nosemgrep
        let dir = temp_dir("trusted-public-pnpm");
        let bin_dir = dir.join("bin");
        assert!(!trusted_pnpm_shim_dir(&bin_dir));

        let mut paths = shim_paths_for(&dir.join("app"));
        paths.node_takeover = false;
        paths.npm_takeover = false;
        paths.pnpm_takeover = true;
        write_shims_at(&bin_dir, &paths, &dir.join("home")).unwrap();
        assert!(trusted_pnpm_shim_dir(&bin_dir));

        #[cfg(windows)]
        let name = PNPM_SHIM_CMD_NAME;
        #[cfg(not(windows))]
        let name = PNPM_SHIM_SH_NAME;
        std::fs::write(bin_dir.join(name), "user supplied pnpm command\n").unwrap();
        assert!(!trusted_pnpm_shim_dir(&bin_dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
