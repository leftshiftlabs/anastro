//! Dedicated Linux workers assign whole PCI devices through VFIO. USB
//! passthrough means a dedicated USB controller; host device nodes are unsafe.
use anyhow::{Context, ensure};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn exclusive(cap: &str) -> bool {
    cap.starts_with("gpu:") || cap.starts_with("usb:")
}

#[derive(Debug, Clone, Default)]
pub struct Devices(BTreeMap<String, PathBuf>);

impl Devices {
    pub fn load(entries: &[String], dedicated: bool) -> anyhow::Result<Self> {
        ensure!(
            entries.is_empty() || dedicated,
            "GPU/USB passthrough requires a dedicated worker"
        );
        ensure!(
            entries.is_empty() || cfg!(target_os = "linux"),
            "VFIO passthrough is supported on Linux only"
        );
        let mut devices = BTreeMap::new();
        for entry in entries {
            let (name, path) = entry.split_once('=').context(
                "--device expects gpu:<name>=<PCI sysfs path> or usb:<name>=<PCI sysfs path>",
            )?;
            ensure!(
                exclusive(name) && name.len() > 4,
                "invalid device capability {name}"
            );
            let id = path
                .strip_prefix("/sys/bus/pci/devices/")
                .context("passthrough needs a PCI sysfs path; USB needs a whole VFIO controller")?;
            ensure!(
                id.len() == 12
                    && id.bytes().enumerate().all(|(i, b)| match i {
                        4 | 7 => b == b':',
                        10 => b == b'.',
                        _ => b.is_ascii_hexdigit(),
                    }),
                "invalid PCI device address"
            );
            ensure!(
                !devices
                    .values()
                    .any(|p: &PathBuf| p == &PathBuf::from(path)),
                "a device is listed twice"
            );
            ensure!(
                devices
                    .insert(name.to_owned(), PathBuf::from(path))
                    .is_none(),
                "duplicate device capability"
            );
        }
        Ok(Self(devices))
    }
    pub fn capabilities(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }
    pub fn paths(&self, caps: &[String]) -> anyhow::Result<Vec<PathBuf>> {
        caps.iter()
            .filter(|c| exclusive(c))
            .map(|c| {
                self.0
                    .get(c)
                    .cloned()
                    .with_context(|| format!("this worker has no passthrough device {c}"))
            })
            .collect()
    }
    /// Never rebind live host devices. Operators must isolate the IOMMU group
    /// and bind every member to vfio-pci before enabling it in configuration.
    pub fn validate_paths(&self, paths: &[PathBuf]) -> anyhow::Result<()> {
        for path in paths {
            let driver = std::fs::read_link(path.join("driver"))
                .context("the passthrough device has no bound driver")?;
            ensure!(
                driver.file_name().is_some_and(|n| n == "vfio-pci"),
                "{} must already be bound to vfio-pci",
                path.display()
            );
            let group = path.join("iommu_group/devices");
            for member in
                std::fs::read_dir(&group).context("passthrough requires an isolated IOMMU group")?
            {
                let member = member?.path();
                let driver = std::fs::read_link(member.join("driver"))?;
                ensure!(
                    driver.file_name().is_some_and(|n| n == "vfio-pci"),
                    "every IOMMU group member must be bound to vfio-pci"
                );
                let canonical = std::fs::canonicalize(&member)?;
                ensure!(
                    paths
                        .iter()
                        .any(|p| std::fs::canonicalize(p).ok().as_ref() == Some(&canonical)),
                    "assign every member of an IOMMU group to the same machine"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_unsafe_combinations_and_unknown_devices() {
        let entries = vec!["usb:lab=/sys/bus/pci/devices/0000:02:00.0".into()];
        assert!(Devices::load(&entries, false).is_err());
        assert!(Devices::load(&["usb:lab=/dev/bus/usb/001/002".into()], true).is_err());
        assert!(Devices::default().paths(&["gpu:missing".into()]).is_err());
        #[cfg(target_os = "linux")]
        assert_eq!(
            Devices::load(&entries, true).unwrap().capabilities(),
            ["usb:lab"]
        );
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    #[test]
    fn requires_every_group_member_and_never_rebinds_host_drivers() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("0000:01:00.0");
        let b = dir.path().join("0000:01:00.1");
        let group = dir.path().join("group");
        std::fs::create_dir_all(group.join("devices")).unwrap();
        for dev in [&a, &b] {
            std::fs::create_dir(dev).unwrap();
            symlink("/fake/drivers/vfio-pci", dev.join("driver")).unwrap();
            symlink(&group, dev.join("iommu_group")).unwrap();
            symlink(dev, group.join("devices").join(dev.file_name().unwrap())).unwrap();
        }
        let devices = Devices(BTreeMap::from([
            ("gpu:compute".into(), a.clone()),
            ("gpu:audio".into(), b.clone()),
        ]));
        assert!(devices.validate_paths(std::slice::from_ref(&a)).is_err());
        devices.validate_paths(&[a.clone(), b.clone()]).unwrap();
        std::fs::remove_file(b.join("driver")).unwrap();
        symlink("/fake/drivers/host-gpu", b.join("driver")).unwrap();
        assert!(devices.validate_paths(&[a, b.clone()]).is_err());
        assert_eq!(
            std::fs::read_link(b.join("driver")).unwrap(),
            PathBuf::from("/fake/drivers/host-gpu")
        );
    }
}
