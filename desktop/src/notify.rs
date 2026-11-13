//! The system's notifications, for the web UI's thread notices: clicking one
//! shows the window on that thread.

use tauri::AppHandle;

#[cfg(windows)]
mod windows;

pub fn show(app: AppHandle, title: String, body: String, path: Option<String>) {
    #[cfg(windows)]
    std::thread::spawn(move || {
        if let Err(e) = windows::show(&app.config().identifier, &title, &body, path.as_deref()) {
            eprintln!("notifying: {e}");
        }
    });

    // Waiting for the click blocks, so each notification waits on its own thread.
    #[cfg(not(windows))]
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
        let open = move || match path {
            Some(path) => crate::go(&app, path),
            None => crate::show_window(&app),
        };
        handle.wait_for_action(|action| {
            if action == "default" {
                open();
            }
        });
    });
}
