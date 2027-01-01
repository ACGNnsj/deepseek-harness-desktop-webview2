use super::super::*;

pub(in crate::desktop::window) fn harness_capability(label: &str, url: &Url) -> Result<serde_json::Value, String> {
    let mut capability: serde_json::Value =
        serde_json::from_str(include_str!("../../../../capabilities/default.json"))
            .map_err(|error| error.to_string())?;
    capability["identifier"] = label.into();
    capability["local"] = false.into();
    capability["windows"] = serde_json::json!([]);
    capability["webviews"] = serde_json::json!([label]);
    capability["remote"] =
        serde_json::json!({"urls": [format!("{}/*", url.origin().ascii_serialization())]});
    for permission in capability["permissions"]
        .as_array_mut()
        .ok_or("HARNESS_CAPABILITY_INVALID")?
    {
        if permission.as_str() == Some("allow-shell-commands") {
            *permission = "allow-harness-commands".into();
        }
    }
    Ok(capability)
}

pub(in crate::desktop::window) fn loopback_origin(url: &Url) -> Option<String> {
    if url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?;
    let loopback = host == "localhost"
        || host == "[::1]"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    loopback.then(|| url.origin().ascii_serialization())
}

pub(in crate::desktop) fn grant_shell_origin_capability(app: &crate::AppHandle, label: &str, url: &Url) {
    let Some(origin) = loopback_origin(url) else {
        return;
    };
    let Ok(mut capability) =
        serde_json::from_str::<serde_json::Value>(include_str!("../../../../capabilities/default.json"))
    else {
        return;
    };
    let identifier: String = format!("shell-origin-{label}-{origin}")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    capability["identifier"] = identifier.into();
    capability["local"] = false.into();
    capability["windows"] = serde_json::json!([label]);
    capability["webviews"] = serde_json::json!([]);
    capability["remote"] = serde_json::json!({ "urls": [format!("{origin}/*")] });
    if let Err(error) = app.add_capability(capability.to_string()) {
        log::debug!("[capability] shell origin grant skipped for {origin}: {error}");
    }
}
