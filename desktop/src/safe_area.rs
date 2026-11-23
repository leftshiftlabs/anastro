//! Let page backgrounds and overlays fill the screen. The UI keeps controls
//! clear of the camera and home indicator with CSS safe-area insets.

use objc2::msg_send;
use objc2::runtime::AnyObject;
use tauri::Manager as _;

pub fn install(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    // Tauri runs this callback on the main thread, where UIKit is safe to use.
    window.with_webview(|platform| unsafe {
        let webview = platform.inner().cast::<AnyObject>();
        // WKWebView's native long-press preview can open internal thread links
        // in Safari. The UI supplies its own thread actions menu. Tauri's
        // allow_link_preview builder method is currently macOS-only.
        let _: () = msg_send![webview, setAllowsLinkPreview: false];
        let parent: *mut AnyObject = msg_send![webview, superview];
        if parent.is_null() {
            return;
        }
        // The launch screen's color, light or dark, until the first page
        // supplies its own: no system white or black between them.
        let launch = objc2_foundation::NSString::from_str("LaunchBackground");
        let color: *mut AnyObject = msg_send![objc2::class!(UIColor), colorNamed: &*launch];
        if !color.is_null() {
            let mut view = parent;
            while !view.is_null() {
                let _: () = msg_send![view, setBackgroundColor: color];
                view = msg_send![view, superview];
            }
        }
        // Constraining the whole web view to safeAreaLayoutGuide leaves native
        // bands that sheets and backdrops cannot paint or animate into.
        let _: () = msg_send![webview, setTranslatesAutoresizingMaskIntoConstraints: false];
        let top: *mut AnyObject = msg_send![webview, topAnchor];
        let full_top: *mut AnyObject = msg_send![parent, topAnchor];
        let bottom: *mut AnyObject = msg_send![webview, bottomAnchor];
        let full_bottom: *mut AnyObject = msg_send![parent, bottomAnchor];
        let left: *mut AnyObject = msg_send![webview, leadingAnchor];
        let full_left: *mut AnyObject = msg_send![parent, leadingAnchor];
        let right: *mut AnyObject = msg_send![webview, trailingAnchor];
        let full_right: *mut AnyObject = msg_send![parent, trailingAnchor];
        for (anchor, full_anchor) in [
            (top, full_top),
            (bottom, full_bottom),
            (left, full_left),
            (right, full_right),
        ] {
            let constraint: *mut AnyObject =
                msg_send![anchor, constraintEqualToAnchor: full_anchor];
            let _: () = msg_send![constraint, setActive: true];
        }
        // The page already applies env(safe-area-inset-*). UIKit must not add
        // another scroll inset or shorten the viewport behind fixed overlays.
        let scroll_view: *mut AnyObject = msg_send![webview, scrollView];
        let _: () = msg_send![scroll_view, setContentInsetAdjustmentBehavior: 2isize];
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
