use std::time::Duration;

use gpui::{App, Global};

const RELEASES_API: &str = "https://api.github.com/repos/tulsie-narine/vexil/releases?per_page=10";

#[derive(Default)]
pub struct UpdateNotice {
    pub newer: Option<String>,
}

impl Global for UpdateNotice {}

pub fn available(cx: &App) -> Option<String> {
    cx.try_global::<UpdateNotice>()
        .and_then(|notice| notice.newer.clone())
}

pub fn open_release(cx: &App) {
    match available(cx) {
        Some(tag) => cx.open_url(&format!("{}/tag/{tag}", crate::branding::RELEASES_URL)),
        None => cx.open_url(crate::branding::RELEASES_URL),
    }
}

pub fn start(cx: &mut App) {
    cx.set_global(UpdateNotice::default());
    if std::env::var_os("VEXIL_NO_UPDATE_CHECK").is_some() {
        return;
    }
    let task = gpui_tokio::Tokio::spawn(cx, latest_tag());
    cx.spawn(async move |cx| {
        let Ok(Some(tag)) = task.await else {
            return;
        };
        if !is_newer(&tag, crate::menus::app_version()) {
            return;
        }
        tracing::info!("update available: {tag}");
        cx.update(|cx| {
            cx.set_global(UpdateNotice { newer: Some(tag) });
            cx.refresh_windows();
        });
    })
    .detach();
}

async fn latest_tag() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(crate::branding::PRODUCT_NAME)
        .build()
        .ok()?;
    let releases: Vec<serde_json::Value> = client
        .get(RELEASES_API)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    newest_tag(&releases)
}

fn parse(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim().trim_start_matches(['v', 'V'])).ok()
}

fn newest_tag(releases: &[serde_json::Value]) -> Option<String> {
    releases
        .iter()
        .filter(|release| !release["draft"].as_bool().unwrap_or(false))
        .filter_map(|release| release["tag_name"].as_str())
        .filter_map(|tag| parse(tag).map(|version| (version, tag.to_string())))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, tag)| tag)
}

pub fn is_newer(tag: &str, current: &str) -> bool {
    match (parse(tag), parse(current)) {
        (Some(tag), Some(current)) => tag > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_tags_with_the_running_version() {
        assert!(is_newer("v0.7.0", "0.6.0"));
        assert!(is_newer("v0.6.1", "0.6.0"));
        assert!(!is_newer("v0.6.0", "0.6.0"));
        assert!(!is_newer("v0.5.0", "0.6.0"));
        assert!(!is_newer("nightly", "0.6.0"));
    }

    #[test]
    fn picks_the_highest_published_tag() {
        let releases = serde_json::json!([
            { "tag_name": "v0.5.0", "draft": false },
            { "tag_name": "v0.9.0", "draft": true },
            { "tag_name": "v0.6.0", "draft": false },
            { "tag_name": "v0.4.0", "draft": false }
        ]);
        let releases = releases.as_array().unwrap();
        assert_eq!(newest_tag(releases).as_deref(), Some("v0.6.0"));
    }
}
