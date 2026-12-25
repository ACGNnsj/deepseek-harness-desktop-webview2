use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_DOWNLOAD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn local_release(url: String) -> LatestRelease {
        LatestRelease {
            version: "99.0.0".into(),
            tag: "v99.0.0".into(),
            published_at: "2026-11-05T00:00:00Z".into(),
            url,
            asset_name: "installer.AppImage".into(),
            digest: None,
        }
    }

    async fn read_http_request<S: tokio::io::AsyncRead + Unpin>(socket: &mut S) {
        use tokio::io::AsyncReadExt;
        let mut request = [0; 4096];
        let read = socket.read(&mut request).await.unwrap();
        assert!(read > 0, "mock server received an empty request");
    }

    fn download_cache_files(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.file_name() != ".installer-download.lock"
                    && entry.path().extension().is_none_or(|ext| ext != "sha256")
            })
            .map(|entry| entry.path())
            .collect();
        files.sort();
        files
    }

    #[test]
    fn unreadable_digest_uses_the_cache_retry_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("installer.dmg");
        std::fs::write(digest_path(&path), [0xff; 64]).unwrap();
        let error = read_installer_digest(&path).unwrap_err();
        assert!(error.starts_with("UPDATE_CACHE_UNVERIFIED:"), "{error}");
    }

    #[test]
    fn download_sources_prefer_user_mirror_then_official() {
        let release = LatestRelease {
            version: "99.0.0".into(),
            tag: "v99.0.0".into(),
            published_at: "2026-11-05T00:00:00Z".into(),
            url: "https://github.com/ACGNnsj/deepseek-harness-desktop-webview2/releases/download/v99.0.0/installer.AppImage".into(),
            asset_name: "installer.AppImage".into(),
            digest: Some("sha256:abc".into()),
        };
        let urls = download_sources(&release, &["https://gh-proxy.org/".to_string()]);
        assert_eq!(
            urls[0],
            "https://gh-proxy.org/https://github.com/ACGNnsj/deepseek-harness-desktop-webview2/releases/download/v99.0.0/installer.AppImage"
        );
        assert_eq!(urls[1], release.url);
        assert!(urls.len() > 2, "内置镜像应排在官方直连之后");
    }

    #[test]
    fn download_sources_drop_user_mirror_without_digest() {
        let release = LatestRelease {
            version: "99.0.0".into(),
            tag: "v99.0.0".into(),
            published_at: "2026-11-05T00:00:00Z".into(),
            url: "https://github.com/ACGNnsj/deepseek-harness-desktop-webview2/releases/download/v99.0.0/installer.AppImage".into(),
            asset_name: "installer.AppImage".into(),
            digest: None,
        };
        let urls = download_sources(&release, &["https://gh-proxy.org/".to_string()]);
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0], release.url);
    }

    #[test]
    fn system_handoff_keeps_verified_bytes_when_cache_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("installer.dmg");
        std::fs::write(&path, b"abc").unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let staged = stage_verified_installer(&path, digest, root.path()).unwrap();
        std::fs::write(&path, b"changed").unwrap();

        assert_eq!(staged.extension().unwrap(), "dmg");
        assert_eq!(std::fs::read(&staged).unwrap(), b"abc");
        let error = stage_verified_installer(&path, digest, root.path()).unwrap_err();
        assert!(error.starts_with("UPDATE_CACHE_UNVERIFIED:"), "{error}");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn download_replaces_corrupt_cache_then_reuses_verified_bytes_offline() {
        use tokio::io::AsyncWriteExt;
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installer.AppImage");
        std::fs::write(&path, b"corrupt").unwrap();
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        write_installer_digest(&path, expected).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut release = local_release(format!(
            "http://{}/installer",
            listener.local_addr().unwrap()
        ));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let download_services = DownloadServices::default();
        download_installer(&download_services, &client, &release, &[], &path, |_| {})
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(read_installer_digest(&path).unwrap(), expected);
        assert!(cached_installer_is_ready(&path, Some(expected)));
        assert!(!cached_installer_is_ready(&path, Some(&"0".repeat(64))));
        release.url = "http://127.0.0.1:0".into();
        let download_services = DownloadServices::default();
        download_installer(&download_services, &client, &release, &[], &path, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn download_removes_stale_parts_without_touching_other_entries() {
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            use tokio::io::AsyncWriteExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let stale = dir.path().join(".installer-stale.part");
            std::fs::write(&stale, b"orphan").unwrap();
            for name in ["other.part", ".installer-notes.txt", "notes.txt"] {
                std::fs::write(dir.path().join(name), b"keep").unwrap();
            }
            let directory = dir.path().join(".installer-directory.part");
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("nested"), b"keep").unwrap();
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink("notes.txt", dir.path().join(".installer-link.part"))
                    .unwrap();
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let release = local_release(format!(
                "http://{}/installer",
                listener.local_addr().unwrap()
            ));
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                    )
                    .await
                    .unwrap();
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();

            let download_services = DownloadServices::default();
            download_installer(&download_services, &client, &release, &[], &path, |_| {})
                .await
                .unwrap();
            server.await.unwrap();

            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            assert!(!stale.exists());
            for name in [
                "other.part",
                ".installer-notes.txt",
                "notes.txt",
                ".installer-directory.part/nested",
            ] {
                assert_eq!(
                    std::fs::read(dir.path().join(name)).unwrap(),
                    b"keep",
                    "{name}"
                );
            }
            #[cfg(unix)]
            assert_eq!(
                std::fs::read_link(dir.path().join(".installer-link.part")).unwrap(),
                std::path::Path::new("notes.txt")
            );
        })
        .await
        .expect("stale installer cleanup regression timed out");
    }

    #[tokio::test]
    async fn download_waits_for_another_process_and_recovers_its_crash_leftover() {
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        const CHILD: &str = "DSH_TEST_INSTALLER_DOWNLOAD_CHILD";
        const URL: &str = "DSH_TEST_INSTALLER_DOWNLOAD_URL";
        const READY: &str = "INSTALLER_DOWNLOAD_PARTIAL_READY";
        if let Some(directory) = std::env::var_os(CHILD) {
            let path = PathBuf::from(directory).join("child.AppImage");
            let release = local_release(std::env::var(URL).unwrap());
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap();
            let download_services = DownloadServices::default();
            download_installer(&download_services, &client, &release, &[], &path, |_| {
                use std::io::Write;
                println!("{READY}");
                std::io::stdout().flush().unwrap();
            })
            .await
            .unwrap();
            return;
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/installer", listener.local_addr().unwrap());
            // nosemgrep
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "service::update::install::tests::tests::download_waits_for_another_process_and_recovers_its_crash_leftover", "--nocapture", "--test-threads=1"])
                .env(CHILD, dir.path())
                .env(URL, &url)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit())
                .kill_on_drop(true);
            #[cfg(windows)]
            command.creation_flags(0x08000000);
            let mut child = command.spawn().unwrap();
            let (mut first_socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut first_socket).await;
            first_socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc").await.unwrap();
            let mut output = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let line = output.next_line().await.unwrap().expect("child exited before writing partial installer");
                if line.contains(READY) {
                    break;
                }
            }
            let probe = std::fs::OpenOptions::new().read(true).write(true)
                .open(dir.path().join(".installer-download.lock")).unwrap();
            assert!(matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
            drop(probe);
            let partials = download_cache_files(dir.path());
            assert_eq!(partials.len(), 1);
            let partial = &partials[0];
            assert_eq!(std::fs::read(partial).unwrap(), b"abc");

            let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
            let release = local_release(url);
            let (polled, ready) = tokio::sync::oneshot::channel();
            let next = tokio::spawn({
                let path = path.clone();
                async move {
                    use std::future::Future;
                    let download_services = DownloadServices::default();
                    let future = download_installer(&download_services, &client, &release, &[],
                        &path, |_| {});
                    tokio::pin!(future);
                    let mut polled = Some(polled);
                    std::future::poll_fn(|cx| {
                        let result = future.as_mut().poll(cx);
                        if let Some(polled) = polled.take() {
                            let _ = polled.send(());
                        }
                        result
                    }).await
                }
            });
            ready.await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(200), listener.accept()).await.is_err());
            assert_eq!(std::fs::read(partial).unwrap(), b"abc");
            child.kill().await.unwrap();
            assert!(!child.wait().await.unwrap().success());
            drop(first_socket);

            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nxyz").await.unwrap();
            next.await.unwrap().unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"xyz");
            assert!(!partial.exists());
            assert!(!dir.path().join("child.AppImage").exists());
            assert_eq!(download_cache_files(dir.path()), vec![path]);
        }).await.expect("cross-process installer regression timed out");
    }

    #[tokio::test]
    async fn cancelled_lock_waiter_leaves_cache_untouched() {
        use std::future::Future;
        use tokio::io::AsyncWriteExt;
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let stale = dir.path().join(".installer-stale.part");
            std::fs::write(&stale, b"orphan").unwrap();
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.path().join(".installer-download.lock"))
                .unwrap();
            lock.try_lock().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let release = local_release(format!(
                "http://{}/installer",
                listener.local_addr().unwrap()
            ));
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let download_services = DownloadServices::default();
            let mut waiting = Box::pin(download_installer(&download_services, &client, &release,
                &[], &path, |_| {}));
            std::future::poll_fn(|cx| {
                assert!(waiting.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            assert_eq!(download_cache_files(dir.path()), vec![stale.clone()]);
            drop(waiting);
            drop(lock);
            assert!(
                tokio::time::timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(&stale).unwrap(), b"orphan");
            assert_eq!(download_cache_files(dir.path()), vec![stale.clone()]);

            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                    )
                    .await
                    .unwrap();
            });
            let download_services = DownloadServices::default();
            download_installer(&download_services, &client, &release, &[], &path, |_| {})
                .await
                .unwrap();
            server.await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            assert_eq!(download_cache_files(dir.path()), vec![path]);
        })
        .await
        .expect("cancelled installer lock wait regression timed out");
    }

    #[tokio::test]
    async fn concurrent_downloads_publish_one_complete_installer() {
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            use tokio::io::AsyncWriteExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let release = local_release(format!(
                "http://{}/installer",
                listener.local_addr().unwrap()
            ));
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let started = std::sync::Arc::new(tokio::sync::Notify::new());
            let first = tokio::spawn({
                let (client, release, path, started) = (
                    client.clone(),
                    release.clone(),
                    path.clone(),
                    started.clone(),
                );
                async move {
                    let download_services = DownloadServices::default();
                    download_installer(&download_services, &client, &release, &[], &path,
                        |_| started.notify_one()).await
                }
            });
            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), started.notified())
                .await
                .unwrap();
            let (polled, second_polled) = tokio::sync::oneshot::channel();
            let second = tokio::spawn({
                let path = path.clone();
                async move {
                    use std::future::Future;
                    let download_services = DownloadServices::default();
                    let future = download_installer(&download_services, &client, &release, &[],
                        &path, |_| {});
                    tokio::pin!(future);
                    let mut polled = Some(polled);
                    std::future::poll_fn(|cx| {
                        let result = future.as_mut().poll(cx);
                        if let Some(polled) = polled.take() {
                            let _ = polled.send(());
                        }
                        result
                    })
                    .await
                }
            });
            second_polled.await.unwrap();
            let duplicate =
                tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
            if duplicate.is_ok() {
                first.abort();
                second.abort();
            }
            assert!(
                duplicate.is_err(),
                "a second caller must reuse the in-flight installer download"
            );
            socket.write_all(b"def").await.unwrap();
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"abcdef");
            assert_eq!(download_cache_files(dir.path()), vec![path]);
        })
        .await
        .expect("installer regression timed out");
    }

    #[tokio::test]
    async fn cancelled_download_removes_partial_file() {
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            use tokio::io::AsyncWriteExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let release = local_release(format!(
                "http://{}/installer",
                listener.local_addr().unwrap()
            ));
            let started = std::sync::Arc::new(tokio::sync::Notify::new());
            let task = tokio::spawn({
                let (path, started) = (path.clone(), started.clone());
                async move {
                    let client = reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_secs(5))
                        .build()
                        .unwrap();
                    let download_services = DownloadServices::default();
                    download_installer(&download_services, &client, &release, &[], &path,
                        |_| started.notify_one()).await
                }
            });
            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), started.notified())
                .await
                .unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(!path.exists());
            assert!(download_cache_files(dir.path()).is_empty());
            std::fs::write(&path, b"complete").unwrap();
            write_installer_digest(&path, "eebbf6457e46a7f63acdf9b97390f790ba443d60cfa44b607da7e5c40aa1cc1d").unwrap();
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let release = local_release("http://127.0.0.1:1/unneeded".into());
            let download_services = DownloadServices::default();
            tokio::time::timeout(
                Duration::from_secs(5),
                download_installer(&download_services, &client, &release, &[], &path, |_| {}),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"complete");
        })
        .await
        .expect("installer regression timed out");
    }

    #[tokio::test]
    async fn failed_integrity_check_never_publishes_an_installer() {
        let _download = TEST_DOWNLOAD_LOCK.lock().await;
        tokio::time::timeout(Duration::from_secs(15), async {
            use tokio::io::AsyncWriteExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("installer.AppImage");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut release = local_release(format!(
                "http://{}/installer",
                listener.local_addr().unwrap()
            ));
            release.digest = Some("0".repeat(64));
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                    )
                    .await
                    .unwrap();
            });
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let download_services = DownloadServices::default();
            let result = download_installer(&download_services, &client, &release, &[], &path,
                |_| {}).await;
            server.await.unwrap();
            assert!(result.unwrap_err().contains("INTEGRITY_CHECK_FAILED:"));
            assert!(!path.exists());
            assert!(download_cache_files(dir.path()).is_empty());
        })
        .await
        .expect("installer regression timed out");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_instance_release_from_async_command_allows_a_new_instance() {
        use std::os::unix::process::CommandExt;

        const CHILD: &str = "DSH_TEST_APPIMAGE_INSTANCE_RELEASE";
        const VERIFIED: &str = "APPIMAGE_INSTANCE_RELEASE_VERIFIED";
        if std::env::var(CHILD).as_deref() == Ok("1") {
            use tauri::test::{mock_builder, mock_context, noop_assets};

            fn has_owner(identifier: &str) -> bool {
                let output = std::process::Command::new("dbus-send")
                    .args([
                        "--session",
                        "--print-reply",
                        "--dest=org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus.NameHasOwner",
                    ])
                    .arg(format!("string:{identifier}.SingleInstance"))
                    .output()
                    .expect("Linux single-instance regression requires dbus-send");
                assert!(output.status.success(), "{output:?}");
                let reply = String::from_utf8(output.stdout).unwrap();
                match reply
                    .lines()
                    .map(str::trim)
                    .find(|line| line.starts_with("boolean "))
                {
                    Some("boolean true") => true,
                    Some("boolean false") => false,
                    _ => panic!("D-Bus returned an invalid ownership reply: {reply}"),
                }
            }

            let identifier = format!("org.dsh.UpdateHandoff.p{}", std::process::id());
            let mut context = mock_context(noop_assets());
            context.config_mut().identifier = identifier.clone();
            let app = mock_builder()
                .plugin(tauri_plugin_single_instance::init(|_, _, _| {}))
                .build(context)
                .unwrap();
            assert!(
                has_owner(&identifier),
                "the original instance must own the D-Bus name"
            );
            tauri::async_runtime::block_on(release_appimage_instance(app.handle())).unwrap();
            assert!(
                !has_owner(&identifier),
                "the async release must free the D-Bus name"
            );
            let mut context = mock_context(noop_assets());
            context.config_mut().identifier = identifier.clone();
            let replacement = mock_builder()
                .plugin(tauri_plugin_single_instance::init(|_, _, _| {}))
                .build(context)
                .unwrap();
            assert!(
                has_owner(&identifier),
                "the replacement must own the D-Bus name"
            );
            tauri_plugin_single_instance::destroy(&replacement);
            println!("{VERIFIED}");
            return;
        }

        let mut child = std::process::Command::new("dbus-run-session")
            .args(["--"])
            // nosemgrep
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service::update::install::tests::tests::appimage_instance_release_from_async_command_allows_a_new_instance",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("Linux single-instance regression requires dbus-run-session");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.wait();
                panic!("AppImage single-instance release did not return within 30 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "single-instance release failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(VERIFIED),
            "the replacement must acquire the D-Bus name instead of forwarding and exiting"
        );
    }

    #[test]
    fn immediate_installer_stops_every_profile_before_handoff_and_propagates_failure() {
        let source = include_str!("apply.rs");
        let opening = source
            .split("pub async fn open_installer(")
            .nth(1)
            .unwrap()
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let transition = opening
            .find("workflow::acquire_core_transition(&services.workflow).await?")
            .unwrap();
        let profiles = opening
            .find("for ctx in workflow::instances::all_contexts()")
            .unwrap();
        let preparation = opening
            .find("prepare_installer(&preparation_handle, &path)")
            .unwrap();
        let scope = opening
            .find("workflow::has_owned_process(&ctx)")
            .unwrap();
        let stop = opening
            .find("workflow::stop(&ctx, app_handle.clone()).await?")
            .unwrap();
        let handoff = opening
            .find("open_installer_now(app_handle, installer)?")
            .unwrap();
        assert!(transition < preparation && preparation < profiles);
        assert!(profiles < scope && scope < stop && stop < handoff);
        assert!(opening[stop..handoff].contains(".await?;"));
    }

    #[test]
    fn prune_installers_keep_only_one_unversioned_installer() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("installer-{i}.exe")), b"payload").unwrap();
            prune_installers_in_dir(dir.path(), &[], None).unwrap();
            assert_eq!(download_cache_files(dir.path()).len(), 1);
        }
    }

    #[test]
    fn prune_installers_drop_versions_not_newer_than_the_running_release() {
        let dir = tempfile::tempdir().unwrap();
        let current = semver::Version::parse("0.35.2").unwrap();
        for version in ["0.33.0", "0.34.2", "0.35.2"] {
            let name = format!("Deepseek.Harness.Desktop_{version}_aarch64.dmg");
            std::fs::write(dir.path().join(&name), b"payload").unwrap();
            std::fs::write(dir.path().join(format!("{name}.sha256")), [0xff; 64]).unwrap();
        }
        prune_installers_in_dir(dir.path(), &[], Some(&current)).unwrap();
        assert!(
            download_cache_files(dir.path()).is_empty(),
            "升级完成后连等于当前版本的缓存也回收"
        );
        for version in ["0.33.0", "0.34.2", "0.35.2"] {
            assert!(
                !dir
                    .path()
                    .join(format!("Deepseek.Harness.Desktop_{version}_aarch64.dmg.sha256"))
                    .exists(),
                "摘要随安装包一并回收"
            );
        }

        let pending = dir.path().join("Deepseek.Harness.Desktop_0.36.0_aarch64.dmg");
        std::fs::write(&pending, b"payload").unwrap();
        prune_installers_in_dir(dir.path(), &[], Some(&current)).unwrap();
        assert_eq!(download_cache_files(dir.path()), vec![pending]);
    }

    #[test]
    fn prune_installers_keep_the_pending_installer_even_when_its_version_matches() {
        let dir = tempfile::tempdir().unwrap();
        let current = semver::Version::parse("0.35.2").unwrap();
        let pending = dir.path().join("Deepseek.Harness.Desktop_0.35.2_aarch64.dmg");
        std::fs::write(&pending, b"payload").unwrap();
        std::fs::write(
            dir.path().join("Deepseek.Harness.Desktop_0.35.2_arm64.dmg"),
            b"payload",
        )
        .unwrap();
        prune_installers_in_dir(dir.path(), &[pending.clone()], Some(&current)).unwrap();
        assert_eq!(download_cache_files(dir.path()), vec![pending]);
    }

    #[test]
    fn prune_installers_keep_the_newest_one_by_modified_time() {
        let dir = tempfile::tempdir().unwrap();
        let names = [
            "z.exe",
            "a.MSI",
            "y.dmg",
            "b.AppImage",
            "x.deb",
            "c.rpm",
            "w.exe",
            "d.exe",
        ];
        for (i, name) in names.iter().enumerate() {
            let file = std::fs::File::create(dir.path().join(name)).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(
                std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i as u64),
            ))
            .unwrap();
        }
        for name in ["download.part", "notes.txt"] {
            std::fs::write(dir.path().join(name), b"keep").unwrap();
        }
        std::fs::create_dir(dir.path().join("nested.exe")).unwrap();
        std::fs::write(dir.path().join("nested.exe/installer.exe"), b"keep").unwrap();

        prune_installers_in_dir(dir.path(), &[], None).unwrap();
        for (i, name) in names.iter().enumerate() {
            assert_eq!(dir.path().join(name).exists(), i == 7, "{name}");
        }
        for name in ["download.part", "notes.txt", "nested.exe/installer.exe"] {
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"keep");
        }
    }

    #[test]
    fn prune_installers_preserve_protected_installers_beyond_the_count_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..8 {
            let file =
                std::fs::File::create(dir.path().join(format!("installer-{i}.exe"))).unwrap();
            file.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i)),
            )
            .unwrap();
        }
        let protected = [
            dir.path().join("installer-0.exe"),
            dir.path().join("installer-1.exe"),
        ];
        prune_installers_in_dir(dir.path(), &protected, None).unwrap();
        assert_eq!(download_cache_files(dir.path()), protected);
    }

    #[cfg(unix)]
    #[test]
    fn prune_installers_ignores_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("outside.exe");
        std::fs::write(&sentinel, b"keep").unwrap();
        let link = dir.path().join("linked.exe");
        std::os::unix::fs::symlink(&sentinel, &link).unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("installer-{i}.exe")), b"payload").unwrap();
        }
        prune_installers_in_dir(dir.path(), &[], None).unwrap();
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        assert!(
            std::fs::symlink_metadata(link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn handoffs_are_pruned_by_age_and_count_separately_from_the_installer_cache() {
        let updates = tempfile::tempdir().unwrap();
        let handoffs = updates.path().join(HANDOFF_DIR);
        std::fs::create_dir(&handoffs).unwrap();
        let now = SystemTime::now();
        let old = handoffs.join(format!("{HANDOFF_PREFIX}old-AaBbCc.exe"));
        let recent = handoffs.join(format!("{HANDOFF_PREFIX}recent-DdEeFf.exe"));
        let other = handoffs.join("other.exe");
        for (path, age) in [
            (&old, HANDOFF_RETENTION + Duration::from_secs(60)),
            (&recent, Duration::from_secs(60)),
            (&other, HANDOFF_RETENTION + Duration::from_secs(60)),
        ] {
            std::fs::File::create(path)
                .unwrap()
                .set_modified(now - age)
                .unwrap();
        }
        for index in 0..6 {
            std::fs::write(updates.path().join(format!("cache-{index}.exe")), b"cache").unwrap();
        }

        prune_installers_in_dir(updates.path(), &[], None).unwrap();
        assert_eq!(download_cache_files(updates.path()).len(), 1);
        assert!(old.exists() && recent.exists() && other.exists());

        prune_expired_handoffs(&handoffs, now, None).unwrap();
        assert!(!old.exists());
        assert!(recent.exists() && other.exists());
        assert_eq!(download_cache_files(updates.path()).len(), 1);
    }

    #[test]
    fn handoffs_of_finished_upgrades_are_pruned_by_version_immediately() {
        let updates = tempfile::tempdir().unwrap();
        let handoffs = updates.path().join(HANDOFF_DIR);
        std::fs::create_dir(&handoffs).unwrap();
        let now = SystemTime::now();
        let current = semver::Version::parse("0.35.2").unwrap();
        let finished = handoffs.join(format!("{HANDOFF_PREFIX}0.34.2-AbCdEf.dmg"));
        let reopened = handoffs.join(format!("{HANDOFF_PREFIX}0.35.2-GhIjKl.dmg"));
        let pending = handoffs.join(format!("{HANDOFF_PREFIX}0.36.0-MnOpQr.dmg"));
        let unversioned = handoffs.join(format!("{HANDOFF_PREFIX}legacy.dmg"));
        for path in [&finished, &reopened, &pending, &unversioned] {
            std::fs::File::create(path)
                .unwrap()
                .set_modified(now - Duration::from_secs(60))
                .unwrap();
        }

        prune_expired_handoffs(&handoffs, now, Some(&current)).unwrap();
        assert!(
            !finished.exists() && !reopened.exists(),
            "不新于当前版本的交接副本立即回收，不等保留期"
        );
        assert!(
            pending.exists() && unversioned.exists(),
            "待装副本与无法按版本归类的副本不受影响"
        );
    }

    #[test]
    fn handoffs_beyond_the_count_limit_are_pruned_oldest_first() {
        let updates = tempfile::tempdir().unwrap();
        let handoffs = updates.path().join(HANDOFF_DIR);
        std::fs::create_dir(&handoffs).unwrap();
        let now = SystemTime::now();
        let current = semver::Version::parse("0.35.2").unwrap();
        let oldest = handoffs.join(format!("{HANDOFF_PREFIX}0.36.0-AbCdEf.dmg"));
        let middle = handoffs.join(format!("{HANDOFF_PREFIX}0.36.0-GhIjKl.dmg"));
        let newest = handoffs.join(format!("{HANDOFF_PREFIX}0.36.0-MnOpQr.dmg"));
        for (path, age) in [(&oldest, 300), (&middle, 200), (&newest, 100)] {
            std::fs::File::create(path)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        }

        prune_expired_handoffs(&handoffs, now, Some(&current)).unwrap();
        assert!(middle.exists() && newest.exists());
        assert!(!oldest.exists(), "超出数量上限的最旧交接副本回收");
    }

    #[test]
    fn stale_parts_are_pruned_by_age_without_touching_the_download_lock() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let stale = dir.path().join(".installer-stale.part");
        let fresh = dir.path().join(".installer-fresh.part");
        let lock = dir.path().join(".installer-download.lock");
        for (path, age) in [
            (&stale, PART_RETENTION + Duration::from_secs(60)),
            (&fresh, Duration::from_secs(60)),
        ] {
            std::fs::File::create(path)
                .unwrap()
                .set_modified(now - age)
                .unwrap();
        }
        std::fs::write(&lock, b"lock").unwrap();
        std::fs::write(dir.path().join("other.part"), b"keep").unwrap();

        prune_stale_parts(dir.path(), now).unwrap();
        assert!(!stale.exists());
        assert!(fresh.exists(), "在途窗口内的半成品不能误删");
        assert_eq!(std::fs::read(&lock).unwrap(), b"lock");
        assert_eq!(
            std::fs::read(dir.path().join("other.part")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn handoff_staging_embeds_the_installer_version_in_the_staged_name() {
        let root = tempfile::tempdir().unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let versioned = root.path().join("Deepseek.Harness.Desktop_0.35.2_aarch64.dmg");
        std::fs::write(&versioned, b"abc").unwrap();
        let staged = stage_verified_installer(&versioned, digest, root.path()).unwrap();
        let name = staged.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(&format!("{HANDOFF_PREFIX}0.35.2-")), "{name}");
        assert_eq!(
            installer_file_version(&name).as_ref(),
            Some(&semver::Version::parse("0.35.2").unwrap())
        );

        let plain = root.path().join("installer.dmg");
        std::fs::write(&plain, b"abc").unwrap();
        let staged = stage_verified_installer(&plain, digest, root.path()).unwrap();
        let name = staged.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(HANDOFF_PREFIX), "{name}");
        assert_eq!(installer_file_version(&name), None);
    }

    /// 下载后补充可执行位：下载默认 0644 的文件被修复为含可执行位（issue #79）。
    #[cfg(unix)]
    #[test]
    fn ensure_installer_executable_sets_exec_bit() {
        use std::os::unix::fs::PermissionsExt;
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-update-exec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("installer.AppImage");
        std::fs::write(&file, b"payload").unwrap();
        // 模拟下载默认权限 0644
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        ensure_installer_executable(&file).unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o111,
            0o111,
            "应包含所有者/组/其他可执行位，mode={mode:o}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 便携镜像的就地替换：新镜像覆盖用户在用的那个文件，且不留暂存文件。
    ///
    /// 旧行为只 exec 下载目录里的副本，桌面条目仍指向旧镜像（issue #1410）。
    #[cfg(target_os = "linux")]
    #[test]
    fn replace_running_appimage_overwrites_the_original_image() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let running = dir.path().join("DSH.AppImage");
        let downloaded = dir.path().join("updates/DSH_0.30.5.AppImage");
        std::fs::create_dir_all(downloaded.parent().unwrap()).unwrap();
        std::fs::write(&running, b"old-image").unwrap();
        std::fs::write(&downloaded, b"new-image").unwrap();

        let staged = stage_verified_installer(
            &downloaded,
            &installer_sha256(&downloaded).unwrap(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&running).unwrap(), b"old-image");
        replace_running_appimage(&running, staged).unwrap();
        assert_eq!(std::fs::read(&running).unwrap(), b"new-image");
        let mode = std::fs::metadata(&running).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "替换后的镜像必须可执行，mode={mode:o}");
        assert_eq!(std::fs::read(&downloaded).unwrap(), b"new-image");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            2,
            "暂存文件必须已被 rename 掉"
        );

        // 原目录不可写（镜像放在 root 拥有的目录）时明确拒绝，不静默「另跑一份」
        let read_only = dir.path().join("readonly");
        std::fs::create_dir_all(&read_only).unwrap();
        let target = read_only.join("DSH.AppImage");
        std::fs::write(&target, b"old-image").unwrap();
        std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = stage_verified_installer(
            &downloaded,
            &installer_sha256(&downloaded).unwrap(),
            &read_only,
        );
        std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o755)).unwrap();
        // root 无视目录权限位，该断言只在普通用户下有意义
        if unsafe { libc::geteuid() } != 0 {
            assert!(result.is_err(), "只读目录必须拒绝替换");
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"old-image");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn changed_cached_image_cannot_replace_the_running_image() {
        let dir = tempfile::tempdir().unwrap();
        let running = dir.path().join("current.AppImage");
        let downloaded = dir.path().join("next.AppImage");
        std::fs::write(&running, b"working").unwrap();
        std::fs::write(&downloaded, b"verified").unwrap();
        let digest = installer_sha256(&downloaded).unwrap();

        for corrupt in [b"".as_slice(), b"changed!"] {
            std::fs::write(&downloaded, corrupt).unwrap();
            let error = stage_verified_installer(&downloaded, &digest, dir.path()).unwrap_err();
            assert!(error.starts_with("UPDATE_CACHE_UNVERIFIED:"), "{error}");
            assert!(error.contains("INTEGRITY_CHECK_FAILED"), "{error}");
            assert_eq!(std::fs::read(&running).unwrap(), b"working");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    /// 两次准备各自拥有暂存文件，取消其中一次不会清理另一次的安装包。
    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_preparations_do_not_reuse_staged_files() {
        let dir = tempfile::tempdir().unwrap();
        let running = dir.path().join("DSH.AppImage");
        let downloaded = dir.path().join("DSH_0.30.5.AppImage");
        std::fs::write(&running, b"old-image").unwrap();
        std::fs::write(&downloaded, b"new-image").unwrap();
        let digest = installer_sha256(&downloaded).unwrap();
        let first = stage_verified_installer(&downloaded, &digest, dir.path()).unwrap();
        let second = stage_verified_installer(&downloaded, &digest, dir.path()).unwrap();
        assert_ne!(&*first, &*second);
        let first_path = first.to_path_buf();
        drop(first);
        assert!(!first_path.exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"new-image");
        assert_eq!(std::fs::read(&running).unwrap(), b"old-image");
    }

    /// AppImage 识别按扩展名匹配且大小写不敏感；其它安装包格式不受影响。
    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_detection_is_extension_based() {
        use std::path::Path;
        assert!(is_appimage(Path::new(
            "/tmp/Deepseek.Harness.Desktop_0.13.0_amd64.AppImage"
        )));
        assert!(is_appimage(Path::new("/tmp/tool.appimage")));
        assert!(!is_appimage(Path::new(
            "/tmp/Deepseek.Harness.Desktop_0.13.0_amd64.deb"
        )));
        assert!(!is_appimage(Path::new(
            "/tmp/Deepseek.Harness.Desktop_0.13.0_x86_64.rpm"
        )));
        assert!(!is_appimage(Path::new("/tmp/AppImage")));
    }

    /// 镜像兜底策略回归：无摘要时只有官方源；有摘要时才加入镜像。
    #[test]
    fn download_sources_only_mirrors_with_digest() {
        let url = "https://github.com/x/y/releases/download/v0.7.4/x.dmg";
        let base = LatestRelease {
            version: "0.7.4".into(),
            tag: "v0.7.4".into(),
            published_at: String::new(),
            url: url.into(),
            asset_name: "x.dmg".into(),
            digest: None,
        };
        // 无摘要 → 仅官方直连
        let without = download_sources(&base, &[]);
        assert_eq!(without.len(), 1);
        assert_eq!(without[0], url);
        // 有摘要 → 官方 + 镜像
        let with_digest = LatestRelease {
            digest: Some(format!("sha256:{}", "b".repeat(64))),
            ..base.clone()
        };
        let sources = download_sources(&with_digest, &[]);
        assert_eq!(sources.len(), 1 + crate::config::DSH_MIRROR_PREFIXES.len());
        for (source, prefix) in sources[1..].iter().zip(crate::config::DSH_MIRROR_PREFIXES) {
            assert!(
                source.starts_with(prefix),
                "镜像应为 {prefix} 前缀: {source}"
            );
            assert!(
                source.ends_with("/releases/download/v0.7.4/x.dmg"),
                "镜像保留完整资产路径: {source}"
            );
        }
    }

    /// 流式校验：正确的文件通过、错误的摘要拒绝，且不把整个文件读进内存。
    #[test]
    fn verify_installer_sha256_streams_and_rejects_mismatch() {
        use sha2::Digest;
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-update-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("installer.part");
        let content = b"deepseek-harness-desktop installer payload";
        std::fs::write(&file, content).unwrap();
        let real = format!("sha256:{:x}", sha2::Sha256::digest(content));
        // 正确摘要通过
        assert!(verify_installer_sha256(&file, &real).is_ok());
        // 裸 64hex（无 sha256: 前缀）也接受
        assert!(verify_installer_sha256(&file, real.trim_start_matches("sha256:")).is_ok());
        // 错误摘要拒绝
        let wrong = format!("sha256:{}", "0".repeat(64));
        assert!(verify_installer_sha256(&file, &wrong).is_err());
        // 非法摘要格式拒绝
        assert!(verify_installer_sha256(&file, "sha256:zz").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 安装包路径必须是 updates 目录内的文件：同前缀的兄弟目录、目录穿越都拒绝。
    /// 退出时自动打开安装器（pending）与对话框「打开安装包」共用这条判定。
    #[test]
    fn ensure_within_updates_dir_rejects_outside_paths() {
        let root = std::path::Path::new("root").join("updates");
        // 目录内 → 通过
        assert!(ensure_within_updates_dir(&root.join("app-setup.exe"), &root).is_ok());
        // 目录外的兄弟路径（前缀相同也不能放过：`updates-evil` 不是 `updates` 的子路径）
        assert!(ensure_within_updates_dir(&root.join("..").join("evil.exe"), &root).is_err());
        let sibling = std::path::Path::new("root")
            .join("updates-evil")
            .join("x.exe");
        assert!(ensure_within_updates_dir(&sibling, &root).is_err());
    }

    /// 安装包 MIME 只认 deb/rpm 且大小写不敏感，其它格式不参与处理器解析。
    #[cfg(target_os = "linux")]
    #[test]
    fn installer_mime_maps_deb_and_rpm_only() {
        use std::path::Path;
        assert_eq!(
            installer_mime(Path::new("/tmp/App_0.21.0_amd64.deb")),
            Some("application/vnd.debian.binary-package")
        );
        assert_eq!(
            installer_mime(Path::new("/tmp/App_0.21.0_x86_64.RPM")),
            Some("application/x-rpm")
        );
        assert_eq!(installer_mime(Path::new("/tmp/App.AppImage")), None);
        assert_eq!(installer_mime(Path::new("/tmp/App")), None);
    }

    /// 桌面条目解析只取 [Desktop Entry] 段：引号参数成组，动作段的 Exec 不参与。
    #[cfg(target_os = "linux")]
    #[test]
    fn parse_desktop_entry_reads_main_group_only() {
        let text = "[Desktop Entry]\nType=Application\nTerminal=false\nExec=gdebi-gtk \"%f\" --flag\n\n[Desktop Action Other]\nExec=ignored %f\n";
        let (exec, terminal) = parse_desktop_entry(text).unwrap();
        assert_eq!(
            exec,
            vec![
                "gdebi-gtk".to_string(),
                "%f".to_string(),
                "--flag".to_string()
            ]
        );
        assert!(!terminal);
        let (_, terminal) =
            parse_desktop_entry("[Desktop Entry]\nExec=x\nTerminal=true\n").unwrap();
        assert!(terminal);
        assert!(parse_desktop_entry("[Desktop Entry]\nType=Application\n").is_none());
    }

    /// 字段码展开：首个文件码换成安装包路径、其余字段码丢弃、无文件码时追加路径。
    #[cfg(target_os = "linux")]
    #[test]
    fn exec_with_file_expands_field_codes() {
        fn tokens(list: &[&str]) -> Vec<String> {
            list.iter().map(|item| item.to_string()).collect()
        }
        assert_eq!(
            exec_with_file(&tokens(&["gdebi-gtk", "%f"]), "/tmp/a.deb"),
            tokens(&["gdebi-gtk", "/tmp/a.deb"])
        );
        assert_eq!(
            exec_with_file(&tokens(&["apt", "--file", "%F", "%i"]), "/tmp/a.deb"),
            tokens(&["apt", "--file", "/tmp/a.deb"])
        );
        assert_eq!(
            exec_with_file(&tokens(&["gdebi-gtk"]), "/tmp/a.deb"),
            tokens(&["gdebi-gtk", "/tmp/a.deb"])
        );
        assert_eq!(
            exec_with_file(&tokens(&["sh", "-c", "echo 100%%"]), "/tmp/a.deb"),
            tokens(&["sh", "-c", "echo 100%", "/tmp/a.deb"])
        );
    }

    /// 桌面条目查找按目录顺序命中第一个存在的文件，并拒绝带路径的 id。
    #[cfg(target_os = "linux")]
    #[test]
    fn find_desktop_entry_searches_dirs_in_order() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-desktop-entry-{}", std::process::id()));
        let empty = dir.join("empty");
        let hit = dir.join("hit");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&hit).unwrap();
        std::fs::write(
            hit.join("gdebi.desktop"),
            "[Desktop Entry]\nExec=gdebi-gtk %f\n",
        )
        .unwrap();
        assert_eq!(
            find_desktop_entry("gdebi.desktop", &[empty.clone(), hit.clone()]),
            Some(hit.join("gdebi.desktop"))
        );
        assert_eq!(
            find_desktop_entry("missing.desktop", &[empty, hit.clone()]),
            None
        );
        assert_eq!(find_desktop_entry("../gdebi.desktop", &[hit]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 嵌套条目的 id 是相对路径把 `/` 换成 `-`：`vendor/gdebi.desktop` 应答
    /// `vendor-gdebi.desktop`；同一 id 命中多个时浅层优先。
    #[cfg(target_os = "linux")]
    #[test]
    fn find_desktop_entry_derives_ids_for_nested_dirs() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-desktop-nested-{}", std::process::id()));
        let apps = dir.join("applications");
        std::fs::create_dir_all(apps.join("vendor")).unwrap();
        std::fs::create_dir_all(apps.join("vendor/deep")).unwrap();
        std::fs::write(apps.join("vendor/gdebi.desktop"), "nested").unwrap();
        std::fs::write(apps.join("vendor/deep/tool.desktop"), "deep").unwrap();
        std::fs::write(apps.join("flat-gdebi.desktop"), "flat").unwrap();

        assert_eq!(
            find_desktop_entry("vendor-gdebi.desktop", std::slice::from_ref(&apps)),
            Some(apps.join("vendor/gdebi.desktop"))
        );
        assert_eq!(
            find_desktop_entry("vendor-deep-tool.desktop", std::slice::from_ref(&apps)),
            Some(apps.join("vendor/deep/tool.desktop"))
        );
        assert_eq!(
            find_desktop_entry("flat-gdebi.desktop", std::slice::from_ref(&apps)),
            Some(apps.join("flat-gdebi.desktop")),
            "嵌套文件名本身不构成 id，只有推导出的 id 参与匹配"
        );
        assert_eq!(
            find_desktop_entry("gdebi.desktop", std::slice::from_ref(&apps)),
            None,
            "仅作为嵌套文件名的 gdebi.desktop 不属于顶层 id"
        );

        std::fs::write(apps.join("vendor-flat.desktop"), "shallow").unwrap();
        std::fs::write(apps.join("vendor/flat.desktop"), "deep").unwrap();
        assert_eq!(
            find_desktop_entry("vendor-flat.desktop", std::slice::from_ref(&apps)),
            Some(apps.join("vendor-flat.desktop")),
            "顶层与嵌套推出同一 id 时浅层优先"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// XDG 目录取值：空串按规范等同未设置，否则会把系统 applications 目录漏掉。
    #[cfg(target_os = "linux")]
    #[test]
    fn applications_dirs_treats_empty_xdg_values_as_unset() {
        use std::ffi::OsStr;
        let home = OsStr::new("/home/tester");
        let defaults = applications_dirs_from(None, None, Some(home));
        assert_eq!(
            defaults,
            vec![
                PathBuf::from("/home/tester/.local/share/applications"),
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/usr/share/applications"),
            ]
        );
        assert_eq!(
            applications_dirs_from(Some(OsStr::new("")), Some(OsStr::new("")), Some(home)),
            defaults,
            "空串应与未设置等价"
        );
        assert_eq!(
            applications_dirs_from(
                Some(OsStr::new("/opt/data")),
                Some(OsStr::new("/opt/a:/opt/b")),
                Some(home)
            ),
            vec![
                PathBuf::from("/opt/data/applications"),
                PathBuf::from("/opt/a/applications"),
                PathBuf::from("/opt/b/applications"),
            ]
        );
        assert_eq!(
            applications_dirs_from(None, None, None),
            vec![
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/usr/share/applications"),
            ],
            "无 HOME 时不应造出相对路径"
        );
    }

    /// 处理器必须始终有活着的父进程（issue #865）：由等待子进程的 shell 启动后，
    /// 处理器读到的 PPID 是那个 shell 且 shell 仍在运行；退回分离式启动
    /// （open::that_detached 的 double-fork + setsid）时处理器会被 init 收养、
    /// PPID=1，本用例即变红。
    #[cfg(target_os = "linux")]
    #[test]
    fn waited_handler_keeps_parent_alive() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-handler-ppid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ppid_file = dir.join("ppid.txt");
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("echo $PPID > {}; sleep 1", ppid_file.display()),
        ];
        let mut child = spawn_waited_handler(&command).unwrap();
        let mut recorded = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&ppid_file) {
                recorded = text.trim().parse::<u32>().ok();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let parent = recorded.expect("处理器应写出自己的 PPID");
        assert_eq!(parent, child.id(), "处理器的父进程应是等待它的 shell");
        assert_ne!(parent, 1, "处理器不应被 init 收养");
        assert!(
            child.try_wait().unwrap().is_none(),
            "等待子进程的 shell 应在处理器运行期间存活"
        );
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 处理器程序缺失或不可执行时返回 Err，让 open_installer_now 走 opener 兜底，
    /// 而不是静默起一个必然失败的 shell（桌面条目可能指向已被卸载的处理器）。
    #[cfg(target_os = "linux")]
    #[test]
    fn missing_handler_program_is_rejected() {
        assert!(spawn_waited_handler(&[]).is_err());
        assert!(spawn_waited_handler(&["/nonexistent/gdebi-gtk".to_string()]).is_err());
        assert!(spawn_waited_handler(&["no-such-handler-9f3a".to_string()]).is_err());
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh-handler-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain-handler");
        std::fs::write(&plain, b"#!/bin/sh\n").unwrap();
        assert!(
            spawn_waited_handler(&[plain.to_string_lossy().into_owned()]).is_err(),
            "存在但无执行位的程序应被拒绝"
        );
        let mut child = spawn_waited_handler(&["/bin/true".to_string()]).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
