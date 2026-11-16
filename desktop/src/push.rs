//! Push notifications on the phone (§15.7): the cluster tells APNs, with the
//! operator's key, when a thread waits on you, failed or finished, and APNs
//! tells the phone, the app running or not.
//!
//! Once connected, the app asks to show notifications and registers for
//! remote ones; iOS hands the device token to the app delegate, and the app
//! sends it to the cluster under its device key (`PUT /v1/auth/devices/push`).
//! Tapping a notification opens its thread. Notifications aren't shown while
//! the app is in front: the web UI tells you itself. The badge is the count
//! of threads waiting, from a push or from the UI while it's open.
//!
//! tao's `AppDelegate` is the app's delegate, and the notification center's:
//! the methods are added to its class once it's registered, before the app
//! launches, and the center's delegate is set as launching finishes, so a tap
//! that launched the app reaches it.

use std::ffi::CStr;
use std::sync::{Arc, Mutex, OnceLock};

use anastroctl_lib::remote::Session;
use block2::{Block, RcBlock};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Imp, Sel};
use objc2::{class, msg_send, sel};
use tauri::{AppHandle, Url};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

static APP: OnceLock<AppHandle> = OnceLock::new();
static DID_FINISH: OnceLock<Imp> = OnceLock::new();

/// The device token, the session to send it on, and what was last sent.
struct State {
    token: Option<String>,
    session: Option<Arc<Session>>,
    sent: Option<(String, usize)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    token: None,
    session: None,
    sent: None,
});

type DidFinish =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool;
type TwoArgs = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
type WithHandler = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
);

/// Call once the app is built (tao has registered `AppDelegate`) and before it runs.
pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let Some(class) = AnyClass::get(c"AppDelegate") else {
        return;
    };
    if DID_FINISH.get().is_some() {
        return;
    }
    let cls = class as *const AnyClass as *mut AnyClass;
    // SAFETY: each implementation has the signature its type encoding
    // describes, and the class is tao's own, registered and not yet used.
    unsafe {
        let add = |name: Sel, imp: Imp, types: &CStr| {
            objc2::ffi::class_addMethod(cls, name, imp, types.as_ptr());
        };
        add(
            sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:),
            std::mem::transmute::<TwoArgs, Imp>(registered),
            c"v@:@@",
        );
        add(
            sel!(application:didFailToRegisterForRemoteNotificationsWithError:),
            std::mem::transmute::<TwoArgs, Imp>(not_registered),
            c"v@:@@",
        );
        add(
            sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
            std::mem::transmute::<WithHandler, Imp>(will_present),
            c"v@:@@@?",
        );
        add(
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            std::mem::transmute::<WithHandler, Imp>(did_receive),
            c"v@:@@@?",
        );
        if let Some(protocol) = AnyProtocol::get(c"UNUserNotificationCenterDelegate") {
            objc2::ffi::class_addProtocol(cls, protocol);
        }
        if let Some(method) =
            class.instance_method(sel!(application:didFinishLaunchingWithOptions:))
        {
            let ours: DidFinish = did_finish;
            let original = method.set_implementation(std::mem::transmute::<DidFinish, Imp>(ours));
            let _ = DID_FINISH.set(original);
        }
    }
}

unsafe extern "C-unwind" fn did_finish(
    this: *mut AnyObject,
    cmd: Sel,
    application: *mut AnyObject,
    options: *mut AnyObject,
) -> Bool {
    let original = *DID_FINISH.get().expect("installed");
    // SAFETY: the delegate's own implementation, with its own arguments; then
    // the notification center, which keeps its delegate weakly: the app
    // delegate lives as long as the app.
    unsafe {
        let launched =
            std::mem::transmute::<Imp, DidFinish>(original)(this, cmd, application, options);
        let center: *mut AnyObject =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let _: () = msg_send![center, setDelegate: this];
        launched
    }
}

/// The phone is connected to its cluster: ask to notify, register, and send
/// the token when there is one.
pub fn connected(session: Arc<Session>) {
    STATE.lock().unwrap().session = Some(session);
    send();
    let Some(app) = APP.get() else {
        return;
    };
    let _ = app.run_on_main_thread(|| {
        // SAFETY: UIKit and UserNotifications on the main thread, with
        // arguments of the types their selectors take.
        unsafe {
            let center: *mut AnyObject =
                msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
            // Badge, sound and alert.
            let asked = RcBlock::new(|_granted: Bool, _error: *mut AnyObject| {});
            let _: () = msg_send![center, requestAuthorizationWithOptions: 7usize, completionHandler: &*asked];
            let application: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
            let _: () = msg_send![application, registerForRemoteNotifications];
        }
    });
}

/// The count of threads waiting, on the app's icon.
pub fn set_badge(count: u32) {
    let Some(app) = APP.get() else {
        return;
    };
    let _ = app.run_on_main_thread(move || {
        // SAFETY: setBadgeCount:withCompletionHandler: (iOS 16) takes an
        // NSInteger and a nullable block.
        unsafe {
            let center: *mut AnyObject =
                msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
            let done: Option<&Block<dyn Fn(*mut AnyObject)>> = None;
            let _: () =
                msg_send![center, setBadgeCount: count as isize, withCompletionHandler: done];
        }
    });
}

