//! Window titles on macOS, which are a permission, not an API call.
//!
//! Wayland hands us the focused toplevel's title for free, on the same connection as the
//! selection. macOS has no equivalent: the only way to learn the frontmost window's title is to
//! ask the **Accessibility** API for it, and that requires the user to grant clipborg
//! Accessibility in System Settings. There is no loophole —
//! `CGWindowListCopyWindowInfo` used to serve as one, and modern macOS gates window names behind
//! Screen Recording, which is a *worse* permission to ask for.
//!
//! So this degrades instead of demanding: without the grant, every entry gets an empty title, we
//! say so once at startup, and clipborg carries on. Empty is a value the rest of the program
//! already handles — the TUI renders `(no title)` and tree view groups by app alone — which makes
//! "no Accessibility permission" a slightly poorer product rather than a broken one.

use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use tracing::info;

/// `AXUIElement` attribute names. Not exported as constants by the bindings — they are plain
/// CFStrings, and these are their documented spellings.
const FOCUSED_WINDOW: &str = "AXFocusedWindow";
const TITLE: &str = "AXTitle";

/// How long one Accessibility request may take, in seconds. The default is about six, and these
/// calls run inline on the capture loop: an app that is beachballing would stall every capture
/// for that long. A title is a nicety, so give up quickly and store the clip without one.
const AX_TIMEOUT_SECS: f32 = 0.25;

/// Whether the Accessibility permission has been granted.
///
/// Deliberately the non-prompting variant: `AXIsProcessTrustedWithOptions` can raise the system's
/// "open System Settings?" dialog, and a clipboard daemon that nags at every launch is a clipboard
/// daemon that gets uninstalled. Say it once in the log and let the user decide.
pub fn accessibility_granted() -> bool {
    // SAFETY: no arguments, no memory of ours involved.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// Log the degradation exactly once, at daemon startup.
pub fn warn_if_titles_unavailable() {
    if !accessibility_granted() {
        info!(
            "no Accessibility permission: clips will be attributed by app but not by window \
             title. Grant it in System Settings → Privacy & Security → Accessibility to get \
             titles (clipborg works fine without it)."
        );
    }
}

/// The title of `pid`'s focused window, or `None` if we can't have it.
///
/// `None` is the expected answer, not an error: no permission, no focused window, an app that
/// exposes no title. Every one of those is ordinary, and the caller stores an empty title.
pub fn focused_window_title(pid: i32) -> Option<String> {
    if !accessibility_granted() {
        return None;
    }
    // SAFETY: `new_application` takes a pid and returns an owned element; the copy_attribute_value
    // calls below get a valid out-pointer, and we only read it when they report Success.
    unsafe {
        let app = AXUIElement::new_application(pid);
        // Best effort: if it fails, the default timeout applies, which is slower but not wrong.
        let _ = app.set_messaging_timeout(AX_TIMEOUT_SECS);
        let window = copy_attribute(&app, FOCUSED_WINDOW)?;
        let window = window.downcast_ref::<AXUIElement>()?;
        // Set on the window too: the timeout belongs to the element it is set on.
        let _ = window.set_messaging_timeout(AX_TIMEOUT_SECS);
        let title = copy_attribute(window, TITLE)?;
        let title = title.downcast_ref::<CFString>()?;
        Some(title.to_string())
    }
}

/// One `AXUIElementCopyAttributeValue`, with the out-pointer dance kept in one place.
///
/// # Safety
/// `element` must be a live AX element.
unsafe fn copy_attribute(element: &AXUIElement, attribute: &str) -> Option<CFRetained<CFType>> {
    let name = CFString::from_str(attribute);
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if err != AXError::Success || value.is_null() {
        return None;
    }
    // The Copy in the name means we own it.
    unsafe { Some(CFRetained::from_raw(NonNull::new(value.cast_mut())?)) }
}
