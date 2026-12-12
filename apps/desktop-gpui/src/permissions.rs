//! OS permission checks -- `src-tauri/src/permissions.rs`, without Tauri.

use crate::i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OSPermission {
    ScreenRecording,
    Accessibility,
    /// Keystrokes. Before macOS 27.3 Accessibility covers reading key state;
    /// from 27.3 Input Monitoring is the grant that does it without the
    /// System & App Protection Override warnings (issue #4410).
    InputMonitoring,
    Microphone,
    Camera,
}

/// How many permissions [`OSPermission::ALL`] holds, for per-row arrays.
pub const PERMISSION_COUNT: usize = 5;

impl OSPermission {
    pub const ALL: &'static [Self; PERMISSION_COUNT] = &[
        Self::ScreenRecording,
        Self::Accessibility,
        Self::InputMonitoring,
        Self::Microphone,
        Self::Camera,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ScreenRecording => "Screen Recording",
            Self::Accessibility => "Accessibility",
            Self::InputMonitoring => "Input Monitoring",
            Self::Microphone => "Microphone",
            Self::Camera => "Camera",
        }
    }

    /// English, like the other recording errors; `i18n::messages` translates
    /// it where it is shown.
    pub fn unavailable_message(self) -> String {
        format!(
            "{} access is unavailable. Allow Vexil in System Settings > Privacy & Security > {}, then select the device again.",
            self.label(),
            self.label()
        )
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ScreenRecording => tr::permission::name::screen_recording(),
            Self::Accessibility => tr::permission::name::accessibility(),
            Self::InputMonitoring => tr::permission::name::input_monitoring(),
            Self::Microphone => tr::permission::name::microphone(),
            Self::Camera => tr::permission::name::camera(),
        }
    }
}

/// `AVAuthorizationStatus`, surfaced whole so `restricted` and `denied` stay
/// distinguishable.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAuthorization {
    NotDetermined,
    Restricted,
    Denied,
    Authorized,
}

#[cfg(any(target_os = "macos", test))]
type PendingMediaRequest =
    futures_util::future::Shared<futures_util::future::BoxFuture<'static, Result<bool, String>>>;

#[cfg(any(target_os = "macos", test))]
fn shared_media_request(
    slot: &std::sync::Mutex<Option<PendingMediaRequest>>,
    request: impl FnOnce() -> Result<PendingMediaRequest, String>,
) -> Result<PendingMediaRequest, String> {
    use futures_util::FutureExt as _;
    let mut slot = slot
        .lock()
        .map_err(|_| "Media permission request state is unavailable".to_string())?;
    if let Some(pending) = slot.as_ref()
        && pending.clone().now_or_never().is_none()
    {
        return Ok(pending.clone());
    }
    let pending = request()?;
    *slot = Some(pending.clone());
    Ok(pending)
}

#[cfg(target_os = "macos")]
async fn media_permission_result(
    permission: OSPermission,
    status: MediaAuthorization,
    request: impl std::future::Future<Output = Result<bool, String>>,
) -> Result<(), String> {
    match status {
        MediaAuthorization::Authorized => Ok(()),
        MediaAuthorization::NotDetermined if request.await? => Ok(()),
        MediaAuthorization::NotDetermined
        | MediaAuthorization::Denied
        | MediaAuthorization::Restricted => Err(permission.unavailable_message()),
    }
}

#[cfg(target_os = "macos")]
pub async fn ensure_capture_media_permission(permission: OSPermission) -> Result<(), String> {
    macos::ensure_capture_media_permission(permission).await
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::{MediaAuthorization, OSPermission};

    /// `kern.osproductversion` reports the real version even to binaries
    /// that get a compatibility version from `NSProcessInfo`.
    pub fn product_version() -> Option<String> {
        let name = c"kern.osproductversion";
        let mut buffer = [0u8; 64];
        let mut length = buffer.len();
        let result = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 {
            return None;
        }
        let bytes = buffer.get(..length)?;
        let bytes = bytes.split(|&byte| byte == 0).next()?;
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    }

    fn media_authorization(camera: bool) -> MediaAuthorization {
        use cidre::av;

        let media = if camera {
            av::MediaType::video()
        } else {
            av::MediaType::audio()
        };
        match av::CaptureDevice::authorization_status_for_media_type(media) {
            Ok(av::AuthorizationStatus::Authorized) => MediaAuthorization::Authorized,
            Ok(av::AuthorizationStatus::NotDetermined) => MediaAuthorization::NotDetermined,
            Ok(av::AuthorizationStatus::Restricted) => MediaAuthorization::Restricted,
            Ok(av::AuthorizationStatus::Denied) => MediaAuthorization::Denied,
            Err(error) => {
                tracing::error!("querying AV permission status failed: {error}");
                MediaAuthorization::Denied
            }
        }
    }

    static CAMERA_REQUEST: std::sync::Mutex<Option<super::PendingMediaRequest>> =
        std::sync::Mutex::new(None);
    static MICROPHONE_REQUEST: std::sync::Mutex<Option<super::PendingMediaRequest>> =
        std::sync::Mutex::new(None);

    fn shared_media_request(camera: bool) -> Result<super::PendingMediaRequest, String> {
        use futures_util::FutureExt as _;
        let slot = if camera {
            &CAMERA_REQUEST
        } else {
            &MICROPHONE_REQUEST
        };
        super::shared_media_request(slot, || {
            let answer = objc2::rc::autoreleasepool(|_| {
                use cidre::av;
                let media = if camera {
                    av::MediaType::video()
                } else {
                    av::MediaType::audio()
                };
                let (answer, mut completion) = cidre::blocks::comp1();
                av::CaptureDevice::request_access_for_media_type_ch(media, &mut completion)
                    .map_err(|error| format!("Could not request media access: {error}"))?;
                Ok::<_, String>(answer)
            })?;
            Ok(async move { Ok(answer.await) }.boxed().shared())
        })
    }

    pub async fn ensure_capture_media_permission(permission: OSPermission) -> Result<(), String> {
        let camera = match permission {
            OSPermission::Camera => true,
            OSPermission::Microphone => false,
            _ => {
                return Err("Only camera and microphone permissions can configure a device".into());
            }
        };
        let status = objc2::rc::autoreleasepool(|_| media_authorization(camera));
        super::media_permission_result(permission, status, async move {
            let granted = shared_media_request(camera)?.await?;
            Ok(granted
                && objc2::rc::autoreleasepool(|_| {
                    media_authorization(camera) == MediaAuthorization::Authorized
                }))
        })
        .await
    }
}

