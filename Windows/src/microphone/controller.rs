//! The virtual USB controller the microphone is plugged into, usbip-win2's, which the host installs (`driver::usbip`).
//! Its driver fetches the device from a USB/IP server, here `device`'s, and shows it to Windows as plugged in.

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_ListW,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::{GUID, Owned, PCWSTR};

use super::device;

/// usbip-win2's `GUID_DEVINTERFACE_USB_HOST_CONTROLLER`.
const INTERFACE: GUID = GUID::from_u128(0xB4030C06_DC5F_4FCC_87EB_E5515A0935C0);
/// `PLUGIN_HARDWARE_ONCE`, which doesn't try again by itself, and `PLUGOUT_HARDWARE`.
const PLUG_IN: u32 = 0x0022_E018;
const PLUG_OUT: u32 = 0x0022_E004;

pub fn is_installed() -> bool {
    interface()[0] != 0
}

/// The path of the first controller there is, empty without one.
fn interface() -> [u16; 512] {
    let mut paths = [0; 512];
    // SAFETY: the call writes within `paths`, whose length it is given.
    unsafe { CM_Get_Device_Interface_ListW(&INTERFACE, None, &mut paths, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) };
    paths
}

/// The microphone while it is plugged in: dropping this pulls it out.
pub struct Plugged {
    /// The controller's port it is in.
    port: i32,
}

impl Plugged {
    /// Plugs in the microphone that `device` serves on `server`.
    pub fn new(server: u16) -> windows::core::Result<Self> {
        crate::plug_sounds::hush();
        // The request's size, the port it fills in, then the bus ID, the server's port and its address as texts.
        let mut request = [0; 1124];
        request[..4].copy_from_slice(&1124u32.to_le_bytes());
        for (at, text) in [(12, device::BUS_ID), (44, &server.to_string()), (76, "127.0.0.1")] {
            request[at..at + text.len()].copy_from_slice(text.as_bytes());
        }
        send(PLUG_IN, &mut request)?;
        Ok(Plugged { port: i32::from_le_bytes([request[4], request[5], request[6], request[7]]) })
    }
}

impl Drop for Plugged {
    fn drop(&mut self) {
        crate::plug_sounds::hush();
        let mut request = [0; 8];
        request[..4].copy_from_slice(&8u32.to_le_bytes());
        request[4..].copy_from_slice(&self.port.to_le_bytes());
        if let Err(error) = send(PLUG_OUT, &mut request) {
            log::info!("The microphone was out already: {error}");
        }
    }
}

fn send(code: u32, request: &mut [u8]) -> windows::core::Result<()> {
    let (buffer, length) = (request.as_mut_ptr().cast(), request.len() as u32);
    // SAFETY: the path lives for the call that opens it, the handle is closed as it drops, and the driver reads and
    // writes within `request`, whose length it is given.
    unsafe {
        let controller: Owned<HANDLE> = Owned::new(CreateFileW(
            PCWSTR(interface().as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?);
        DeviceIoControl(*controller, code, Some(buffer), length, Some(buffer), length, Some(&mut 0), None)
    }
}
