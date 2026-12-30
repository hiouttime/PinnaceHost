//! usbip-win2's virtual USB controller (`../drivers/usbip`), which `microphone` plugs the emulated microphone into.
//!
//! The controller comes with a filter for its hub, which counts frames as Windows' USB audio driver needs them counted.
//! The filter's own INF would put it on every USB 3 hub of the PC and restart them all, with what is plugged in there;
//! the host puts it on its own hub alone, as a driver of its own name (`FILTER`), which also tells whether the
//! controller is the host's to remove: a usbip-win2 the person installed serves the microphone as well, and stays.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVNODE_STATUS_FLAGS, CM_DRP_UPPERFILTERS, CM_Get_Child, CM_Get_DevNode_Status, CM_PROB,
    CM_Query_And_Remove_SubTreeW, CM_REENUMERATE_NORMAL, CM_REMOVE_UI_NOT_OK, CM_Reenumerate_DevNode,
    CM_SETUP_DEVNODE_READY, CM_Set_DevNode_Registry_PropertyW, CM_Setup_DevNode, CONFIGRET, CR_SUCCESS, DN_STARTED,
    GUID_DEVCLASS_USB, SPDRP_HARDWAREID, SPDRP_UPPERFILTERS,
};
use windows::core::w;

use crate::service;

macro_rules! file {
    ($name:literal) => {{
        #[cfg(target_arch = "x86_64")]
        const FILE: &[u8] = include_bytes!(concat!("../../drivers/usbip/x64/", $name));
        #[cfg(target_arch = "aarch64")]
        const FILE: &[u8] = include_bytes!(concat!("../../drivers/usbip/arm64/", $name));
        FILE
    }};
}

const FILES: [(&str, &[u8]); 3] = [
    ("usbip2_ude.inf", file!("usbip2_ude.inf")),
    ("usbip2_ude.sys", file!("usbip2_ude.sys")),
    ("usbip2_ude.cat", file!("usbip2_ude.cat")),
];
const FILTER_FILE: &[u8] = file!("usbip2_filter.sys");

/// The controller's hardware ID, as the INF matches it.
const HARDWARE_ID: &str = r"root\usbip_win2\ude";
/// The controller's driver, as the INF names it.
const DRIVER: &str = "usbip2_ude";
const FILTER: &str = "PinnaceUsbFilter";

/// Installs the controller unless there is one already. What an install that failed left goes, before and after.
pub fn install() -> anyhow::Result<()> {
    if crate::microphone::is_installed() {
        log::info!("The virtual USB controller is installed already");
        return Ok(());
    }
    uninstall()?;
    add_controller().inspect_err(|_| _ = uninstall())?;
    log::info!("Installed the virtual USB controller");
    Ok(())
}

fn add_controller() -> anyhow::Result<()> {
    service::add_driver(FILTER, &format!(r"\SystemRoot\System32\drivers\{FILTER}.sys"))?;
    std::fs::write(filter_path(), FILTER_FILE)?;
    let controller = super::add_device(&GUID_DEVCLASS_USB, w!("USB"), HARDWARE_ID, &FILES)?;
    let hub = started_hub(controller)?;
    let filters: Vec<u16> = FILTER.encode_utf16().chain([0, 0]).collect();
    // The hub loads the filter as it starts again, with nothing plugged into it yet.
    // SAFETY: the list outlives the call that reads it, whose size in bytes it is given; the others take plain values.
    unsafe {
        let size = size_of_val(&filters[..]) as u32;
        succeeded(CM_Set_DevNode_Registry_PropertyW(hub, CM_DRP_UPPERFILTERS, Some(filters.as_ptr().cast()), size, 0))?;
        succeeded(CM_Query_And_Remove_SubTreeW(hub, None, None, CM_REMOVE_UI_NOT_OK))?;
        if CM_Setup_DevNode(hub, CM_SETUP_DEVNODE_READY) != CR_SUCCESS {
            succeeded(CM_Reenumerate_DevNode(controller, CM_REENUMERATE_NORMAL))?;
        }
    }
    started_hub(controller)?;
    Ok(())
}

/// Removes the host's controller, its hub, what Windows remembers of the microphone, and both drivers.
pub fn uninstall() -> anyhow::Result<()> {
    if !service::exists(FILTER) {
        return Ok(());
    }
    super::remove_devices(SPDRP_HARDWAREID, HARDWARE_ID)?;
    // Gone with the controller, but remembered with its filter: a usbip-win2 installed later would look for it.
    super::remove_devices(SPDRP_UPPERFILTERS, &FILTER.to_lowercase())?;
    super::remove_devices(SPDRP_HARDWAREID, &crate::microphone::hardware_id())?;
    super::remove_package(&FILES);
    service::delete(DRIVER)?;
    if filter_path().exists() {
        std::fs::remove_file(filter_path())?;
    }
    // Last, as it marks what is left to remove.
    service::delete(FILTER)?;
    log::info!("Removed the virtual USB controller");
    Ok(())
}

fn filter_path() -> PathBuf {
    crate::system::windows_folder().join(r"System32\drivers").join(format!("{FILTER}.sys"))
}

/// The controller's hub, once it runs.
fn started_hub(controller: u32) -> anyhow::Result<u32> {
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until {
        let (mut hub, mut status, mut problem) = (0, CM_DEVNODE_STATUS_FLAGS::default(), CM_PROB::default());
        // SAFETY: each value is written in place.
        let started = unsafe {
            CM_Get_Child(&mut hub, controller, 0) == CR_SUCCESS
                && CM_Get_DevNode_Status(&mut status, &mut problem, hub, 0) == CR_SUCCESS
                && status.0 & DN_STARTED.0 != 0
        };
        if started {
            return Ok(hub);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!("the virtual USB controller's hub didn't start within 15 seconds")
}

fn succeeded(result: CONFIGRET) -> anyhow::Result<()> {
    anyhow::ensure!(result == CR_SUCCESS, "the virtual USB controller's hub didn't take its filter ({})", result.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_driver_files_are_as_shipped() {
        // Each `.sys` is a program, and the INF still has the line endings the catalog hashed.
        assert!([FILES[1].1, FILTER_FILE].iter().all(|file| file.starts_with(b"MZ")));
        assert!(FILES[0].1.windows(2).any(|pair| pair == b"\r\n"));
    }
}
