//! What this device says about itself to the cluster (`DeviceInfo`): its
//! kind, hostname, OS and model, so the device list tells a phone from a
//! laptop.

use anastro_api_types::{DeviceInfo, DeviceKind};

/// This device, as `client` (e.g. `anastroctl 0.4.0`) describes it.
pub fn info(client: &str) -> DeviceInfo {
    let model = model();
    DeviceInfo {
        kind: Some(kind(model.as_deref())),
        hostname: hostname(),
        os: Some(std::env::consts::OS.to_owned()),
        os_version: os_version(),
        model,
        arch: Some(std::env::consts::ARCH.to_owned()),
        client: Some(client.to_owned()),
    }
}

/// One line for a person: `iPhone17,1 · ios 26.1 · franks-iphone`.
pub fn describe(info: &DeviceInfo) -> String {
    let os = match (&info.os, &info.os_version) {
        (Some(os), Some(v)) if !v.contains(' ') => Some(format!("{os} {v}")),
        (_, Some(v)) => Some(v.clone()),
        (os, None) => os.clone(),
    };
    [info.model.clone(), os, info.hostname.clone()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn kind(model: Option<&str>) -> DeviceKind {
    match std::env::consts::OS {
        "ios" if model.is_some_and(|m| m.starts_with("iPad")) => DeviceKind::Tablet,
        "ios" | "android" => DeviceKind::Phone,
        _ => DeviceKind::Computer,
    }
}

/// The hostname, without mDNS's `.local`. None where the OS hides it
/// (`localhost`, as iOS answers).
pub fn hostname() -> Option<String> {
    let name = raw_hostname()?;
    let name = name.trim();
    let name = name.strip_suffix(".local").unwrap_or(name);
    (!name.is_empty() && name != "localhost").then(|| name.to_owned())
}

#[cfg(unix)]
fn raw_hostname() -> Option<String> {
    rustix::system::uname()
        .nodename()
        .to_str()
        .ok()
        .map(str::to_owned)
}

#[cfg(windows)]
fn raw_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(not(any(unix, windows)))]
fn raw_hostname() -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    let s = String::from_utf8(out.stdout).ok()?;
    let s = s.trim();
    (out.status.success() && !s.is_empty()).then(|| s.to_owned())
}

#[cfg(target_os = "macos")]
fn os_version() -> Option<String> {
    sysctl("kern.osproductversion")
}

#[cfg(target_os = "macos")]
fn model() -> Option<String> {
    sysctl("hw.model")
}

/// No processes to run here, and `uname`'s release is Darwin's: the app
/// fills it in.
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
fn os_version() -> Option<String> {
    None
}

/// `uname`'s machine is the model on an iPhone or iPad (`iPhone17,1`).
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
fn model() -> Option<String> {
    let machine = rustix::system::uname().machine().to_str().ok()?.to_owned();
    (!machine.is_empty()).then_some(machine)
}

#[cfg(target_os = "linux")]
fn os_version() -> Option<String> {
    let release = std::fs::read_to_string("/etc/os-release").ok()?;
    os_release_field(&release, "PRETTY_NAME").or_else(|| os_release_field(&release, "VERSION_ID"))
}

#[cfg(target_os = "linux")]
fn os_release_field(release: &str, key: &str) -> Option<String> {
    release.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix('=')?;
        let value = value.trim().trim_matches('"').trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

#[cfg(target_os = "linux")]
fn model() -> Option<String> {
    let read = |f: &str| {
        let s = std::fs::read_to_string(format!("/sys/devices/virtual/dmi/id/{f}")).ok()?;
        let s = s.trim();
        (!s.is_empty() && !s.eq_ignore_ascii_case("To Be Filled By O.E.M.")).then(|| s.to_owned())
    };
    // Lenovo puts the marketing name in product_version, a part number in product_name.
    match (
        read("sys_vendor"),
        read("product_version"),
        read("product_name"),
    ) {
        (Some(v), Some(version), _) if v.eq_ignore_ascii_case("LENOVO") => Some(version),
        (_, _, name) => name,
    }
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
fn os_version() -> Option<String> {
    None
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
fn model() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_in_a_line() {
        let info = DeviceInfo {
            kind: Some(DeviceKind::Phone),
            hostname: Some("pocket".into()),
            os: Some("ios".into()),
            os_version: Some("26.1".into()),
            model: Some("iPhone17,1".into()),
            ..DeviceInfo::default()
        };
        assert_eq!(describe(&info), "iPhone17,1 · ios 26.1 · pocket");
        let linux = DeviceInfo {
            os: Some("linux".into()),
            os_version: Some("NixOS 25.05 (Warbler)".into()),
            ..DeviceInfo::default()
        };
        assert_eq!(describe(&linux), "NixOS 25.05 (Warbler)");
        assert_eq!(describe(&DeviceInfo::default()), "");
    }

    #[test]
    fn describes_this_machine() {
        let info = info("anastroctl test");
        assert_eq!(info.os.as_deref(), Some(std::env::consts::OS));
        assert_eq!(info.client.as_deref(), Some("anastroctl test"));
        assert!(info.kind.is_some());
        #[cfg(target_os = "macos")]
        {
            assert_eq!(info.kind, Some(DeviceKind::Computer));
            assert!(info.os_version.is_some());
            assert!(info.model.is_some());
        }
    }
}