#[cfg(test)]
mod capture_consent_tests {
    #[tokio::test]
    async fn grant_clicks_and_device_selection_share_one_pending_native_request() {
        use futures_util::FutureExt as _;
        let slot = std::sync::Mutex::new(None);
        let (send, receive) = tokio::sync::oneshot::channel();
        let grant_click = shared_media_request(&slot, || {
            Ok(
                async move { receive.await.map_err(|error| error.to_string()) }
                    .boxed()
                    .shared(),
            )
        })
        .unwrap();
        drop(grant_click);
        for _ in 0..100 {
            drop(
                shared_media_request(&slot, || panic!("A pending OS request must be shared"))
                    .unwrap(),
            );
        }
        let selection =
            shared_media_request(&slot, || panic!("Selection must join Grant request")).unwrap();
        send.send(true).unwrap();
        assert!(selection.await.unwrap());
        let fresh =
            shared_media_request(&slot, || Ok(async { Ok(false) }.boxed().shared())).unwrap();
        assert!(!fresh.await.unwrap());
    }

    #[tokio::test]
    async fn completed_unpolled_grant_is_not_reused_after_a_new_preflight() {
        use futures_util::FutureExt as _;
        let slot = std::sync::Mutex::new(None);
        let (send, receive) = tokio::sync::oneshot::channel();
        drop(
            shared_media_request(&slot, || {
                Ok(
                    async move { receive.await.map_err(|error| error.to_string()) }
                        .boxed()
                        .shared(),
                )
            })
            .unwrap(),
        );
        send.send(true).unwrap();
        let fresh =
            shared_media_request(&slot, || Ok(async { Ok(false) }.boxed().shared())).unwrap();
        assert!(!fresh.await.unwrap());
    }

    use super::*;
}

#[cfg(test)]
mod entitlement_tests {
    // Release builds are signed with the hardened runtime, which refuses these
    // resources without the matching entitlement: the system never prompts and
    // the request reports denied, even though dev builds work.
    const PAIRS: &[(&str, &str)] = &[
        (
            "NSCameraUsageDescription",
            "com.apple.security.device.camera",
        ),
        (
            "NSMicrophoneUsageDescription",
            "com.apple.security.device.audio-input",
        ),
        (
            "NSCalendarsUsageDescription",
            "com.apple.security.personal-information.calendars",
        ),
        (
            "NSCalendarsFullAccessUsageDescription",
            "com.apple.security.personal-information.calendars",
        ),
        (
            "NSContactsUsageDescription",
            "com.apple.security.personal-information.addressbook",
        ),
        (
            "NSLocationUsageDescription",
            "com.apple.security.personal-information.location",
        ),
        (
            "NSPhotoLibraryUsageDescription",
            "com.apple.security.personal-information.photos-library",
        ),
        (
            "NSAppleEventsUsageDescription",
            "com.apple.security.automation.apple-events",
        ),
    ];

    fn enabled(plist: &str, key: &str) -> bool {
        let tag = format!("<key>{key}</key>");
        plist
            .split_once(&tag)
            .is_some_and(|(_, rest)| rest.trim_start().starts_with("<true/>"))
    }

    #[test]
    fn every_privacy_prompt_has_its_hardened_runtime_entitlement() {
        let info = include_str!("../Info.plist");
        let entitlements = include_str!("../packaging/macos/Entitlements.plist");
        let mut checked = 0;
        for (usage, entitlement) in PAIRS {
            if !info.contains(&format!("<key>{usage}</key>")) {
                continue;
            }
            checked += 1;
            assert!(
                enabled(entitlements, entitlement),
                "Info.plist asks for {usage} but packaging/macos/Entitlements.plist lacks {entitlement}"
            );
        }
        assert!(
            checked >= 3,
            "Info.plist privacy keys moved: {checked} checked"
        );
    }
}
