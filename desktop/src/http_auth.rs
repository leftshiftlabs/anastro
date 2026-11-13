//! Answer the loopback proxy's HTTP Basic challenge inside WKWebView.
//! Credentials stay in native memory and are scoped to this web view's origin.

use std::sync::Mutex;

use block2::Block;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{ffi, msg_send, sel};
use objc2_foundation::{
    NSString, NSURLAuthenticationChallenge, NSURLAuthenticationMethodHTTPBasic, NSURLCredential,
    NSURLCredentialPersistence, NSURLProtectionSpaceHTTP, NSURLSessionAuthChallengeDisposition,
};

#[derive(Clone)]
struct Credential {
    webview: usize,
    host: String,
    port: u16,
    user: String,
    password: String,
}

static CREDENTIAL: Mutex<Option<Credential>> = Mutex::new(None);

type Completion = Block<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>;
type ChallengeHandler = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    &NSURLAuthenticationChallenge,
    &Completion,
);

pub fn install(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|platform| unsafe {
        let webview = platform.inner().cast::<AnyObject>();
        let delegate: *mut AnyObject = msg_send![webview, navigationDelegate];
        if delegate.is_null() {
            return;
        }
        let class = (*delegate).class();
        let selector = sel!(webView:didReceiveAuthenticationChallenge:completionHandler:);
        if class.instance_method(selector).is_none() {
            let handler: ChallengeHandler = challenge;
            // Add the optional WKNavigationDelegate method to Wry's existing
            // delegate, retaining its navigation callbacks and Rust-owned ivars.
            ffi::class_addMethod(
                (class as *const AnyClass).cast_mut(),
                selector,
                std::mem::transmute::<ChallengeHandler, Imp>(handler),
                c"v@:@@@?".as_ptr(),
            );
        }
        // WebKit caches which optional methods the delegate implements.
        let _: () = msg_send![webview, setNavigationDelegate: std::ptr::null_mut::<AnyObject>()];
        let _: () = msg_send![webview, setNavigationDelegate: delegate];
    })
}

pub fn prepare(window: &tauri::WebviewWindow, url: &mut tauri::Url) -> tauri::Result<()> {
    let Some(host) = url
        .host_str()
        .filter(|host| url.scheme() == "http" && anastroctl_lib::ui::is_proxy_hostname(host))
    else {
        return Ok(());
    };
    let (Some(port), Some(password)) = (url.port(), url.password()) else {
        return Ok(());
    };
    let credential = Credential {
        webview: 0,
        host: host.to_owned(),
        port,
        user: url.username().to_owned(),
        password: password.to_owned(),
    };
    let _ = url.set_password(None);
    let _ = url.set_username("");
    // Both this callback and the subsequent navigate run on Tauri's main
    // thread, in order, before WebKit can issue the challenge.
    window.with_webview(move |platform| {
        if let Ok(mut saved) = CREDENTIAL.lock() {
            *saved = Some(Credential {
                webview: platform.inner() as usize,
                ..credential
            });
        }
    })
}

unsafe extern "C-unwind" fn challenge(
    _: *mut AnyObject,
    _: Sel,
    webview: *mut AnyObject,
    challenge: &NSURLAuthenticationChallenge,
    completion: &Completion,
) {
    let space = challenge.protectionSpace();
    let saved = CREDENTIAL.lock().ok().and_then(|saved| saved.clone());
    let credential = saved.filter(|saved| {
        saved.webview == webview as usize
            && !space.isProxy()
            && space.host().to_string() == saved.host
            && space.port() == saved.port as isize
            && space
                .protocol()
                .is_some_and(|p| p.isEqualToString(unsafe { NSURLProtectionSpaceHTTP }))
            && space
                .authenticationMethod()
                .isEqualToString(unsafe { NSURLAuthenticationMethodHTTPBasic })
    });
    if let Some(saved) = credential {
        if challenge.previousFailureCount() > 0 {
            completion.call((
                NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                std::ptr::null_mut(),
            ));
            return;
        }
        let credential = NSURLCredential::credentialWithUser_password_persistence(
            &NSString::from_str(&saved.user),
            &NSString::from_str(&saved.password),
            NSURLCredentialPersistence::ForSession,
        );
        completion.call((
            NSURLSessionAuthChallengeDisposition::UseCredential,
            &*credential as *const _ as *mut _,
        ));
    } else {
        completion.call((
            NSURLSessionAuthChallengeDisposition::PerformDefaultHandling,
            std::ptr::null_mut(),
        ));
    }
}