unsafe extern "C-unwind" fn registered(
    _this: *mut AnyObject,
    _cmd: Sel,
    _application: *mut AnyObject,
    token: *mut AnyObject,
) {
    if token.is_null() {
        return;
    }
    // SAFETY: iOS passes the token as NSData, whose bytes are `length` long.
    let bytes = unsafe {
        let len: usize = msg_send![token, length];
        let ptr: *const u8 = msg_send![token, bytes];
        if ptr.is_null() {
            return;
        }
        std::slice::from_raw_parts(ptr, len).to_vec()
    };
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    STATE.lock().unwrap().token = Some(hex);
    send();
}

unsafe extern "C-unwind" fn not_registered(
    _this: *mut AnyObject,
    _cmd: Sel,
    _application: *mut AnyObject,
    error: *mut AnyObject,
) {
    // SAFETY: an NSError, whose description is an NSString.
    let why = unsafe { describe(error) };
    eprintln!("registering for push notifications: {why}");
}

/// In front, the web UI tells you itself: show nothing.
unsafe extern "C-unwind" fn will_present(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    _notification: *mut AnyObject,
    handler: *mut AnyObject,
) {
    if handler.is_null() {
        return;
    }
    // SAFETY: UserNotifications passes a void (^)(UNNotificationPresentationOptions).
    unsafe { (*(handler as *const Block<dyn Fn(usize)>)).call((0,)) };
}

/// Tapped: open its thread.
unsafe extern "C-unwind" fn did_receive(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    response: *mut AnyObject,
    handler: *mut AnyObject,
) {
    // SAFETY: a UNNotificationResponse, whose notification's request's
    // content has a userInfo dictionary of the payload's own keys.
    let link = unsafe {
        let notification: *mut AnyObject = msg_send![response, notification];
        let request: *mut AnyObject = msg_send![notification, request];
        let content: *mut AnyObject = msg_send![request, content];
        let info: *mut AnyObject = msg_send![content, userInfo];
        let key = objc2_foundation::NSString::from_str("link");
        let value: *mut AnyObject = msg_send![info, objectForKey: &*key];
        string(value)
    };
    if let (Some(app), Some(url)) = (APP.get(), link.and_then(|l| Url::parse(&l).ok()))
        && let Some(path) = crate::link_path(&url)
    {
        crate::go(app, path);
    }
    if !handler.is_null() {
        // SAFETY: UserNotifications passes a void (^)(void).
        unsafe { (*(handler as *const Block<dyn Fn()>)).call(()) };
    }
}

/// An NSString's contents, or None for nil or anything else.
unsafe fn string(value: *mut AnyObject) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: checked to be an NSString before its UTF-8 is read.
    unsafe {
        let is_string: bool = msg_send![value, isKindOfClass: class!(NSString)];
        if !is_string {
            return None;
        }
        let utf8: *const std::ffi::c_char = msg_send![value, UTF8String];
        (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
    }
}

unsafe fn describe(object: *mut AnyObject) -> String {
    if object.is_null() {
        return "unknown error".into();
    }
    // SAFETY: every NSObject has a description.
    unsafe {
        let description: *mut AnyObject = msg_send![object, description];
        string(description).unwrap_or_else(|| "unknown error".into())
    }
}

/// Send the token on the session, once per token and session.
fn send() {
    let (token, session) = {
        let mut state = STATE.lock().unwrap();
        let (Some(token), Some(session)) = (state.token.clone(), state.session.clone()) else {
            return;
        };
        let key = (token.clone(), Arc::as_ptr(&session) as usize);
        if state.sent.as_ref() == Some(&key) {
            return;
        }
        state.sent = Some(key);
        (token, session)
    };
    tauri::async_runtime::spawn(async move {
        let body = serde_json::json!({ "token": token, "sandbox": sandbox() });
        let sent: anyhow::Result<serde_json::Value> = session
            .call(
                None,
                anastro_iroh_transport::Method::PUT,
                "/v1/auth/devices/push",
                Some(&body),
            )
            .await;
        if let Err(e) = sent {
            eprintln!("sending the push token: {e:#}");
            STATE.lock().unwrap().sent = None;
        }
    });
}

/// Whether APNs's sandbox issued the token: the simulator, or an app whose
/// provisioning profile says `aps-environment` is `development`. An App
/// Store or TestFlight build has no profile in it, and production tokens.
/// The cluster tries the other environment if this is wrong.
fn sandbox() -> bool {
    if cfg!(target_abi = "sim") {
        return true;
    }
    let profile = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read(exe.parent()?.join("embedded.mobileprovision")).ok());
    profile.is_some_and(|p| aps_environment(&p) == Some("development"))
}

/// `aps-environment` in a provisioning profile: CMS-signed, with its plist
/// as plain text inside.
fn aps_environment(profile: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(profile).ok().or_else(|| {
        let start = profile.windows(5).position(|w| w == b"<?xml")?;
        let end = profile.windows(8).rposition(|w| w == b"</plist>")? + 8;
        std::str::from_utf8(profile.get(start..end)?).ok()
    })?;
    let after = &text[text.find("<key>aps-environment</key>")? + 26..];
    let value = &after[after.find("<string>")? + 8..];
    Some(value[..value.find("</string>")?].trim())
}
