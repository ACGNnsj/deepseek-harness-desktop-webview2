use std::path::Path;


/// 解码子进程输出的一行。
///
/// 中文 Windows 下子进程（cmd.exe、python MCP 服务器等）按 ANSI 代码页输出 GBK，
/// 图省事的 `from_utf8_lossy` 会把 `系统找不到指定的路径。` 解成
/// `ϵͳ�Ҳ���ָ����·����`——日志里认不出原话。这里先严格 UTF-8，失败再按 ANSI
/// 代码页解码，仍失败才回落 lossy。
///
/// 任何情况下都不能中断读取：管道读端一关，dsh 主进程写 stderr 就收到 EPIPE
/// 并静默退出（见 `service/workflow/utils::drain_subprocess_output`）。
/// 单行子进程输出保留上限（字节）：超出部分仍会排空到换行符以保持管道畅通、避免 EPIPE，
/// 但不再继续往堆里追加，防止无换行的巨型输出撑爆内存。
pub const MAX_PROCESS_LINE_BYTES: usize = 256 * 1024;

/// 从 `BufRead` 读取一行到 `buf`（包含行尾 `\n`，如有），最多保留 `max_bytes` 字节。
///
/// 若单行超过 `max_bytes`，继续消耗并丢弃剩余字节直到 `\n` 或 EOF，确保不关闭管道读端
/// 也不把截断后的残片误当作下一行。返回值语义与 `BufRead::read_until` 一致：`Ok(0)` 表示 EOF。
pub fn read_bounded_line<R: std::io::BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = match reader.fill_buf() {
            Ok(slice) => slice,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            return Ok(total);
        }
        let (consume, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining > 0 {
            let take = consume.min(remaining);
            buf.extend_from_slice(&available[..take]);
        }
        reader.consume(consume);
        total = total.saturating_add(consume);
        if found_newline {
            return Ok(total);
        }
    }
}

