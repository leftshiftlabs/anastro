fn main() {
    // An ACL for the app's commands: the cluster's UI is a remote origin,
    // which may call only what a capability grants it (src/main.rs).
    const COMMANDS: &[&str] = &[
        "status",
        "retry",
        "take_link",
        "notify",
        "set_waiting",
        "set_background",
        "sign_in",
        "cancel_sign_in",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri-build");
}
