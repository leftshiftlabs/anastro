//! The system's notifications, for the web UI's thread notices: clicking one
//! shows the window on that thread.

use tauri::AppHandle;

pub fn show(app: AppHandle, title: String, body: String, path: Option<String>) {
    // Waiting for the click blocks, so each notification waits on its own thread.
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&title).body(&body);
        #[cfg(target_os = "linux")]
        n.appname("Anastro")
            .icon(&app.config().identifier)
            .action("default", "Open");
        // The installer's Start menu entry carries the identifier as its
        // AppUserModelID, which names the app in the toast.
        #[cfg(windows)]
        n.app_id(&app.config().identifier);
        let handle = match n.show() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("notifying: {e}");
                return;
            }
        };
        let open = move || match path {
            Some(path) => crate::go(&app, path),
            None => crate::show_window(&app),
        };
        // A click on a toast's body is its default response, not an action.
        #[cfg(windows)]
        let _ = handle.wait_for_response(|r: &notify_rust::NotificationResponse| {
            if matches!(r, notify_rust::NotificationResponse::Default) {
                open();
            }
        });
        #[cfg(not(windows))]
        handle.wait_for_action(|action| {
            if action == "default" {
                open();
            }
        });
    });
}
