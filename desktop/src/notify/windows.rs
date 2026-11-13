//! Let Windows open the notification's link, including from Notification
//! Center after its banner expires or the app quits. A live Activated event
//! handler alone cannot handle those later clicks.

use ::windows::Data::Xml::Dom::XmlDocument;
use ::windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use ::windows::core::{HSTRING, h};

pub(super) fn show(
    app_id: &str,
    title: &str,
    body: &str,
    path: Option<&str>,
) -> ::windows::core::Result<()> {
    let doc = XmlDocument::new()?;
    let toast = doc.CreateElement(h!("toast"))?;
    toast.SetAttribute(h!("activationType"), h!("protocol"))?;
    toast.SetAttribute(h!("launch"), &HSTRING::from(launch_uri(path)))?;
    let visual = doc.CreateElement(h!("visual"))?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    for text in [title, body] {
        let element = doc.CreateElement(h!("text"))?;
        element.SetInnerText(&HSTRING::from(text))?;
        binding.AppendChild(&element)?;
    }
    visual.AppendChild(&binding)?;
    toast.AppendChild(&visual)?;
    doc.AppendChild(&toast)?;
    let notification = ToastNotification::CreateToastNotification(&doc)?;
    // The installer sets this AppUserModelID on the Start menu shortcut.
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&notification)
}

fn launch_uri(path: Option<&str>) -> String {
    path.filter(|p| *p != "/" && p.starts_with('/') && !p.starts_with("//"))
        .and_then(|p| tauri::Url::parse(&format!("anastro:/{p}")).ok())
        // A notification may name a UI page, never propose a new sign-in.
        .filter(|url| url.host_str() != Some("enroll") && crate::link_path(url).is_some())
        .map_or_else(|| "anastro://open".to_owned(), |url| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::launch_uri;

    #[test]
    fn launches_only_pages_of_this_app() {
        assert_eq!(
            launch_uri(Some("/projects/p1/threads/t-2")),
            "anastro://projects/p1/threads/t-2"
        );
        for path in [
            None,
            Some("/"),
            Some("https://example.com"),
            Some("//example.com"),
            Some("/enroll#code"),
            Some("/projects/a%2Fb"),
        ] {
            assert_eq!(launch_uri(path), "anastro://open");
        }
    }
}
