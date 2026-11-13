//! The menu bar (macOS) or panel (Linux) icon: how many threads wait on you,
//! which cluster the window shows, and a way back to the window once it's
//! closed, since closing it only hides it.

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager as _, Wry};

use crate::cluster::Status;

const ID: &str = "anastro";

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    let icon = Image::from_bytes(include_bytes!("../icons/tray-template.png"))?;
    #[cfg(not(target_os = "macos"))]
    let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id(ID)
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .tooltip("Anastro")
        .menu(&menu(app)?)
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
        .build(app)?;
    Ok(())
}

/// Show what changed: the cluster's status, the count, the contexts.
pub fn update(app: &AppHandle) {
    let Some(tray) = app.tray_by_id(ID) else {
        return;
    };
    let waiting = crate::cluster(app).waiting();
    let _ = tray.set_title((waiting > 0).then(|| waiting.to_string()));
    if let Ok(menu) = menu(app) {
        let _ = tray.set_menu(Some(menu));
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_badge_count((waiting > 0).then_some(i64::from(waiting)));
    }
}

fn menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let cluster = crate::cluster(app);
    let context = cluster.context();
    let at = context.as_deref().unwrap_or("the cluster");
    let status = match cluster.status() {
        Status::Connecting => format!("Connecting to {at}…"),
        Status::Ready { user } => format!("{user} on {at}"),
        Status::Failed { .. } => format!("Couldn't reach {at}"),
    };
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(
        app,
        "open",
        "Open Anastro",
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::new(app, status, false, None::<&str>)?)?;
    let waiting = cluster.waiting();
    if waiting > 0 {
        let text = if waiting == 1 {
            "1 thread needs you".to_owned()
        } else {
            format!("{waiting} threads need you")
        };
        menu.append(&MenuItem::new(app, text, false, None::<&str>)?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    let contexts = cluster.contexts();
    if contexts.len() > 1 {
        let sub = Submenu::new(app, "Cluster", true)?;
        for name in contexts {
            let on = context.as_deref() == Some(name.as_str());
            sub.append(&CheckMenuItem::with_id(
                app,
                format!("context:{name}"),
                &name,
                true,
                on,
                None::<&str>,
            )?)?;
        }
        menu.append(&sub)?;
    }
    menu.append(&MenuItem::with_id(
        app,
        "reload",
        "Reload",
        true,
        None::<&str>,
    )?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        "quit",
        "Quit Anastro",
        true,
        None::<&str>,
    )?)?;
    Ok(menu)
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => crate::show_window(app),
        "reload" => crate::reload(app),
        "quit" => app.exit(0),
        _ => {
            if let Some(name) = id.strip_prefix("context:") {
                crate::use_context(app, name.to_owned());
            }
        }
    }
}
