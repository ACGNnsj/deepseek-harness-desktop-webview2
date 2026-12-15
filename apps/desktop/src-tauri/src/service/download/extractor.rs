        // 3. 打印进度和当前文件名（格式：Extract 路径/文件）
        let relative_path = outpath
            .strip_prefix(dest)
            .ok()
            .and_then(|p| p.to_str())
            .map(|s| s.replace('\\', "/"))
            .unwrap_or_else(|| {
                outpath
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
        let progress_pct = ((i + 1) as f64 / total_files as f64) * 100.0;
        tracker.update(
            progress_pct,
            format!("Extracted {progress_pct:.1}%"),
            format!("Extract {}", relative_path),
        );

        // 4. 处理目录或文件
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
    for entry_result in entries {
        let mut entry = entry_result.map_err(|e| {
            log::error!("Failed to read TGZ entry: {}", e);
            e.to_string()
        })?;
        let path = entry.path().map(|p| p.to_path_buf()).map_err(|e| {
            log::error!("Failed to get entry path: {}", e);
            e.to_string()
        })?;

        // 打印当前解压的文件名（格式：Extract 路径/文件）
        // -1.0 表示未知进度(让前端持续增加)
        let relative_path = path.to_string_lossy().replace('\\', "/");
        // 对于 TGZ，由于无法提前知道文件总数，使用文件计数来估算进度
        let estimated_pct = (file_count as f64 / (file_count + 1) as f64) * 100.0;
        tracker.update(
            -1.0,
            format!("Extracted {estimated_pct:.1}%"),
            format!("Extract {}", relative_path),
        );

        // 执行解压
        entry.unpack_in(dest).map_err(|e| {
            log::error!("Failed to unpack entry {:?}: {}", path, e);
            e.to_string()
        })?;
        if is_dir {
            written.dirs += 1;
        } else {
            written.files += 1;
        }
    }
    log::info!("TGZ extraction completed");
    verify_extracted(written, declared, 0)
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
