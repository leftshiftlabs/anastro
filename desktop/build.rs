fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        bundle_phone_ui();
    }
    // An ACL for the app's commands: the cluster's UI is a remote origin,
    // which may call only what a capability grants it (src/main.rs).
    const COMMANDS: &[&str] = &[
        "status",
        "retry",
        "take_link",
        "remember_path",
        "notify",
        "set_waiting",
        "set_background",
        "sign_in",
        "cancel_sign_in",
        "create_github_app",
        "open_external",
        "open_auth",
        "push_status",
        "push_enable",
        "push_open_settings",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri-build");
}

/// Embed the production UI in the phone binary, independently of the Mac
/// and the UI version currently served by the cluster.
fn bundle_phone_ui() {
    use std::fmt::Write as _;
    use std::path::Path;

    fn collect(root: &Path, directory: &Path, files: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).expect("reading built phone UI") {
            let path = entry.expect("reading UI entry").path();
            if path.is_dir() {
                collect(root, &path, files);
            } else if path.is_file() {
                files.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/dist");
    assert!(
        root.join("index.html").is_file(),
        "Build web/dist before building the iOS app: pnpm --filter @anastro/web build"
    );
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut source =
        String::from("fn bundled_ui(path: &str) -> Option<&'static [u8]> {\nmatch path {\n");
    for file in files {
        writeln!(
            source,
            "{file:?} => Some(include_bytes!({:?})),",
            root.join(&file)
        )
        .unwrap();
    }
    source.push_str("_ => None,\n}\n}\n");
    std::fs::write(
        Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("phone_ui.rs"),
        source,
    )
    .expect("embedding phone UI");
}
