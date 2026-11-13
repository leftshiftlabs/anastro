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
        let handle = match n.show() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("notifying: {e}");
                return;
            }
        };
        handle.wait_for_action(|action| {
            if action == "default" {
                match path {
                    Some(path) => crate::go(&app, path),
                    None => crate::show_window(&app),
                }
            }
        });
    });
}
