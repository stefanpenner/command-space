use std::cell::RefCell;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, MainThreadMarker};
use objc2_foundation::{NSBundle, NSString};

pub const DEFAULT_FEED_URL: &str =
    "https://github.com/stefanpenner/command-space/releases/latest/download/appcast.xml";

const ED_KEY_PLACEHOLDER: &str = "COMMAND_SPACE_SPARKLE_PUBLIC_ED_KEY_PLACEHOLDER";

thread_local! {
    static UPDATER_CONTROLLER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

fn plist_string(bundle: &NSBundle, key: &str) -> Option<String> {
    let key_ns = NSString::from_str(key);
    let val: Option<Retained<AnyObject>> =
        unsafe { msg_send![bundle, objectForInfoDictionaryKey: &*key_ns] };
    let val = val?;
    let cls = AnyClass::get(c"NSString")?;
    let is_str: Bool = unsafe { msg_send![&*val, isKindOfClass: cls] };
    if !is_str.as_bool() {
        return None;
    }
    let ns_str: &NSString = unsafe { &*(Retained::as_ptr(&val) as *const NSString) };
    Some(ns_str.to_string())
}

fn is_valid_feed_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://")
        && trimmed.len() > "https://a.b".len()
        && !trimmed.contains('<')
        && !trimmed.contains('>')
}

fn is_live_ed_key(key: &str) -> bool {
    let trimmed = key.trim();
    !trimmed.is_empty()
        && trimmed != ED_KEY_PLACEHOLDER
        && !trimmed.starts_with("PLACEHOLDER")
        && !trimmed.contains('<')
}

/// Dynamically loads `Contents/Frameworks/Sparkle.framework` (if bundled) and starts
/// `SPUStandardUpdaterController` when both `SUFeedURL` and a live `SUPublicEDKey`
/// are configured in `Info.plist`.
///
/// Called asynchronously a few seconds after launch so it adds 0 ms to startup.
pub fn init_if_bundled(_mtm: MainThreadMarker) -> bool {
    let already_init = UPDATER_CONTROLLER.with(|cell| cell.borrow().is_some());
    if already_init {
        return true;
    }

    let main_bundle = NSBundle::mainBundle();
    let Some(feed_url) = plist_string(&main_bundle, "SUFeedURL").filter(|u| is_valid_feed_url(u))
    else {
        return false;
    };
    let Some(_ed_key) = plist_string(&main_bundle, "SUPublicEDKey").filter(|k| is_live_ed_key(k))
    else {
        return false;
    };

    let mut spu_cls = AnyClass::get(c"SPUStandardUpdaterController");
    if spu_cls.is_none() {
        let fw_path_opt: Option<Retained<NSString>> =
            unsafe { msg_send![&main_bundle, privateFrameworksPath] };
        if let Some(fw_dir) = fw_path_opt {
            let sparkle_fw = PathBuf::from(fw_dir.to_string()).join("Sparkle.framework");
            if sparkle_fw.exists() {
                let path_ns = NSString::from_str(&sparkle_fw.to_string_lossy());
                if let Some(sp_bundle) = NSBundle::bundleWithPath(&path_ns) {
                    if unsafe { sp_bundle.load() } {
                        spu_cls = AnyClass::get(c"SPUStandardUpdaterController");
                    }
                }
            }
        }
    }

    let Some(cls) = spu_cls else {
        return false;
    };

    let controller: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        if alloc.is_null() {
            None
        } else {
            let ptr: *mut AnyObject = msg_send![
                alloc,
                initWithStartingUpdater: Bool::YES,
                updaterDelegate: std::ptr::null::<AnyObject>(),
                userDriverDelegate: std::ptr::null::<AnyObject>(),
            ];
            Retained::from_raw(ptr)
        }
    };

    if let Some(ctrl) = controller {
        eprintln!("sparkle ready — feed: {feed_url}");
        UPDATER_CONTROLLER.with(|cell| {
            *cell.borrow_mut() = Some(ctrl);
        });
        true
    } else {
        false
    }
}

/// Triggers Sparkle's interactive "Check for Updates…" flow (bound to `Cmd+U`).
pub fn check_for_updates(mtm: MainThreadMarker) {
    let _ = init_if_bundled(mtm);
    UPDATER_CONTROLLER.with(|cell| {
        if let Some(ctrl) = cell.borrow().as_ref() {
            unsafe {
                let _: () = msg_send![&**ctrl, checkForUpdates: std::ptr::null::<AnyObject>()];
            }
        }
    });
}
