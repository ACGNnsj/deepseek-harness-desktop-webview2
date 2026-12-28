use std::fs;
use std::io::{BufWriter, Cursor, Write, copy};
use std::path::Path;
use std::time::Duration;

/// 解压产物条目统计：发布前用它核对归档是否完整落盘。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractedEntries {
    pub files: usize,
    pub dirs: usize,
}

impl ExtractedEntries {
    pub fn total(&self) -> usize {
        self.files + self.dirs
    }
}



/// 解压结果：归档声明的条目数、落盘条目数与是否为归档文件。
pub struct ExtractResult {
    pub written: ExtractedEntries,
    pub is_archive: bool,
}

/// 解压归档到 `dest`（暂存目录），完成后核对落盘条目数；非归档文件直接写入。
///
/// 整个函数在阻塞线程池执行：不再逐文件发 IPC 进度（调用方在完成后统一发
/// 100%），也不再对落盘树做第二遍遍历——解压循环本身已记录实际写入的条目数。
pub fn extract_entries(name: &str, buffer: &[u8], dest: &Path) -> Result<ExtractResult, String> {
    let pure_name = name.split('?').next().unwrap_or(name).to_lowercase();
    let is_tgz = pure_name.ends_with(".tar.gz") || pure_name.ends_with(".tgz");
    let is_zip = pure_name.ends_with(".zip");
    log::debug!("File type: tgz={}, zip={}", is_tgz, is_zip);
    if !is_tgz && !is_zip {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                log::error!("Failed to create parent directory: {}", e);
                e.to_string()
            })?;
        }
        fs::write(dest, buffer).map_err(|e| {
            log::error!("Failed to write file: {}", e);
            e.to_string()
        })?;
        return Ok(ExtractResult {
            written: ExtractedEntries::default(),
            is_archive: false,
        });
    }
    fs::create_dir_all(dest).map_err(|e| {
        log::error!("Failed to create destination directory: {}", e);
        e.to_string()
    })?;
    let written = if is_tgz {
        extract_tgz(buffer, dest)?
    } else {
        extract_zip(buffer, dest)?
    };
    Ok(ExtractResult {
        written,
        is_archive: true,
    })
}

/// 核对解压产物与归档声明的条目数：文件数必须严格相等，目录数只做下界比较。
///
/// 文件条目会顺带建出归档里没显式记录的父目录，落盘目录数因此可能多于归档的
/// 目录条目数；文件数则一一对应，少一个就说明树被挖空了（issue #1610）。
/// 路径穿越条目一律不写盘，出现即视为归档不可信。
fn verify_extracted(
    written: ExtractedEntries,
    declared: ExtractedEntries,
    skipped: usize,
) -> Result<ExtractedEntries, String> {
    if skipped == 0 && written.files == declared.files && written.dirs >= declared.dirs {
        return Ok(written);
    }
    let message = format!(
        "EXTRACT_INCOMPLETE: archive declares {} files and {} directories, {} files and {} directories landed on disk, {} entries skipped",
        declared.files, declared.dirs, written.files, written.dirs, skipped
    );
    log::error!("{message}");
    Err(message)
}

/// 创建文件，Windows 上文件被其他进程短暂占用（杀软扫描、残留进程）时自动重试
///
/// os error 32 = ERROR_SHARING_VIOLATION（文件被占用），os error 5 = 访问被拒绝，
/// 这两类错误通常是瞬时的，等待锁释放后重试即可成功。
fn create_file_with_retry(outpath: &Path) -> Result<fs::File, String> {
    const MAX_ATTEMPTS: u32 = 40;
    const RETRY_DELAY: Duration = Duration::from_millis(250);

    for attempt in 1..=MAX_ATTEMPTS {
        match fs::File::create(outpath) {
            Ok(file) => return Ok(file),
            Err(e) if matches!(e.raw_os_error(), Some(32 | 5)) => {
                log::warn!(
                    "File {:?} is locked by another process (attempt {}/{})",
                    outpath,
                    attempt,
                    MAX_ATTEMPTS
                );
                std::thread::sleep(RETRY_DELAY);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "File {:?} is still locked after {} attempts",
        outpath, MAX_ATTEMPTS
    ))
}

/// 解压 ZIP 文件到指定目录
fn extract_zip(buffer: &[u8], dest: &Path) -> Result<ExtractedEntries, String> {
    log::debug!("Starting ZIP extraction to: {:?}", dest);
    let mut archive = zip::ZipArchive::new(Cursor::new(buffer)).map_err(|e| {
        log::error!("Invalid ZIP format: {}", e);
        format!("Invalid ZIP format: {}", e)
    })?;

    let total_files = archive.len();
    log::debug!("ZIP file contains {} files", total_files);

    let mut declared = ExtractedEntries::default();
    let mut written = ExtractedEntries::default();
    let mut skipped = 0usize;

    for i in 0..total_files {
        // 1. 获取当前文件
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;

        // 2. 获取并清理输出路径（防止路径穿越漏洞）
        let outpath = match file.enclosed_name() {
            Some(path) => dest.join(path),
            None => {
                skipped += 1;
                continue;
            }
        };
        if file.is_dir() {
            declared.dirs += 1;
        } else {
            declared.files += 1;
        }

        // 3. 处理目录或文件
        if file.is_dir() {
            fs::create_dir_all(&outpath).map_err(|e| {
                log::error!("Failed to create directory {:?}: {}", outpath, e);
                e.to_string()
            })?;
            written.dirs += 1;
        } else {
            // 无条件创建所有父目录（避免竞态条件和路径问题）
            if let Some(p) = outpath.parent() {
                fs::create_dir_all(p).map_err(|e| {
                    log::error!(
                        "Failed to create parent directory {:?}: {} (file: {:?})",
                        p,
                        e,
                        outpath
                    );
                    format!("Failed to create parent directory {:?}: {}", p, e)
                })?;
            }
            let outfile = create_file_with_retry(&outpath).map_err(|e| {
                log::error!(
                    "Failed to create file {:?}: {} (parent exists: {})",
                    outpath,
                    e,
                    outpath.parent().map(|p| p.exists()).unwrap_or(false)
                );
                format!("Failed to create file {:?}: {}", outpath, e)
            })?;
            let mut outfile = BufWriter::new(outfile);
            copy(&mut file, &mut outfile).map_err(|e| {
                log::error!("Failed to copy file {:?}: {}", outpath, e);
                e.to_string()
            })?;
            outfile.flush().map_err(|e| {
                log::error!("Failed to flush file {:?}: {}", outpath, e);
                e.to_string()
            })?;
            written.files += 1;
        }

        // 设置权限（仅限 Unix 系统可选）
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = file.unix_mode() {
                fs::set_permissions(&outpath, fs::Permissions::from_mode(mode)).ok();
            }
        }
    }

    log::info!("ZIP extraction completed, {} entries", total_files);
    verify_extracted(written, declared, skipped)
}

