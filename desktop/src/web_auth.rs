//! A provider's sign-in in an `ASWebAuthenticationSession` (§11.5): GitHub
//! account links and connectors' authorization servers, which end at an
//! `anastro://` link. The session hands that link only to the app that
//! started it, so another app claiming the scheme never sees it, and it
//! shares the system browser's cookies, so a provider you're signed in to
//! doesn't ask again.

use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{ffi, msg_send, sel};
use tauri::{AppHandle, Url};

#[link(name = "AuthenticationServices", kind = "framework")]
unsafe extern "C" {}

/// The session under way, by its number, retained until it finishes. One at
/// a time: a new one cancels the last.
static RUNNING: Mutex<(usize, usize)> = Mutex::new((0, 0));
static NEXT: AtomicUsize = AtomicUsize::new(1);

type Anchor = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;

/// Start `url` in an authentication session on the main thread, and open
/// its `anastro://` link in the app when it ends there. Falls back to the
/// system browser if the session can't start.
pub fn start(app: &AppHandle, url: Url) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || unsafe {
        if !begin(&handle, &url) {
            crate::open_outside(&handle, &url);
        }
    });
}

unsafe fn begin(app: &AppHandle, url: &Url) -> bool {
    let (Some(session_class), Some(anchor)) =
        (AnyClass::get(c"ASWebAuthenticationSession"), anchor_class())
    else {
        return false;
    };
    let Ok(text) = CString::new(url.as_str()) else {
        return false;
    };
    unsafe {
        let ns_url: *mut AnyObject = msg_send![
            AnyClass::get(c"NSURL").expect("Foundation"),
            URLWithString: string(&text)
        ];
        if ns_url.is_null() {
            return false;
        }
        let back = app.clone();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        // Cancelled or failed (`callback` null, `error` set): nothing to open.
        let done = RcBlock::new(move |callback: *mut AnyObject, _error: *mut AnyObject| {
            finished(id);
            if callback.is_null() {
                return;
            }
            let text: *mut AnyObject = msg_send![callback, absoluteString];
            if let Some(url) = rust_string(text).and_then(|s| Url::parse(&s).ok()) {
                crate::open_link(&back, &url);
            }
        });
        let session: *mut AnyObject = msg_send![session_class, alloc];
        let session: *mut AnyObject = msg_send![
            session,
            initWithURL: ns_url,
            callbackURLScheme: string(c"anastro"),
            completionHandler: &*done
        ];
        if session.is_null() {
            return false;
        }
        let provider: *mut AnyObject = msg_send![anchor, new];
        let _: () = msg_send![session, setPresentationContextProvider: provider];
        // The session keeps its provider weakly: the session's lifetime
        // is the provider's, so it leaks one small object per sign-in.
        let started: Bool = msg_send![session, start];
        if !started.as_bool() {
            let _: () = msg_send![session, release];
            return false;
        }
        let mut running = RUNNING.lock().expect("sign-in session lock");
        if running.1 != 0 {
            let last = running.1 as *mut AnyObject;
            let _: () = msg_send![last, cancel];
            let _: () = msg_send![last, release];
        }
        *running = (id, session as usize);
        true
    }
}

/// Session `id` ended: let it go, unless a newer one already replaced it.
fn finished(id: usize) {
    let mut running = RUNNING.lock().expect("sign-in session lock");
    if running.0 == id && running.1 != 0 {
        unsafe {
            let _: () = msg_send![running.1 as *mut AnyObject, release];
        }
        *running = (0, 0);
    }
}

/// A class answering `presentationAnchorForWebAuthenticationSession:` with
/// the app's window, registered once.
fn anchor_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let class = *CLASS.get_or_init(|| unsafe {
        if let Some(existing) = AnyClass::get(c"AnastroAuthAnchor") {
            return existing as *const AnyClass as usize;
        }
        let Some(object) = AnyClass::get(c"NSObject") else {
            return 0;
        };
        let class = ffi::objc_allocateClassPair(object, c"AnastroAuthAnchor".as_ptr(), 0);
        if class.is_null() {
            return 0;
        }
        let protocol =
            ffi::objc_getProtocol(c"ASWebAuthenticationPresentationContextProviding".as_ptr());
        if !protocol.is_null() {
            ffi::class_addProtocol(class, protocol);
        }
        let method: Anchor = window;
        ffi::class_addMethod(
            class,
            sel!(presentationAnchorForWebAuthenticationSession:),
            std::mem::transmute::<Anchor, Imp>(method),
            c"@@:@".as_ptr(),
        );
        ffi::objc_registerClassPair(class);
        class as usize
    });
    (class != 0).then(|| unsafe { &*(class as *const AnyClass) })
}

/// The window to present over: the key window, else the first.
unsafe extern "C-unwind" fn window(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> *mut AnyObject {
    #[cfg(target_os = "macos")]
    let application = c"NSApplication";
    #[cfg(target_os = "ios")]
    let application = c"UIApplication";
    unsafe {
        let Some(class) = AnyClass::get(application) else {
            return std::ptr::null_mut();
        };
        let app: *mut AnyObject = msg_send![class, sharedApplication];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        if !key.is_null() {
            return key;
        }
        let windows: *mut AnyObject = msg_send![app, windows];
        msg_send![windows, firstObject]
    }
}

unsafe fn string(text: &CStr) -> *mut AnyObject {
    unsafe {
        msg_send![
            AnyClass::get(c"NSString").expect("Foundation"),
            stringWithUTF8String: text.as_ptr()
        ]
    }
}

unsafe fn rust_string(ns: *mut AnyObject) -> Option<String> {
    if ns.is_null() {
        return None;
    }
    unsafe {
        let utf8: *const std::ffi::c_char = msg_send![ns, UTF8String];
        (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
    }
}
