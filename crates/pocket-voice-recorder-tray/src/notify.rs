//! Notifications through the system's notification centre: a saved recording (a click
//! shows it in Finder), an offer to download over WiFi (a click does), a problem, a low
//! battery.
//!
//! The notification centre serves only an app bundle; run bare (`cargo run`), the app
//! logs instead.

#![allow(
    unsafe_code,
    reason = "a notification delegate is an Objective-C class, which only unsafe code defines"
)]

use std::path::PathBuf;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread as _, define_class, msg_send};
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

/// Marks a notification whose click shows a file in Finder.
const REVEAL: &str = "reveal:";
/// The offer to download over WiFi. There is one at a time: a new one replaces it.
const OVER_WIFI: &str = "over-wifi";

/// What clicking a notification does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    Nothing,
    /// Shows the file in Finder.
    Reveal(PathBuf),
    /// Downloads what waits on the Pocket over WiFi.
    DownloadOverWifi,
}

impl Click {
    /// The identifier of the notification, which is all a click comes back with.
    fn identifier(&self, count: u64) -> String {
        match self {
            Self::Nothing => format!("note:{}:{count}", std::process::id()),
            Self::Reveal(path) => format!("{REVEAL}{}", path.display()),
            Self::DownloadOverWifi => OVER_WIFI.to_owned(),
        }
    }

    fn of(identifier: &str) -> Self {
        if identifier == OVER_WIFI {
            return Self::DownloadOverWifi;
        }
        identifier
            .strip_prefix(REVEAL)
            .map_or(Self::Nothing, |path| Self::Reveal(PathBuf::from(path)))
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class implements no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "PocketTrayNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &block2::DynBlock<dyn Fn()>,
        ) {
            let identifier = response.notification().request().identifier().to_string();
            match Click::of(&identifier) {
                Click::Nothing => {}
                Click::Reveal(path) => crate::app::reveal(&path),
                Click::DownloadOverWifi => crate::app::download_over_wifi(),
            }
            completion.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }
    }
);

/// Posts notifications, once allowed to.
pub struct Notifier {
    center: Option<(Retained<UNUserNotificationCenter>, Retained<Delegate>)>,
    count: u64,
}

impl Notifier {
    /// Asks to notify, the first time; outside an app bundle, only logs.
    pub fn start() -> Self {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            tracing::info!("not in an app bundle: notifications are logged instead");
            return Self {
                center: None,
                count: 0,
            };
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        // SAFETY: `init` on a fresh allocation of an NSObject subclass without ivars.
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let answered = RcBlock::new(|granted: Bool, error: *mut NSError| {
            if !granted.as_bool() {
                // SAFETY: the error the system passes is null or a valid NSError.
                let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
                tracing::info!(?error, "notifications are not allowed");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &answered,
        );
        Self {
            center: Some((center, delegate)),
            count: 0,
        }
    }

    /// Notifies; a click on it does `click`.
    pub fn post(&mut self, title: &str, body: &str, click: &Click) {
        tracing::info!(title, body, "notification");
        let Some((center, _)) = &self.center else {
            return;
        };
        self.count += 1;
        let identifier = click.identifier(self.count);
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&identifier),
            &content,
            None,
        );
        center.addNotificationRequest_withCompletionHandler(&request, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_is_told_from_the_notifications_identifier() {
        for click in [
            Click::Nothing,
            Click::Reveal("/Users/me/rec/PH261207223429.mp3".into()),
            Click::DownloadOverWifi,
        ] {
            assert_eq!(Click::of(&click.identifier(2)), click);
        }
    }
}
