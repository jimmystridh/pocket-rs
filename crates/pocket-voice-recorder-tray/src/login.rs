//! Opening the app at login, as a login item the user sees and can switch off in System
//! Settings › General › Login Items.
//!
//! Only an app bundle can be a login item, and only on macOS 13 or later; elsewhere the
//! switch is unavailable.

#![allow(
    unsafe_code,
    reason = "the ServiceManagement bindings are all marked unsafe, though these calls \
              take no pointers"
)]

use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_foundation::NSBundle;
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::menu::LoginItem;

/// The app's own login item, when it can have one.
fn service() -> Option<Retained<SMAppService>> {
    let in_bundle = NSBundle::mainBundle().bundleIdentifier().is_some();
    let supported = AnyClass::get(c"SMAppService").is_some();
    // SAFETY: the class exists (checked above); the call takes no arguments.
    (in_bundle && supported).then(|| unsafe { SMAppService::mainAppService() })
}

/// Whether the app opens at login.
pub fn state() -> LoginItem {
    let Some(service) = service() else {
        return LoginItem::Unavailable;
    };
    // SAFETY: a plain property read.
    match unsafe { service.status() } {
        SMAppServiceStatus::Enabled => LoginItem::On,
        SMAppServiceStatus::RequiresApproval => LoginItem::NeedsApproval,
        _ => LoginItem::Off,
    }
}

/// Makes the app open at login, or stops it; returns what is so afterwards. When macOS
/// wants the user's approval first, opens Login Items in System Settings.
pub fn set(on: bool) -> LoginItem {
    let Some(service) = service() else {
        return LoginItem::Unavailable;
    };
    // SAFETY: neither call takes arguments; errors come back as values.
    let done = unsafe {
        if on {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        }
    };
    if let Err(error) = done {
        tracing::warn!(
            on,
            error = %error.localizedDescription(),
            "could not change the login item"
        );
    }
    let now = state();
    if on && now == LoginItem::NeedsApproval {
        // SAFETY: takes no arguments.
        unsafe { SMAppService::openSystemSettingsLoginItems() };
    }
    now
}
