//! The first-use `/share` choice when a compatible share service is configured.

use crate::settings::SettingsManager;
use crate::settings::schema::{SessionShareDestination, SessionShareViewer};

pub const SHARE_SERVICE_TITLE: &str = "Where should /share send your sessions?\nChange it later in /settings.";
pub const SHARE_SERVICE_PI_DEV: &str = "Radius if signed in, otherwise GitHub Gist";
pub const SHARE_SERVICE_PI_RUST: &str = "Configured share service (PI_SHARE_URL)";

/// The service the user picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareService {
    PiDev,
    PiRust,
}

/// The options in display order: pi.dev, the default, first.
pub fn share_service_options() -> Vec<String> {
    vec![SHARE_SERVICE_PI_DEV.to_string(), SHARE_SERVICE_PI_RUST.to_string()]
}

/// The service of a selected option; `None` when the question was dismissed.
pub fn parse_share_service(option: Option<&str>) -> Option<ShareService> {
    match option? {
        SHARE_SERVICE_PI_DEV => Some(ShareService::PiDev),
        SHARE_SERVICE_PI_RUST => Some(ShareService::PiRust),
        _ => None,
    }
}

/// Ask only when both routes are available and the user has yet to choose a service.
pub fn should_ask_share_service(settings: &SettingsManager, share_origin: Option<&str>) -> bool {
    share_origin.is_some() && !settings.session_share_service_chosen()
}

/// Saves the choice with the existing viewer and destination setting values.
pub fn apply_share_service(settings: &SettingsManager, service: ShareService) {
    let (viewer, destination) = match service {
        ShareService::PiDev => (SessionShareViewer::PiDev, SessionShareDestination::Auto),
        ShareService::PiRust => (SessionShareViewer::PiRust, SessionShareDestination::PiRust),
    };
    settings.set_session_share_viewer(viewer);
    settings.set_session_share_destination(destination);
    settings.flush();
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn asks_only_with_a_configured_service_and_no_share_setting() {
        let origin = Some("https://share.test");
        let settings = SettingsManager::in_memory(json!({}));
        assert!(!should_ask_share_service(&settings, None));
        assert!(should_ask_share_service(&settings, origin));
        let viewer = SettingsManager::in_memory(json!({"sessionShareViewer": "pi.dev"}));
        assert!(!should_ask_share_service(&viewer, origin));
        let destination = SettingsManager::in_memory(json!({"sessionShareDestination": "gist"}));
        assert!(!should_ask_share_service(&destination, origin));
        apply_share_service(&settings, ShareService::PiDev);
        assert!(!should_ask_share_service(&settings, origin));
    }

    #[test]
    fn each_answer_sets_the_viewer_and_destination() {
        let settings = SettingsManager::in_memory(json!({}));
        apply_share_service(&settings, ShareService::PiRust);
        assert_eq!(settings.session_share_viewer(), SessionShareViewer::PiRust);
        assert_eq!(settings.session_share_destination(), SessionShareDestination::PiRust);
        apply_share_service(&settings, ShareService::PiDev);
        assert_eq!(settings.session_share_viewer(), SessionShareViewer::PiDev);
        assert_eq!(settings.session_share_destination(), SessionShareDestination::Auto);
        assert_eq!(parse_share_service(Some(SHARE_SERVICE_PI_RUST)), Some(ShareService::PiRust));
        assert_eq!(parse_share_service(None), None);
        assert_eq!(share_service_options(), [SHARE_SERVICE_PI_DEV, SHARE_SERVICE_PI_RUST]);
    }
}
