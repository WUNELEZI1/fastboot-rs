//! Device discovery and connection: USB enumeration plus network (`tcp:` / `udp:`)
//! specs handled by the WinUSB fastboot client.

use crate::error::Result;
use crate::i18n;
use crate::usb::FastbootClient as UsbFastbootClient;

/// Client type used by device command dispatch (WinUSB on Windows, nusb elsewhere).
pub(crate) type FastbootClient = UsbFastbootClient;

/// List connected devices in native fastboot format: <serial>\t<state>.
pub(crate) fn list_devices(long: bool) -> Result<()> {
    let mut devices = FastbootClient::enumerate()?;
    // Enumeration may be briefly empty (replug/reboot); retry a few times to smooth jitter
    for _ in 0..2 {
        if !devices.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        devices = FastbootClient::enumerate()?;
    }
    if devices.is_empty() {
        return Ok(());
    }
    for d in &devices {
        let sn = d.serial_number.clone().unwrap_or_default();
        if long {
            println!("{sn}\tfastboot\t{}", d.device_name);
        } else {
            println!("{sn}\tfastboot");
        }
    }
    Ok(())
}

/// Connect to a Fastboot device, optionally filtered by serial (Windows / WinUSB backend).
/// Enumeration/interfaces may briefly be unavailable during reboot or replug, so the whole attempt retries.
pub(crate) fn connect_fastboot(serial: &Option<String>) -> Result<FastbootClient> {
    // Matches official: print `< waiting for any device >` and keep waiting while no device is ready,
    // never exiting (Ctrl-C aborts). Ambiguity errors return immediately.
    match try_connect_once(serial) {
        Ok(c) => Ok(c),
        Err(e) => {
            let msg = e.to_string();
            let waiting = msg.contains("no Fastboot device found") || msg.contains("not found");
            if !waiting {
                return Err(e);
            }
            eprintln!("{}", i18n::text("wait_device"));
            loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if let Ok(c) = try_connect_once(serial) {
                    return Ok(c);
                }
            }
        }
    }
}

/// One connection attempt: enumerate -> filter by serial -> open the interface.
fn try_connect_once(serial: &Option<String>) -> Result<FastbootClient> {
    // Network devices (official `-s tcp:HOST[:PORT]` / `udp:`) skip USB enumeration.
    if let Some(spec) = serial.as_deref()
        && (spec.starts_with("tcp:") || spec.starts_with("udp:"))
    {
        return FastbootClient::connect_tcp(spec);
    }
    let devices = FastbootClient::enumerate()?;

    let info = if let Some(serial) = serial {
        devices
            .into_iter()
            .find(|d| d.serial_number.as_deref() == Some(serial.as_str()))
            .ok_or_else(|| anyhow!("{}", i18n::text_args("no_device_serial", &[serial])))?
    } else if devices.is_empty() {
        bail!("{}", i18n::text("no_device_hint"))
    } else if devices.len() > 1 {
        eprintln!("{}", i18n::text("multiple_list"));
        for d in &devices {
            eprintln!("  {}", d.serial_number.clone().unwrap_or_default());
        }
        bail!("{}", i18n::text("multiple_devices"))
    } else {
        devices.into_iter().next().unwrap()
    };

    FastbootClient::connect(&info)
}

// ==================== official option/command helpers ====================