pub fn decode_process_line(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    #[cfg(windows)]
    if let Some(text) = decode_multibyte(bytes, windows_sys::Win32::Globalization::CP_ACP) {
        return text;
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
pub(crate) use dsh_cli_shim::windows::decode_multibyte;
#[cfg(all(windows, test))]
pub(crate) use dsh_cli_shim::windows::{encode_multibyte, short_path};

/// issue #1064：AppImage 的 `$APPDIR` 旧库经 `LD_LIBRARY_PATH` 置顶后，会随环境
/// 泄漏给子进程；子进程里的宿主二进制（目录选择器、git/pnpm）于是绑定到镜像内
/// 更旧的版本符号集，出现 `no version information available`、
/// `version 'NSSUTIL_3.108' not found`、`OPENSSL_3.5.0 not found`（#1299/#1407）
/// 一类的加载失败。这里把位于 `$APPDIR` 之下的条目从库搜索路径中剔除。
#[cfg(target_os = "linux")]
pub(crate) fn child_library_path(
    appdir: Option<&std::ffi::OsStr>,
    library_path: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt;

    let library_path = library_path?;
    let Some(appdir) = appdir.filter(|path| !path.is_empty()) else {
        return Some(library_path.to_os_string());
    };
    Some(
        std::env::join_paths(
            library_path
                .as_bytes()
                .split(|byte| matches!(*byte, b':' | b';'))
                .map(|path| Path::new(std::ffi::OsStr::from_bytes(path)))
                .filter(|path| !path.starts_with(Path::new(appdir))),
        )
        .expect("split Linux library paths contain no path separator"),
    )
}

/// issue #1531：AppImage 运行时把 `PYTHONHOME` / `PYTHONPATH` 指向挂载点，让镜像自带
/// 的 Python 生效。核心进程继承后再拉起外部应用（Kitty），对方的 Python 在
/// `Failed to import encodings` 上直接失败。这里只剔除指向 `$APPDIR` 内部或空值的
/// 条目：用户自配的 venv 与桌面端注入的条目原样保留，`$APPDIR` 缺省或为空（非
/// AppImage 运行）时整体不介入。
///
/// 返回 `None` 表示不改动该变量；`Some(None)` 表示从子进程环境里移除它。
pub(crate) fn appimage_python_env(
    appdir: Option<&std::ffi::OsStr>,
    name: &str,
    value: Option<&std::ffi::OsStr>,
) -> Option<Option<std::ffi::OsString>> {
    let appdir = appdir.filter(|path| !path.is_empty())?;
    let value = value?;
    if value.is_empty() {
        log::info!("{name} is empty, dropped for child processes");
        return Some(None);
    }
    let kept = std::env::join_paths(
        std::env::split_paths(value).filter(|path| !path.starts_with(Path::new(appdir))),
    )
    .expect("split path lists contain no path separator");
    if kept.is_empty() {
        log::info!("{name} resolved only inside $APPDIR, dropped for child processes");
        return Some(None);
    }
    if kept != value {
        log::info!(
            "{name} keeps only the entries outside $APPDIR: {}",
            kept.to_string_lossy()
        );
    }
    Some(Some(kept))
}

#[cfg(test)]
mod tests {
    use super::appimage_python_env;
    #[cfg(target_os = "linux")]
    use super::child_library_path;
    use super::decode_process_line;
    #[cfg(windows)]
    use super::{decode_multibyte, encode_multibyte, short_path};

    mod appimage_python {
        use super::appimage_python_env;
        use std::ffi::{OsStr, OsString};

        #[test]
        fn drops_home_pointing_into_the_mount() {
            assert_eq!(
                appimage_python_env(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    "PYTHONHOME",
                    Some(OsStr::new("/tmp/.mount_DSH/usr")),
                ),
                Some(None),
            );
        }

        #[test]
        fn drops_an_empty_value() {
            for value in ["", "/tmp/.mount_DSH/usr:/tmp/.mount_DSH/usr/lib"] {
                assert_eq!(
                    appimage_python_env(
                        Some(OsStr::new("/tmp/.mount_DSH")),
                        "PYTHONPATH",
                        Some(OsStr::new(value)),
                    ),
                    Some(None),
                    "{value}",
                );
            }
        }

        /// 多条目列表按平台分隔符拆分，只有 Linux 的 `:` 语义能表达 AppImage 现场。
        #[cfg(target_os = "linux")]
        #[test]
        fn keeps_user_paths_while_dropping_mount_entries() {
            assert_eq!(
                appimage_python_env(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    "PYTHONPATH",
                    Some(OsStr::new(
                        "/home/u/venv/lib:/tmp/.mount_DSH/usr/lib/python:relative/site",
                    )),
                ),
                Some(Some(OsString::from("/home/u/venv/lib:relative/site"))),
            );
            assert_eq!(
                appimage_python_env(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    "PYTHONPATH",
                    Some(OsStr::new("/tmp/.mount_DSH-other/lib")),
                ),
                Some(Some(OsString::from("/tmp/.mount_DSH-other/lib"))),
            );
        }

        #[test]
        fn keeps_sibling_directories_sharing_the_mount_prefix() {
            assert_eq!(
                appimage_python_env(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    "PYTHONHOME",
                    Some(OsStr::new("/tmp/.mount_DSH-other/lib")),
                ),
                Some(Some(OsString::from("/tmp/.mount_DSH-other/lib"))),
            );
        }

        /// 路径必须原样往返，非 UTF-8 字节不能被解码改写（Linux 上才可能出现）。
        #[cfg(target_os = "linux")]
        #[test]
        fn keeps_non_utf8_user_entries() {
            use std::os::unix::ffi::{OsStrExt, OsStringExt};
            assert_eq!(
                appimage_python_env(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    "PYTHONPATH",
                    Some(std::ffi::OsStr::from_bytes(
                        b"/opt/\xff/lib:/tmp/.mount_DSH/usr/lib",
                    )),
                ),
                Some(Some(OsString::from_vec(b"/opt/\xff/lib".to_vec()))),
            );
        }

        #[test]
        fn ignores_runs_outside_an_appimage() {
            for appdir in [None, Some(OsStr::new(""))] {
                for value in [None, Some(OsStr::new("/tmp/.mount_DSH/usr"))] {
                    assert_eq!(
                        appimage_python_env(appdir, "PYTHONHOME", value),
                        None,
                        "{appdir:?} {value:?}",
                    );
                }
            }
        }

        #[test]
        fn ignores_an_unset_value() {
            assert_eq!(
                appimage_python_env(Some(OsStr::new("/tmp/.mount_DSH")), "PYTHONHOME", None),
                None,
            );
        }
    }

    #[cfg(target_os = "linux")]
    mod appimage_library_path {
        use super::child_library_path;
        use std::ffi::{OsStr, OsString};
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        #[test]
        fn removes_only_appimage_library_directories() {
            assert_eq!(
                child_library_path(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    Some(OsStr::new("/opt/custom/lib:/tmp/.mount_DSH/usr/lib:/tmp/.mount_DSH:/tmp/.mount_DSH-other/lib:")),
                ),
                Some(OsString::from("/opt/custom/lib:/tmp/.mount_DSH-other/lib:")),
            );
        }

        #[test]
        fn filters_semicolon_and_mixed_library_path_separators() {
            for path in [
                "/opt/custom/lib;/tmp/.mount_DSH/usr/lib",
                "/tmp/.mount_DSH/usr/lib;/opt/custom/lib",
                "/tmp/.mount_DSH/usr/lib:/opt/custom/lib;/tmp/.mount_DSH/usr/lib64",
            ] {
                assert_eq!(
                    child_library_path(Some(OsStr::new("/tmp/.mount_DSH")), Some(OsStr::new(path))),
                    Some(OsString::from("/opt/custom/lib")),
                    "{path}",
                );
            }
        }

        #[test]
        fn retains_empty_components_and_loader_tokens() {
            assert_eq!(
                child_library_path(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    Some(OsStr::new(";/tmp/.mount_DSH/usr/lib;;$ORIGIN/$LIB:;")),
                ),
                Some(OsString::from("::$ORIGIN/$LIB::")),
            );
        }

        #[test]
        fn filters_non_utf8_appimage_paths_without_removing_siblings() {
            assert_eq!(
                child_library_path(
                    Some(OsStr::from_bytes(b"/tmp/.mount_\xff")),
                    Some(OsStr::from_bytes(
                        b"/tmp/.mount_\xff/usr/lib;/opt/\xfe/lib:/tmp/.mount_\xff-other/lib"
                    )),
                ),
                Some(OsString::from_vec(
                    b"/opt/\xfe/lib:/tmp/.mount_\xff-other/lib".to_vec()
                )),
            );
        }

        #[test]
        fn preserves_library_path_without_an_appimage_directory() {
            let path = Some(OsStr::new("/opt/custom/lib"));
            assert_eq!(
                child_library_path(None, path),
                Some(OsString::from("/opt/custom/lib"))
            );
            assert_eq!(
                child_library_path(Some(OsStr::new("")), path),
                Some(OsString::from("/opt/custom/lib"))
            );
        }

        #[test]
        fn preserves_an_unset_library_path() {
            assert_eq!(
                child_library_path(Some(OsStr::new("/tmp/.mount_DSH")), None),
                None
            );
        }

        #[test]
        fn clears_a_library_path_containing_only_appimage_directories() {
            for path in [
                "/tmp/.mount_DSH/usr/lib",
                "/tmp/.mount_DSH/usr/lib;/tmp/.mount_DSH/usr/lib64",
                "",
            ] {
                assert_eq!(
                    child_library_path(Some(OsStr::new("/tmp/.mount_DSH")), Some(OsStr::new(path))),
                    Some(OsString::new()),
                    "{path}",
                );
            }
        }

        #[test]
        fn preserves_non_utf8_user_library_paths() {
            assert_eq!(
                child_library_path(
                    Some(OsStr::new("/tmp/.mount_DSH")),
                    Some(OsStr::from_bytes(b"/opt/\xff/lib:/tmp/.mount_DSH/usr/lib"))
                ),
                Some(OsString::from_vec(b"/opt/\xff/lib".to_vec())),
            );
        }
    }

    #[test]
    fn keeps_valid_utf8_untouched() {
        let text = "系统找不到指定的路径。";
        assert_eq!(decode_process_line(text.as_bytes()), text);
    }

    #[test]
    fn invalid_bytes_still_produce_a_line() {
        assert!(!decode_process_line(&[0xFF, 0xFE, 0x80]).is_empty());
    }

    /// GBK 字节按显式 936 解码，与 runner 自身的 ANSI 代码页无关。
    #[cfg(windows)]
    #[test]
    fn decodes_gbk_with_an_explicit_codepage() {
        let gbk = [
            0xCF, 0xB5, 0xCD, 0xB3, 0xD5, 0xD2, 0xB2, 0xBB, 0xB5, 0xBD, 0xD6, 0xB8, 0xB6, 0xA8,
            0xB5, 0xC4, 0xC2, 0xB7, 0xBE, 0xB6, 0xA1, 0xA3,
        ];
        assert_eq!(
            decode_multibyte(&gbk, 936).as_deref(),
            Some("系统找不到指定的路径。")
        );
    }

    #[cfg(windows)]
    #[test]
    fn encodes_back_to_the_same_codepage_bytes() {
        let text = "系统找不到指定的路径。";
        let gbk = encode_multibyte(text, 936).expect("gbk");
        assert!(!gbk.is_ascii());
        assert_eq!(decode_multibyte(&gbk, 936).as_deref(), Some(text));
        // UTF-8 代码页不看 `lpUsedDefaultChar`，直接给出等价字节。
        assert_eq!(
            encode_multibyte(text, 65001).as_deref(),
            Some(text.as_bytes())
        );
    }

    /// 该代码页表示不了的字符必须报 `None`，不能靠「近似字符」蒙混过关。
    #[cfg(windows)]
    #[test]
    fn rejects_characters_outside_the_codepage() {
        assert_eq!(encode_multibyte("小蔡", 437), None);
    }

    /// 短名只在路径存在且卷上保留 8dot3 时才有；拿不到时调用方按 `is_ascii` 拒绝。
    #[cfg(windows)]
    #[test]
    fn short_path_resolves_existing_paths() {
        let temp = std::env::temp_dir();
        let short = short_path(&temp).expect("temp dir always resolves");
        assert!(short.exists());
    }
}
