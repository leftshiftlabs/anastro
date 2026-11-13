//! Keep every cluster UI version inside the phone's safe area. The web view
//! then reports zero CSS insets, since its viewport is already unobscured.

use objc2::msg_send;
use objc2::runtime::AnyObject;
use tauri::Manager as _;

pub fn install(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    // Tauri runs this callback on the main thread, where UIKit is safe to use.
    window.with_webview(|platform| unsafe {
        let webview = platform.inner().cast::<AnyObject>();
        let parent: *mut AnyObject = msg_send![webview, superview];
        if parent.is_null() {
            return;
        }
        let guide: *mut AnyObject = msg_send![parent, safeAreaLayoutGuide];
        let _: () = msg_send![webview, setTranslatesAutoresizingMaskIntoConstraints: false];
        let top: *mut AnyObject = msg_send![webview, topAnchor];
        let safe_top: *mut AnyObject = msg_send![guide, topAnchor];
        let bottom: *mut AnyObject = msg_send![webview, bottomAnchor];
        let safe_bottom: *mut AnyObject = msg_send![guide, bottomAnchor];
        let left: *mut AnyObject = msg_send![webview, leadingAnchor];
        let safe_left: *mut AnyObject = msg_send![guide, leadingAnchor];
        let right: *mut AnyObject = msg_send![webview, trailingAnchor];
        let safe_right: *mut AnyObject = msg_send![guide, trailingAnchor];
        for (anchor, safe_anchor) in [
            (top, safe_top),
            (bottom, safe_bottom),
            (left, safe_left),
            (right, safe_right),
        ] {
            let constraint: *mut AnyObject =
                msg_send![anchor, constraintEqualToAnchor: safe_anchor];
            let _: () = msg_send![constraint, setActive: true];
        }
    })
}

/// Match the page's CSS background throughout the native area behind it.
/// WKWebView's under-page color can remain the system default when Wry
/// configures a transparent web view, so the page supplies its rendered color.
pub fn set_background(window: &tauri::WebviewWindow, rgba: [u8; 4]) -> tauri::Result<()> {
    let diagnostic = std::env::var_os("ANASTRO_DIAGNOSTICS")
        .and_then(|_| window.app_handle().path().app_cache_dir().ok())
        .map(|directory| directory.join("native-background.json"));
    window.with_webview(move |platform| unsafe {
        let color: *mut AnyObject = msg_send![objc2::class!(UIColor),
            colorWithRed: f64::from(rgba[0]) / 255.0,
            green: f64::from(rgba[1]) / 255.0,
            blue: f64::from(rgba[2]) / 255.0,
            alpha: f64::from(rgba[3]) / 255.0];
        let webview = platform.inner().cast::<AnyObject>();
        let mut view: *mut AnyObject = msg_send![webview, superview];
        let mut painted = 0;
        while !view.is_null() {
            let _: () = msg_send![view, setBackgroundColor: color];
            painted += 1;
            view = msg_send![view, superview];
        }
        if let Some(file) = diagnostic {
            if let Some(directory) = file.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            let _ = std::fs::write(
                file,
                format!("{{\"color\":{rgba:?},\"painted_views\":{painted}}}"),
            );
        }
    })
}
