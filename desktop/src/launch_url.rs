//! The link an app is launched with. On the scene lifecycle, which iOS runs
//! the app on even without a scene manifest, a cold launch's URLs arrive in the scene's connection
//! options rather than `scene:openURLContexts:`; tao reads only the latter, so
//! an `anastro://enroll` link that starts the app would be dropped. This hands
//! them to tao's own `scene:openURLContexts:` once the scene has connected,
//! where they reach the deep-link plugin like a link opened while running.

use std::sync::OnceLock;

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel};

static WILL_CONNECT: OnceLock<Imp> = OnceLock::new();

type WillConnect = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
);

/// Call once the app is built and before it runs.
pub fn install() {
    let Some(method) = AnyClass::get(c"TaoSceneDelegate")
        .and_then(|class| class.instance_method(sel!(scene:willConnectToSession:options:)))
    else {
        return;
    };
    if WILL_CONNECT.get().is_some() {
        return;
    }
    let ours: WillConnect = will_connect;
    // SAFETY: same signature as the delegate method it wraps, which it calls.
    let original =
        unsafe { method.set_implementation(std::mem::transmute::<WillConnect, Imp>(ours)) };
    let _ = WILL_CONNECT.set(original);
}

unsafe extern "C-unwind" fn will_connect(
    this: *mut AnyObject,
    cmd: Sel,
    scene: *mut AnyObject,
    session: *mut AnyObject,
    options: *mut AnyObject,
) {
    let original = *WILL_CONNECT.get().expect("installed");
    // SAFETY: the delegate's own implementation, with its own arguments.
    unsafe {
        std::mem::transmute::<Imp, WillConnect>(original)(this, cmd, scene, session, options)
    };
    if options.is_null() {
        return;
    }
    // SAFETY: UIKit passes a UISceneConnectionOptions, whose URLContexts is
    // nil or an NSSet<UIOpenURLContext>, which is what scene:openURLContexts:
    // takes.
    unsafe {
        let contexts: *mut AnyObject = msg_send![options, URLContexts];
        if contexts.is_null() {
            return;
        }
        let count: usize = msg_send![contexts, count];
        if count > 0 {
            let _: () = msg_send![this, scene: scene, openURLContexts: contexts];
        }
    }
}
