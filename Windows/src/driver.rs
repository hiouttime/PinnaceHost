//! Installs and removes the drivers the host carries (`../drivers`), so that nobody has to find and install them first:
//! the virtual display's (`sudovda`), and the virtual USB controller's the microphone is plugged into (`usbip`).
//!
//! Both take an administrator: `--install-drivers` and `--uninstall-drivers`, the first of which the window runs through
//! a UAC prompt (`system::run_as_administrator`).

mod sudovda;
mod usbip;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, DIGCF_ALLCLASSES, DIUNINSTALLDRIVER_FLAGS, DiUninstallDriverW,
    INSTALLFLAG_FORCE, INSTALLFLAG_NONINTERACTIVE, SETUP_DI_REGISTRY_PROPERTY, SP_DEVINFO_DATA, SPDRP_HARDWAREID,
    SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW, SetupDiSetDeviceRegistryPropertyW,
    UpdateDriverForPlugAndPlayDevicesW,
};
use windows::core::{BOOL, GUID, HSTRING, Owned, PCWSTR};

/// Installs the drivers that aren't there yet: one failing doesn't keep the other out.
pub fn install() -> anyhow::Result<()> {
    all([("the virtual display's", sudovda::install()), ("the microphone's", usbip::install())])
}

pub fn uninstall() -> anyhow::Result<()> {
    all([("the virtual display's", sudovda::uninstall()), ("the microphone's", usbip::uninstall())])
}

fn all(results: [(&str, anyhow::Result<()>); 2]) -> anyhow::Result<()> {
    let failed: Vec<String> =
        results.into_iter().filter_map(|(driver, result)| Some(format!("{driver}: {:#}", result.err()?))).collect();
    anyhow::ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// A driver's files, the INF first, by name.
type Files<'a> = [(&'static str, &'a [u8])];

/// Writes the files into a folder of their own for as long as `run` takes with the INF's path.
fn unpacked(files: &Files, run: impl FnOnce(&HSTRING) -> windows::core::Result<()>) -> anyhow::Result<()> {
    let folder = std::env::temp_dir().join(format!("PinnaceDriver-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let result = files
        .iter()
        .try_for_each(|(name, bytes)| std::fs::write(folder.join(name), bytes))
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(run(&HSTRING::from(folder.join(files[0].0).as_os_str()))?));
    let _ = std::fs::remove_dir_all(&folder);
    result
}

/// Makes a device of `class` that no hardware stands for, and installs its driver on it, or fails where Windows would
/// ask the person first: an update has nobody to answer. The device's node.
fn add_device(class: &GUID, name: PCWSTR, hardware_id: &str, files: &Files) -> anyhow::Result<u32> {
    // A list of one, which ends with another null.
    let hardware_id: Vec<u16> = hardware_id.encode_utf16().chain([0, 0]).collect();
    let id_bytes: Vec<u8> = hardware_id.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
    // Windows would ask the person for the restart itself, were it not asked whether it wants one.
    let mut restart = BOOL(0);
    // SAFETY: the device list is destroyed as it drops; every buffer outlives its call.
    unsafe {
        let devices = Owned::new(SetupDiCreateDeviceInfoList(Some(class), None)?);
        SetupDiCreateDeviceInfoW(*devices, name, class, PCWSTR::null(), None, DICD_GENERATE_ID, Some(&mut device))?;
        SetupDiSetDeviceRegistryPropertyW(*devices, &mut device, SPDRP_HARDWAREID, Some(&id_bytes))?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, *devices, Some(&device))?;
        let installed = unpacked(files, |inf| {
            let flags = INSTALLFLAG_FORCE | INSTALLFLAG_NONINTERACTIVE;
            UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(hardware_id.as_ptr()), inf, flags, Some(&mut restart))
        });
        if let Err(error) = installed {
            // No device without its driver is left behind.
            let _ = SetupDiCallClassInstaller(DIF_REMOVE, *devices, Some(&device));
            return Err(error);
        }
    }
    if restart.as_bool() {
        log::warn!("Windows starts the driver after a restart");
    }
    Ok(device.DevInst)
}

/// Removes every device, there now or once, whose `property`, a list, has an entry that starts with `value`, in small
/// letters.
fn remove_devices(property: SETUP_DI_REGISTRY_PROPERTY, value: &str) -> windows::core::Result<()> {
    let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
    // SAFETY: the device list is destroyed as it drops; the device is written in place, and each buffer is its stated
    // size.
    unsafe {
        let devices = Owned::new(SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES)?);
        for index in 0.. {
            if SetupDiEnumDeviceInfo(*devices, index, &mut device).is_err() {
                break;
            }
            let mut buffer = [0; 2048];
            // Without the property, the buffer stays empty.
            let _ = SetupDiGetDeviceRegistryPropertyW(*devices, &device, property, None, Some(&mut buffer), None);
            let units: Vec<u16> = buffer.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
            if String::from_utf16_lossy(&units).to_lowercase().split('\0').any(|entry| entry.starts_with(value)) {
                SetupDiCallClassInstaller(DIF_REMOVE, *devices, Some(&device))?;
            }
        }
    }
    Ok(())
}

/// Takes the driver out of Windows' store, which knows it by an INF with the same contents. Not there is fine.
fn remove_package(files: &Files) {
    let mut restart = BOOL(0);
    // SAFETY: the path and the flag live for the call.
    let removed = unpacked(files, |inf| unsafe {
        DiUninstallDriverW(None, inf, DIUNINSTALLDRIVER_FLAGS(0), Some(&mut restart))
    });
    if let Err(error) = removed {
        log::info!("No driver package removed: {error}");
    }
    if restart.as_bool() {
        log::warn!("Windows finishes removing the driver as it restarts");
    }
}
