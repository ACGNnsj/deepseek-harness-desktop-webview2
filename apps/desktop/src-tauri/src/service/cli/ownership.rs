    update_ownership(bin_dir, |file| {
        file.version = 1;
        file.bin_dir = bin_dir.to_string_lossy().into_owned();
        file.last_applied_at = Some(now.clone());
        file.revoked = false;
        file.shims.insert(
            name.to_string(),
            ShimRecord {
                sha256: sha256_hex(content),
                tool: tool.to_string(),
                target: target.map(|path| path.to_string_lossy().into_owned()),
                updated_at: now,
            },
        );
    })
}

pub fn clear_shim_record(bin_dir: &Path, name: &str) -> Result<(), String> {
    update_ownership(bin_dir, |file| {
        if file.shims.remove(name).is_some() {
            file.last_applied_at = Some(now_rfc3339());
        }
    })
}

pub fn mark_path_registration(
    bin_dir: &Path,
    entry: Option<&str>,
    registered: bool,
) -> Result<(), String> {
    update_ownership(bin_dir, |file| {
        file.version = 1;
        file.bin_dir = bin_dir.to_string_lossy().into_owned();
        file.path_registered = registered;
        file.path_entry = entry.map(str::to_string);
        file.last_applied_at = Some(now_rfc3339());
        if registered {
            file.revoked = false;
        }
    })
}

pub fn record_diff(bin_dir: &Path, diff: String) {
    if let Err(error) = update_ownership(bin_dir, |file| {
        if !file.diffs.contains(&diff) {
            file.diffs.push(diff);
        }
    }) {
        log::warn!("failed to record CLI ownership diff: {error}");
    }
}

pub fn clear_diffs(bin_dir: &Path) {
    if let Err(error) = update_ownership(bin_dir, |file| {
        file.diffs.clear();
    }) {
        log::warn!("failed to clear CLI ownership diffs: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{read_ownership, record_diff};

    #[test]
    fn concurrent_diff_updates_do_not_lose_records() {
        let dir = std::env::temp_dir().join(format!(
            "dsh-ownership-concurrent-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let handles: Vec<_> = (0..4)
            .map(|index| {
                let bin_dir = bin_dir.clone();
                std::thread::spawn(move || record_diff(&bin_dir, format!("diff-{index}")))
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let ownership = read_ownership(&bin_dir);
        assert_eq!(ownership.diffs.len(), 4);
        assert!(ownership.diffs.contains(&"diff-0".to_string()));
        assert!(ownership.diffs.contains(&"diff-3".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
