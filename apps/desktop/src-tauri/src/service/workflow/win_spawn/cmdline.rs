use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

pub(super) const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;
pub(super) const PE_SUBSYSTEM_OFFSET: usize = 4 + 20 + 68;

/// 目标镜像是否需要自己那条隐藏控制台：只有控制台子系统镜像能通过
/// `CREATE_NEW_CONSOLE` 拿到它，GUI 镜像只会因此丢掉可继承的控制台。
pub(super) fn creates_own_console(program: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = File::open(program) else {
        return false;
    };
    let mut dos_header = [0u8; 0x40];
    if file.read_exact(&mut dos_header).is_err() || &dos_header[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([
        dos_header[0x3C],
        dos_header[0x3D],
        dos_header[0x3E],
        dos_header[0x3F],
    ]);
    if file.seek(SeekFrom::Start(u64::from(pe_offset))).is_err() {
        return false;
    }
    let mut header = [0u8; PE_SUBSYSTEM_OFFSET + 2];
    if file.read_exact(&mut header).is_err() || &header[0..4] != b"PE\0\0" {
        return false;
    }
    u16::from_le_bytes([header[PE_SUBSYSTEM_OFFSET], header[PE_SUBSYSTEM_OFFSET + 1]])
        == IMAGE_SUBSYSTEM_WINDOWS_CUI
}

/// 构建完整的 Unicode 环境块（每个条目以 `\0` 结尾，整个块以额外 `\0` 结尾）
pub(super) fn build_env_block(extra: &HashMap<String, String>, remove: &[&str]) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    for (key, value) in extra {
        let key_os = OsString::from(key);
        // Windows 环境变量大小写不敏感：用户/系统环境里的键通常是 `Path` 而非
        // `PATH`，若按大小写敏感匹配会追加重复键，子进程（CreateProcessW 环境块）
        // 取到旧值。必须大小写不敏感匹配再替换。
        if let Some(entry) = vars
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(&key_os))
        {
            entry.1 = OsString::from(value);
        } else {
            vars.push((key_os, OsString::from(value)));
        }
    }

    vars.retain(|(key, _)| {
        !remove
            .iter()
            .any(|name| key.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
    });
    let mut block = Vec::new();
    for (key, value) in vars {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// 构建 CreateProcessW 命令行（遵循 MSVC 的引号转义规则）
pub(super) fn build_command_line(program: &Path, args: &[OsString]) -> Vec<u16> {
    let mut command = quote_arg(&program.as_os_str().to_string_lossy());
    for arg in args {
        command.push(' ');
        command.push_str(&quote_arg(&arg.to_string_lossy()));
    }
    let mut wide = command.encode_utf16().collect::<Vec<u16>>();
    wide.push(0);
    wide
}

/// 按 MSVC 规则为命令行参数加引号并转义反斜杠/双引号
pub(super) fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return arg.to_string();
    }

    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('\\');
                out.push('"');
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(c);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}