/// 解压 TGZ 文件到指定目录
fn extract_tgz(buffer: &[u8], dest: &Path) -> Result<ExtractedEntries, String> {
    log::debug!("Starting TGZ extraction to: {:?}", dest);
    use flate2::read::GzDecoder;
    use tar::Archive;

    let tar_gz = GzDecoder::new(Cursor::new(buffer));
    let mut archive = Archive::new(tar_gz);

    // 使用 entries() 替代 unpack() 以便手动控制
    let entries = archive.entries().map_err(|e| {
        log::error!("Failed to read TGZ entries: {}", e);
        e.to_string()
    })?;

    let mut declared = ExtractedEntries::default();
    let mut written = ExtractedEntries::default();
    let mut skipped = 0usize;
    for entry_result in entries {
        let mut entry = entry_result.map_err(|e| {
            log::error!("Failed to read TGZ entry: {}", e);
            e.to_string()
        })?;
        let path = entry.path().map(|p| p.to_path_buf()).map_err(|e| {
            log::error!("Failed to get entry path: {}", e);
            e.to_string()
        })?;

        let is_dir = entry.header().entry_type().is_dir();
        if is_dir {
            declared.dirs += 1;
        } else {
            declared.files += 1;
        }
        let unpacked = entry.unpack_in(dest).map_err(|e| {
            log::error!("Failed to unpack entry {:?}: {}", path, e);
            e.to_string()
        })?;
        if unpacked {
            if is_dir {
                written.dirs += 1;
            } else {
                written.files += 1;
            }
        } else {
            log::warn!("Skipped TGZ entry outside destination: {:?}", path);
            skipped += 1;
        }
    }
    log::info!("TGZ extraction completed");
    verify_extracted(written, declared, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_extracted_accepts_a_complete_tree() {
        let written = verify_extracted(
            ExtractedEntries { files: 2, dirs: 2 },
            ExtractedEntries { files: 2, dirs: 2 },
            0,
        )
        .unwrap();
        assert_eq!(written, ExtractedEntries { files: 2, dirs: 2 });
        assert_eq!(written.total(), 4);
    }

    #[test]
    fn verify_extracted_rejects_a_tree_missing_files() {
        let error = verify_extracted(
            ExtractedEntries { files: 1, dirs: 2 },
            ExtractedEntries { files: 2, dirs: 2 },
            0,
        )
        .unwrap_err();
        assert!(error.starts_with("EXTRACT_INCOMPLETE:"), "{error}");
    }

    #[test]
    fn verify_extracted_rejects_skipped_entries() {
        let error = verify_extracted(
            ExtractedEntries { files: 1, dirs: 0 },
            ExtractedEntries { files: 1, dirs: 0 },
            1,
        )
        .unwrap_err();
        assert!(error.starts_with("EXTRACT_INCOMPLETE:"), "{error}");
        assert!(error.contains("1 entries skipped"), "{error}");
    }

    #[test]
    fn verify_extracted_tolerates_implicit_parent_directories() {
        let written = verify_extracted(
            ExtractedEntries { files: 1, dirs: 2 },
            ExtractedEntries { files: 1, dirs: 0 },
            0,
        )
        .unwrap();
        assert_eq!(written.files, 1);
        assert_eq!(written.dirs, 2);
    }
}
