//! Native USB-serial discovery.
//!
//! Cutters that expose a USB serial port can be identified without asking the
//! operator to guess a `/dev` name. On Linux this reads the sysfs identity of
//! each `ttyUSB*` or `ttyACM*` node. Other systems fall back to the serial
//! port list, which still provides the path even without USB metadata.
//!
//! This is discovery, not a bulk-transfer implementation: a cutter that needs
//! a vendor-specific USB endpoint still requires a native USB transport.

use std::path::{Path, PathBuf};

/// Largest number of USB serial devices reported by one scan.
pub const MAX_USB_DEVICES: usize = 64;

/// Identity of one USB-serial cutter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbDevice {
    /// Serial device node, such as `/dev/ttyUSB0`.
    pub port: PathBuf,
    /// USB vendor id in sysfs form, such as `1d6b`.
    pub vendor_id: String,
    /// USB product id in sysfs form, such as `0104`.
    pub product_id: String,
    /// Manufacturer string when the device provides one.
    pub manufacturer: Option<String>,
    /// Product string when the device provides one.
    pub product: Option<String>,
    /// Serial number when the device provides one.
    pub serial_number: Option<String>,
}

impl UsbDevice {
    /// Short label for a port picker, including the USB identity.
    pub fn label(&self) -> String {
        let name = self
            .product
            .as_deref()
            .or(self.manufacturer.as_deref())
            .unwrap_or("USB serial device");
        format!(
            "{} ({}:{})",
            name,
            self.vendor_id.trim(),
            self.product_id.trim()
        )
    }

    /// Longer readout for the selected port.
    pub fn details(&self) -> String {
        let mut details = format!("USB {}:{}", self.vendor_id.trim(), self.product_id.trim());
        if let Some(manufacturer) = &self.manufacturer
            && !manufacturer.trim().is_empty()
        {
            details.push_str(" · ");
            details.push_str(manufacturer.trim());
        }
        if let Some(product) = &self.product
            && !product.trim().is_empty()
        {
            details.push_str(" · ");
            details.push_str(product.trim());
        }
        if let Some(serial) = &self.serial_number
            && !serial.trim().is_empty()
        {
            details.push_str(" · ");
            details.push_str(serial.trim());
        }
        details
    }
}

/// Discovers USB serial devices with their USB identity.
pub fn discover_usb_serial_ports() -> Vec<UsbDevice> {
    #[cfg(target_os = "linux")]
    {
        discover_usb_serial_ports_at(Path::new("/sys"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn discover_usb_serial_ports_at(sys_root: &Path) -> Vec<UsbDevice> {
    let class = sys_root.join("class").join("tty");
    let Ok(entries) = std::fs::read_dir(&class) else {
        return Vec::new();
    };
    let mut devices = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("ttyUSB") || name.starts_with("ttyACM")) {
                return None;
            }
            let device_node = PathBuf::from("/dev").join(name.as_ref());
            let device = entry.path().join("device");
            let canonical = std::fs::canonicalize(device).ok()?;
            let identity = canonical.parent()?;
            let vendor_id = read_trim(&identity.join("idVendor"))?;
            let product_id = read_trim(&identity.join("idProduct"))?;
            Some(UsbDevice {
                port: device_node,
                vendor_id,
                product_id,
                manufacturer: read_trim(&identity.join("manufacturer")),
                product: read_trim(&identity.join("product")),
                serial_number: read_trim(&identity.join("serial")),
            })
        })
        .collect::<Vec<_>>();
    devices.sort_by(|a, b| a.port.cmp(&b.port));
    devices.dedup_by(|a, b| a.port == b.port);
    devices.truncate(MAX_USB_DEVICES);
    devices
}

#[cfg(target_os = "linux")]
fn read_trim(path: &Path) -> Option<String> {
    let value = std::fs::read_to_string(path).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_usb_label_includes_the_product_and_ids() {
        let device = UsbDevice {
            port: PathBuf::from("/dev/ttyUSB0"),
            vendor_id: "1d6b".to_string(),
            product_id: "0104".to_string(),
            manufacturer: Some("Roland".to_string()),
            product: Some("CAMM-1".to_string()),
            serial_number: None,
        };

        assert_eq!(device.label(), "CAMM-1 (1d6b:0104)");
        assert_eq!(device.details(), "USB 1d6b:0104 · Roland · CAMM-1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_sysfs_identity_is_read_for_a_usb_serial_port() {
        use std::os::unix::fs::symlink;

        let root =
            std::env::temp_dir().join(format!("cutbear-usb-discovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let function = root.join("devices").join("3-1");
        let interface = function.join("3-1:1.0");
        std::fs::create_dir_all(&interface).expect("create fake USB interface");
        std::fs::create_dir_all(&function).expect("create fake USB function");
        std::fs::write(function.join("idVendor"), b"1d6b\n").expect("write vendor id");
        std::fs::write(function.join("idProduct"), b"0104\n").expect("write product id");
        std::fs::write(function.join("manufacturer"), b"Roland\n").expect("write manufacturer");
        std::fs::write(function.join("product"), b"CAMM-1 CM-24\n").expect("write product");
        let tty = root.join("class").join("tty").join("ttyUSB0");
        std::fs::create_dir_all(&tty).expect("create fake tty class");
        symlink(&interface, tty.join("device")).expect("link fake USB device");

        let devices = discover_usb_serial_ports_at(&root);

        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].port, Path::new("/dev/ttyUSB0"));
        assert_eq!(devices[0].vendor_id, "1d6b");
        assert_eq!(devices[0].product_id, "0104");
        assert_eq!(devices[0].product.as_deref(), Some("CAMM-1 CM-24"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
