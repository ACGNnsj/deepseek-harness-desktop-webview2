use crate::app_services::ensure_services;
use std::sync::mpsc::{self, SyncSender};

pub(crate) struct Request {
    text: String,
    reply: SyncSender<Result<(), String>>,
}

pub(super) fn initialize<T: Clone>(
    slot: &mut Option<T>,
    create: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if let Some(existing) = slot.as_ref() {
        return Ok(existing.clone());
    }
    let value = create()?;
    *slot = Some(value.clone());
    Ok(value)
}

fn spawn_owner() -> Result<mpsc::Sender<Request>, String> {
    let (sender, receiver) = mpsc::channel::<Request>();
    std::thread::Builder::new()
        .name("x11-clipboard-owner".into())
        .spawn(move || {
            let mut clipboard = None;
            for request in receiver {
                if clipboard.is_none() {
                    match arboard::Clipboard::new() {
                        Ok(created) => clipboard = Some(created),
                        Err(error) => {
                            let _ = request
                                .reply
                                .send(Err(format!("CLIPBOARD_TEXT_ACCESS: {error}")));
                            continue;
                        }
                    }
                }
                let result = match clipboard.as_mut() {
                    Some(active) => active
                        .set_text(request.text)
                        .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}")),
                    None => Err("CLIPBOARD_TEXT_ACCESS: clipboard unavailable".into()),
                };
                if result.is_err() {
                    clipboard = None;
                }
                let _ = request.reply.send(result);
            }
        })
        .map_err(|error| format!("CLIPBOARD_X11_OWNER_FAILED: {error}"))?;
    Ok(sender)
}

pub(super) fn write<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
    text: String,
) -> Result<(), String> {
    let services = ensure_services(app);
    let mut guard = services
        .desktop
        .clipboard_sender
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let sender = initialize(&mut *guard, spawn_owner)?;
    let (reply, result) = mpsc::sync_channel(1);
    if sender.send(Request { text, reply }).is_err() {
        *guard = None;
        return Err("CLIPBOARD_TEXT_WRITE: X11 clipboard owner stopped".to_string());
    }
    drop(guard);
    result
        .recv()
        .map_err(|_| "CLIPBOARD_TEXT_WRITE: X11 clipboard owner stopped".to_string())?
}

#[cfg(test)]
mod tests {
    use super::initialize;

    #[test]
    fn x11_owner_initialization_retries_after_failure() {
        let mut slot = None;
        assert_eq!(
            initialize(&mut slot, || Err::<String, _>("temporary".into())).unwrap_err(),
            "temporary"
        );
        assert!(slot.is_none());
        assert_eq!(
            initialize(&mut slot, || Ok("owner".to_string())).unwrap(),
            "owner"
        );
        assert_eq!(
            initialize(&mut slot, || Ok("replacement".to_string())).unwrap(),
            "owner"
        );
        assert_eq!(slot.as_deref(), Some("owner"));
    }
}
