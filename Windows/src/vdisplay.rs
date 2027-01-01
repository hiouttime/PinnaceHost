//! A display of the phone's own shape, as the Mac host's `VirtualDisplay`, made by the SudoVDA virtual display driver
//! (an Indirect Display Driver; Windows has no API of its own for one). The operating session's stage is this display:
//! its pictures are streamed, windows shown from the launcher are moved onto it, and it goes away with the session.
//!
//! The display is the phone's points in pixels, twice over where the phone shows more than 1.25 pixels a point, or
//! once and a half or once where the encoder takes no more (`scaling`), and Windows scales it as near that as it lets a
//! display of that size be scaled, so the phone gets a display of its own shape with text as large as Windows allows,
//! drawn no finer than the phone shows it.
//!
//! Mirrored (`DisplayMode::FullScreen`), it is the PC's primary monitor, the only one Windows gives the desktop's icons
//! and the taskbar's clock and tray (`set_primary`); otherwise the PC's own is.
//!
//! The driver keeps a display only while someone pings it (its watchdog, 3 s by default): one that this host left
//! behind, as when it crashed, goes away on its own.
//!
//! Its adapter stays disabled in Device Manager while no phone streams, and is enabled for the first display: an
//! adapter Windows keeps can count as a 60 Hz display beside a faster monitor, which games stutter on. Enabling and
//! disabling it takes an administrator, so the host runs elevated.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinnace_protocol::codec::DisplaySize;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVNODE_STATUS_FLAGS, CM_DISABLE_UI_NOT_OK, CM_Disable_DevNode, CM_Enable_DevNode,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_Status, CM_Get_Device_Interface_ListW,
    CM_Get_Device_Interface_List_SizeW, CM_PROB, CM_PROB_DISABLED, CR_ACCESS_DENIED, CR_SUCCESS, DIGCF_PRESENT,
    GUID_DEVCLASS_DISPLAY, SP_DEVINFO_DATA, SPDRP_HARDWAREID, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_OPERATION_IN_PROGRESS, GENERIC_READ, GENERIC_WRITE, HANDLE, LUID, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT,
    DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::{GUID, HSTRING, PCWSTR};

use crate::capture::{self, Stage};
use crate::plug_sounds;

/// The driver's device interface, `SUVDA_INTERFACE_GUID` in its `sudovda-ioctl.h`.
const INTERFACE: GUID = GUID::from_u128(0xe5bcc234_1e0c_418a_a0d4_ef8b7501414d);

/// `CTL_CODE(FILE_DEVICE_UNKNOWN, function, METHOD_BUFFERED, FILE_ANY_ACCESS)`.
const fn control_code(function: u32) -> u32 {
    (0x22 << 16) | (function << 2)
}
const ADD_DISPLAY: u32 = control_code(0x800);
const REMOVE_DISPLAY: u32 = control_code(0x801);
const PING: u32 = control_code(0x888);

/// The two displays this host makes, one at a time but for the moment a turned phone's display takes over from the
/// last one: each a monitor of its own to Windows, which remembers its scaling.
const MONITORS: [GUID; 2] = [
    GUID::from_u128(0x50494e4e_4143_4501_8000_000000000001),
    GUID::from_u128(0x50494e4e_4143_4502_8000_000000000002),
];

/// Windows' scaling steps, in percent, which its display settings take by their place in this list.
const SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// How long Windows gets to show a display the driver made, and to apply its mode and scaling.
const SETTLES: Duration = Duration::from_secs(8);

#[repr(C)]
struct AddParams {
    width: u32,
    height: u32,
    refresh_rate: u32,
    monitor: GUID,
    device_name: [u8; 14],
    serial_number: [u8; 14],
}

#[repr(C)]
#[derive(Default)]
struct AddOut {
    adapter: LUID,
    target: u32,
}

#[repr(C)]
struct RemoveParams {
    monitor: GUID,
}

/// The scaling a display may have, as places in `SCALES` from the one Windows recommends for it. Not in Windows' own
/// headers: `DISPLAYCONFIG_DEVICE_INFO_TYPE` -3, which Settings › Display uses.
#[repr(C)]
struct ScaleRange {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    current: i32,
    max: i32,
}

/// Sets a display's scaling, as a place in `SCALES` from the recommended one: type -4.
#[repr(C)]
struct ScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale: i32,
}

/// The adapter's hardware ID, as its INF matches it.
pub const HARDWARE_ID: &str = r"root\sudomaker\sudovda";
/// How many displays there are or are being made: the adapter is enabled while there are any.
static IN_USE: Mutex<usize> = Mutex::new(0);

/// The GDI names of the displays this host has made and not yet removed.
static MADE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether the display of GDI name `name` is one this host made, rather than one of the PC's own monitors.
pub fn is_ours(name: &str) -> bool {
    MADE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().any(|made| made == name)
}

/// The GDI name of the PC's own primary monitor, as it was when a display was last made.
static OWN_PRIMARY: Mutex<String> = Mutex::new(String::new());

/// Where the PC's own primary monitor is: at the desktop's origin, unless the phone's display has taken that.
pub fn own_origin() -> (i32, i32) {
    let primary = OWN_PRIMARY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let own: Vec<_> = capture::stages().into_iter().filter(|(name, _)| !is_ours(name)).collect();
    own.iter()
        .find(|(name, _)| *name == *primary)
        .or(own.first())
        .map_or((0, 0), |(_, stage)| (stage.left, stage.top))
}

/// How long a removed display's handles on the driver get to close before its adapter is disabled.
const ADAPTER_IDLE: Duration = Duration::from_secs(2);
/// The longest side a display is made with, in points: 4096 pixels, past the biggest tablet's.
const MAX_POINTS: i64 = 2048;

/// How long an adapter just enabled gets to start its driver.
const ADAPTER_STARTS: Duration = Duration::from_secs(10);

/// One display's hold on the adapter, which is enabled for the first and disabled again after the last.
struct Claim;

impl Claim {
    fn take() -> anyhow::Result<Claim> {
        let mut in_use = IN_USE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *in_use == 0 {
            enable_adapter()?;
        }
        *in_use += 1;
        Ok(Claim)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut in_use = IN_USE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *in_use = in_use.saturating_sub(1);
        if *in_use == 0 {
            let _ = std::thread::Builder::new().name("pinnace-adapter".into()).spawn(|| {
                std::thread::sleep(ADAPTER_IDLE);
                idle_adapter();
            });
        }
    }
}

/// Disables the adapter unless a display holds it, as at the host's start and after the last display.
pub fn idle_adapter() {
    // Held while it is disabled, so that no display is made meanwhile.
    let in_use = IN_USE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if *in_use > 0 {
        return;
    }
    let Some(node) = adapter_node() else { return };
    if adapter_disabled(node) {
        return;
    }
    // SAFETY: a plain call on the adapter's device node.
    // Not persisted: should the host stop without enabling it again, the adapter is back after a restart.
    let result = unsafe { CM_Disable_DevNode(node, CM_DISABLE_UI_NOT_OK) };
    match result {
        CR_SUCCESS => log::info!("Disabled the virtual display adapter until a phone streams"),
        CR_ACCESS_DENIED => log::debug!("The virtual display adapter stays on, as the host doesn't run as administrator"),
        other => log::warn!("The virtual display adapter stays on: {other:?}"),
    }
}

/// Whether SudoVDA is installed and its adapter disabled, which only an administrator can undo.
pub fn adapter_disabled_now() -> bool {
    adapter_node().is_some_and(adapter_disabled)
}

/// Whether SudoVDA is installed, its adapter enabled or not.
pub fn adapter_installed() -> bool {
    adapter_node().is_some()
}

/// Enables the adapter when it is disabled.
fn enable_adapter() -> anyhow::Result<()> {
    let Some(node) = adapter_node() else { return Ok(()) };
    if !adapter_disabled(node) {
        return Ok(());
    }
    // SAFETY: a plain call on the adapter's device node.
    match unsafe { CM_Enable_DevNode(node, 0) } {
        CR_SUCCESS => {
            log::info!("Enabled the virtual display adapter");
            Ok(())
        }
        CR_ACCESS_DENIED => {
            anyhow::bail!("the virtual display adapter is disabled, and enabling it takes running as administrator")
        }
        other => anyhow::bail!("the virtual display adapter won't be enabled: {other:?}"),
    }
}

/// The adapter's device node, when SudoVDA is installed.
fn adapter_node() -> Option<u32> {
    // SAFETY: the device list is destroyed once read; each property is read into a buffer of its stated size.
    unsafe {
        let devices = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, DIGCF_PRESENT).ok()?;
        let mut found = None;
        for index in 0.. {
            let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(devices, index, &mut device).is_err() {
                break;
            }
            let mut buffer = [0u8; 1024];
            if SetupDiGetDeviceRegistryPropertyW(devices, &device, SPDRP_HARDWAREID, None, Some(&mut buffer), None).is_err() {
                continue;
            }
            let units: Vec<u16> = buffer.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
            let ids = String::from_utf16_lossy(&units).to_lowercase();
            if ids.split('\0').any(|id| id == HARDWARE_ID) {
                found = Some(device.DevInst);
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(devices);
        found
    }
}

fn adapter_disabled(node: u32) -> bool {
    let mut status = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    // SAFETY: both outputs live for the call.
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) };
    result == CR_SUCCESS && problem == CM_PROB_DISABLED
}

/// An open handle on the driver.
struct Driver(HANDLE);

// SAFETY: a file handle may be used from any thread; the driver serializes its requests.
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

impl Driver {
    /// Opens the driver, which fails when SudoVDA isn't installed; an adapter just enabled gets time to start it.
    fn open() -> anyhow::Result<Self> {
        let started = Instant::now();
        loop {
            match Self::open_now() {
                Ok(driver) => return Ok(driver),
                Err(error) if started.elapsed() >= ADAPTER_STARTS || adapter_node().is_none() => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    fn open_now() -> anyhow::Result<Self> {
        let mut size = 0u32;
        // SAFETY: `size` lives for the call; the list is read within the buffer the size asked for.
        let path = unsafe {
            if CM_Get_Device_Interface_List_SizeW(&mut size, &INTERFACE, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT)
                != CR_SUCCESS
                || size <= 1
            {
                anyhow::bail!("the SudoVDA virtual display driver isn't installed");
            }
            let mut list = vec![0u16; size as usize];
            if CM_Get_Device_Interface_ListW(&INTERFACE, PCWSTR::null(), &mut list, CM_GET_DEVICE_INTERFACE_LIST_PRESENT)
                != CR_SUCCESS
            {
                anyhow::bail!("the SudoVDA virtual display driver can't be listed");
            }
            let end = list.iter().position(|&unit| unit == 0).unwrap_or(list.len());
            if end == 0 {
                anyhow::bail!("the SudoVDA virtual display driver isn't running");
            }
            list.truncate(end + 1);
            list
        };
        // SAFETY: `path` is NUL-terminated and outlives the call.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }?;
        Ok(Driver(handle))
    }

    /// Sends request `code` with `input`, reading the answer into `output`.
    fn request<I, O>(&self, code: u32, input: Option<&I>, output: Option<&mut O>) -> windows::core::Result<()> {
        let mut returned = 0u32;
        let (input_pointer, input_size) = match input {
            Some(input) => (Some(input as *const I as *const c_void), size_of::<I>() as u32),
            None => (None, 0),
        };
        let (output_pointer, output_size) = match output {
            Some(output) => (Some(output as *mut O as *mut c_void), size_of::<O>() as u32),
            None => (None, 0),
        };
        // SAFETY: the buffers are what their sizes say and live for the call, which is synchronous.
        unsafe {
            DeviceIoControl(
                self.0,
                code,
                input_pointer,
                input_size,
                output_pointer,
                output_size,
                Some(&mut returned),
                None,
            )
        }
    }

    fn ping(&self) -> windows::core::Result<()> {
        self.request::<(), ()>(PING, None, None)
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // SAFETY: the handle `open` got, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A display of the phone's shape, there until this is dropped.
pub struct VirtualDisplay {
    driver: Arc<Driver>,
    monitor: GUID,
    stage: Stage,
    /// Its GDI name, such as `\\.\DISPLAY5`, which stays while Windows moves it about the desktop.
    name: String,
    /// Its source, and the mode it was made in: Windows puts back a mode it remembers for a set of displays when one
    /// of them comes or goes, which `settle` undoes.
    source: (LUID, u32),
    mode: (u32, u32, u32),
    /// The place in `SCALES` of the scaling it is made at, as many pixels a point as it has.
    scale: i32,
    /// Windows wouldn't change the primary monitor, which is tried again each look and logged once.
    refused: bool,
    pinging: Arc<AtomicBool>,
    /// Its hold on the adapter, let go after the display is removed.
    _claim: Claim,
}

impl VirtualDisplay {
    /// Makes a display for a phone of `points`, scaled at `scaling` percent, one of `SCALES`, at `fps`, as monitor `slot`
    /// (0 or 1) of the two this host has, the PC's primary one when `primary`. Slow: Windows takes a second or two to
    /// show it. Call off the async threads.
    pub fn create(
        points: DisplaySize,
        scaling: u32,
        fps: u32,
        slot: usize,
        primary: bool,
    ) -> anyhow::Result<Self> {
        let started = Instant::now();
        // Before the display comes, as Windows may remember it as the primary one.
        let at_origin = |(name, stage): &(String, Stage)| (stage.left, stage.top) == (0, 0) && !is_ours(name);
        if let Some((name, _)) = capture::stages().into_iter().find(at_origin) {
            *OWN_PRIMARY.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = name;
        }
        let claim = Claim::take()?;
        let driver = Arc::new(Driver::open()?);
        let monitor = MONITORS[slot % MONITORS.len()];
        let (width, height) = pixels(points, scaling);
        let mut params = AddParams {
            width,
            height,
            refresh_rate: fps.clamp(30, 240),
            monitor,
            device_name: [0; 14],
            serial_number: [0; 14],
        };
        params.device_name[..7].copy_from_slice(b"Pinnace");
        params.serial_number[..8].copy_from_slice(if slot % 2 == 0 { b"PINNACE1" } else { b"PINNACE2" });
        let pinging = Arc::new(AtomicBool::new(true));
        // The watchdog counts from the first ping on, so pinging starts before the display is there.
        start_pinging(Arc::clone(&driver), Arc::clone(&pinging));
        let mut added = AddOut::default();
        plug_sounds::hush();
        // The driver of an adapter just enabled opens before Windows has set the adapter up, and makes none until then.
        while let Err(error) = driver.request(ADD_DISPLAY, Some(&params), Some(&mut added)) {
            if error.code() != ERROR_OPERATION_IN_PROGRESS.to_hresult() || started.elapsed() >= ADAPTER_STARTS {
                pinging.store(false, Ordering::Relaxed);
                anyhow::bail!("SudoVDA made no display: {error}");
            }
            std::thread::sleep(Duration::from_millis(100));
            plug_sounds::hush();
        }
        // From here, dropping it removes the display again.
        let mut display = VirtualDisplay {
            driver,
            monitor,
            stage: Stage { left: 0, top: 0, width, height, scale: 1.0 },
            name: String::new(),
            source: (LUID::default(), 0),
            mode: (width, height, params.refresh_rate),
            scale: SCALES.iter().position(|scale| *scale == scaling).unwrap_or(0) as i32,
            refused: false,
            pinging,
            _claim: claim,
        };
        let (source, name) = display.wait_for_source(added)?;
        display.name = name.clone();
        MADE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(name.clone());
        display.source = source;
        set_mode(&name, width, height, params.refresh_rate);
        let scale = set_scale(source, display.scale);
        display.stage = wait_for_stage(&name, width, height, scale)?;
        display.settle(primary);
        log::info!(
            "Made a {width}x{height} display at {} % for the phone's {}x{} points, {name}, in {} ms",
            (display.stage.scale * 100.0).round(),
            points.width.0,
            points.height.0,
            started.elapsed().as_millis()
        );
        Ok(display)
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// Where the display is on the desktop now: Windows moves it when another display comes or goes, as the phone's
    /// old one does after the phone turns. `None` while it isn't on the desktop.
    pub fn stage_now(&self) -> Option<Stage> {
        crate::capture::stage_named(&self.name)
    }

    /// Where the display is now, put back in its own mode and scaling, and as the primary one or not, if Windows changed
    /// them, as it does when another display comes or goes. Slow when it has to: call off the async threads.
    pub fn settle(&mut self, primary: bool) -> Option<Stage> {
        let now = self.stage_now()?;
        let (width, height, fps) = self.mode;
        let kept = (now.width, now.height) == (width, height) && (now.scale - self.stage.scale).abs() < 0.01;
        self.stage = if kept {
            now
        } else {
            log::info!(
                "Windows made {} {}x{} at {} %; putting it back to {width}x{height}",
                self.name,
                now.width,
                now.height,
                (now.scale * 100.0).round()
            );
            set_mode(&self.name, width, height, fps);
            let scale = set_scale(self.source, self.scale);
            wait_for_stage(&self.name, width, height, scale).ok()?
        };
        if self.set_primary(primary) {
            self.stage = self.stage_now()?;
        }
        Some(self.stage)
    }

    /// Makes the display the PC's primary monitor, or gives that back to the PC's own. Whether the monitors moved.
    pub fn set_primary(&mut self, primary: bool) -> bool {
        let place = (self.stage.left, self.stage.top);
        // The primary monitor is the one at the desktop's origin.
        let origin = match (primary, place) {
            (true, place) => place,
            (false, (0, 0)) => own_origin(),
            (false, _) => return false,
        };
        if origin == (0, 0) {
            return false;
        }
        match move_origin(origin) {
            Ok(()) => {
                log::info!("The {} monitor is the primary one now", if primary { "phone's" } else { "PC's own" });
                self.refused = false;
                true
            }
            Err(error) => {
                if !std::mem::replace(&mut self.refused, true) {
                    log::warn!("Windows keeps its primary monitor for now: {error}");
                }
                false
            }
        }
    }

    /// The display's source once Windows shows it: its adapter and id, and its GDI name, such as `\\.\DISPLAY5`.
    /// Windows extends the desktop onto a display it hasn't seen before; one it was told to leave off is put on.
    fn wait_for_source(&self, added: AddOut) -> anyhow::Result<((LUID, u32), String)> {
        let deadline = Instant::now() + SETTLES;
        let mut extended = false;
        loop {
            if let Some(found) = source_of(added.adapter, added.target) {
                return Ok(found);
            }
            if !extended && Instant::now() + SETTLES / 2 > deadline {
                // Not on the desktop after a while: Windows was told to show only some displays.
                log::info!("The phone's display isn't on the desktop; extending the desktop onto it");
                // SAFETY: no paths or modes are passed; the flags ask for the extended topology.
                let _ = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
                extended = true;
            }
            if Instant::now() >= deadline {
                anyhow::bail!("Windows didn't show the phone's display");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        plug_sounds::hush();
        let params = RemoveParams { monitor: self.monitor };
        if let Err(error) = self.driver.request::<_, ()>(REMOVE_DISPLAY, Some(&params), None) {
            log::warn!("SudoVDA didn't remove the phone's display: {error}; its watchdog will");
        }
        self.pinging.store(false, Ordering::Relaxed);
        MADE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|made| *made != self.name);
        log::info!("Removed the phone's display");
    }
}

/// Pings the driver every second while `pinging`, so its watchdog keeps the display.
fn start_pinging(driver: Arc<Driver>, pinging: Arc<AtomicBool>) {
    std::thread::Builder::new()
        .name("pinnace-display".into())
        .spawn(move || {
            while pinging.load(Ordering::Relaxed) {
                if let Err(error) = driver.ping() {
                    log::warn!("SudoVDA didn't take a ping: {error}");
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("a thread for the display's pings");
}

/// The size of a display of `points` at `scaling` percent, in even numbers, which every encoder takes. A phone says how
/// big it is; a size past any phone's or tablet's is cut down, not asked of the driver.
fn pixels(points: DisplaySize, scaling: u32) -> (u32, u32) {
    let side = |points: i64| ((points.clamp(320, MAX_POINTS) as u32) * scaling / 100 + 1) & !1;
    (side(points.width.0), side(points.height.0))
}

/// The percent a display is scaled at for a phone of `points` that shows `scale` pixels a point of it, and an encoder
/// that takes at most `most_pixels`: finer pixels than either shows would only be drawn to be scaled away.
pub fn scaling(points: DisplaySize, scale: f64, most_pixels: u64) -> u32 {
    let fits = |scaling: &u32| {
        let (width, height) = pixels(points, *scaling);
        u64::from(width) * u64::from(height) <= most_pixels
    };
    if scale < 1.25 { 100 } else { [200, 150].into_iter().find(fits).unwrap_or(100) }
}

/// The displays on the desktop: which source each shows, and the modes and places of both.
fn active_config() -> windows::core::Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let (mut path_count, mut mode_count) = (0u32, 0u32);
    // SAFETY: the arrays are as long as the counts given; the counts come back as what was filled.
    unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count).ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .ok()?;
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        Ok((paths, modes))
    }
}

/// Moves the desktop's origin to `left`, `top`, which makes the monitor there the primary one: all move together, so each
/// stays where it is beside the others. Windows remembers it for this set of monitors. It may adjust the arrangement, and
/// refuses the exact one while the phone's display is replaced by another.
fn move_origin((left, top): (i32, i32)) -> windows::core::Result<()> {
    let (paths, mut modes) = active_config()?;
    for mode in modes.iter_mut().filter(|mode| mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) {
        // SAFETY: a source's mode, as its type says.
        let position = unsafe { &mut mode.Anonymous.sourceMode.position };
        position.x -= left;
        position.y -= top;
    }
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE;
    // SAFETY: the paths and modes live for the call.
    WIN32_ERROR(unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) } as u32).ok()
}

/// The active source showing target `target` of adapter `adapter`, with its GDI name.
fn source_of(adapter: LUID, target: u32) -> Option<((LUID, u32), String)> {
    let (paths, _) = active_config().ok()?;
    // SAFETY: `name` starts with its header, whose size says how long it is.
    unsafe {
        let path = paths.iter().find(|path| {
            path.targetInfo.adapterId.LowPart == adapter.LowPart
                && path.targetInfo.adapterId.HighPart == adapter.HighPart
                && path.targetInfo.id == target
        })?;
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if DisplayConfigGetDeviceInfo(&mut name.header) != 0 {
            return None;
        }
        let units = &name.viewGdiDeviceName;
        let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
        Some(((path.sourceInfo.adapterId, path.sourceInfo.id), String::from_utf16_lossy(&units[..end])))
    }
}

/// Puts display `name` in the mode asked for: Windows may give a display it has seen before the mode it had then.
fn set_mode(name: &str, width: u32, height: u32, fps: u32) {
    let device = HSTRING::from(name);
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: `mode` and `device` live for the calls.
    unsafe {
        if !EnumDisplaySettingsW(&device, ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
            log::warn!("No mode to read for {name}");
            return;
        }
        if mode.dmPelsWidth == width && mode.dmPelsHeight == height {
            return;
        }
        mode.dmPelsWidth = width;
        mode.dmPelsHeight = height;
        mode.dmDisplayFrequency = fps;
        mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        let result = ChangeDisplaySettingsExW(&device, Some(&mode), None, CDS_UPDATEREGISTRY, None);
        if result != DISP_CHANGE_SUCCESSFUL {
            log::warn!("{name} didn't take {width}x{height}: {}", result.0);
        }
    }
}

/// Scales `source` as near the `wanted` place in `SCALES` as Windows lets it, and returns the scaling it gets.
fn set_scale((adapter, id): (LUID, u32), wanted: i32) -> f64 {
    let header = |kind: i32, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(kind),
        size: size as u32,
        adapterId: adapter,
        id,
    };
    let mut range = ScaleRange { header: header(-3, size_of::<ScaleRange>()), min: 0, current: 0, max: 0 };
    // SAFETY: `range` starts with its header, whose size says how long it is.
    if unsafe { DisplayConfigGetDeviceInfo(&mut range.header) } != 0 {
        log::warn!("Windows didn't say how the phone's display may be scaled");
        return 1.0;
    }
    // Places in `SCALES`: the recommended one is `-min` from the start.
    let recommended = -range.min;
    let wanted = wanted.min(recommended + range.max).max(0);
    let set = ScaleSet { header: header(-4, size_of::<ScaleSet>()), scale: wanted - recommended };
    // SAFETY: as above.
    if wanted != recommended + range.current && unsafe { DisplayConfigSetDeviceInfo(&set.header) } != 0 {
        log::warn!("Windows didn't scale the phone's display to {} %", SCALES[wanted as usize]);
        return f64::from(SCALES[(recommended + range.current).clamp(0, 11) as usize]) / 100.0;
    }
    f64::from(SCALES[wanted.clamp(0, 11) as usize]) / 100.0
}

/// The stage of display `name` once it has its size and scaling, or as it is when Windows takes too long.
fn wait_for_stage(name: &str, width: u32, height: u32, scale: f64) -> anyhow::Result<Stage> {
    let deadline = Instant::now() + SETTLES;
    loop {
        let stage = capture::stage_named(name);
        if let Some(stage) = stage {
            if (stage.width == width && stage.height == height && (stage.scale - scale).abs() < 0.01)
                || Instant::now() >= deadline
            {
                return Ok(stage);
            }
        } else if Instant::now() >= deadline {
            anyhow::bail!("{name} has no pictures to capture");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinnace_protocol::codec::Integer;

    #[test]
    #[ignore = "enables and disables SudoVDA's adapter: run elevated, on a PC with SudoVDA and no phone streaming"]
    fn the_adapter_is_enabled_only_while_a_display_holds_it() {
        let node = adapter_node().expect("SudoVDA is installed");
        idle_adapter();
        assert!(adapter_disabled(node), "disabled while nothing holds it");
        {
            let _claim = Claim::take().expect("the adapter is enabled");
            assert!(!adapter_disabled(node));
            drop(Driver::open().expect("its driver starts"));
        }
        std::thread::sleep(ADAPTER_IDLE + Duration::from_secs(3));
        assert!(adapter_disabled(node), "disabled again after the last display");
    }

    #[test]
    fn control_codes_are_the_drivers() {
        assert_eq!(ADD_DISPLAY, 0x0022_2000);
        assert_eq!(REMOVE_DISPLAY, 0x0022_2004);
        assert_eq!(PING, 0x0022_2220);
    }

    #[test]
    fn requests_are_laid_out_as_the_driver_reads_them() {
        assert_eq!(size_of::<AddParams>(), 56);
        assert_eq!(size_of::<AddOut>(), 12);
        assert_eq!(size_of::<ScaleRange>(), 32);
        assert_eq!(size_of::<ScaleSet>(), 24);
    }

    const WIDE: DisplaySize = DisplaySize { width: Integer(1180), height: Integer(820) };
    const TALL: DisplaySize = DisplaySize { width: Integer(393), height: Integer(852) };

    #[test]
    fn a_display_has_no_more_pixels_than_the_phone_shows_and_the_encoder_takes() {
        const SOFTWARE: u64 = crate::software::MAX_PIXELS;
        let laptop = DisplaySize { width: Integer(1600), height: Integer(1000) };
        for (points, scale, most_pixels, expected, size) in [
            (TALL, 3.0, SOFTWARE, 200, (786, 1704)),
            (WIDE, 2.0, SOFTWARE, 150, (1770, 1230)),
            (laptop, 2.0, SOFTWARE, 100, (1600, 1000)),
            (laptop, 2.0, u64::MAX, 200, (3200, 2000)),
            (TALL, 1.0, u64::MAX, 100, (394, 852)),
        ] {
            assert_eq!(scaling(points, scale, most_pixels), expected, "{points:?} at {scale}");
            assert_eq!(pixels(points, expected), size);
        }
    }

    /// In physical pixels, with the log on.
    fn run_as_the_host() {
        // SAFETY: before any window or monitor query of the test.
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Debug).try_init();
    }

    /// The PC's plug sounds are put back before the test's process ends.
    fn wait_for_plug_sounds() {
        std::thread::sleep(plug_sounds::LASTS + Duration::from_secs(1));
    }

    /// Makes a display on this PC, which needs SudoVDA and a desktop: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_display_of_the_phones_shape_comes_and_goes() {
        run_as_the_host();
        let display = VirtualDisplay::create(WIDE, 200, 60, 0, false).expect("a display");
        assert_eq!((display.stage().width, display.stage().height), (2360, 1640));
        // The phone turns: the other slot's display, in the other shape, comes before this one goes.
        let turned = VirtualDisplay::create(TALL, 200, 60, 1, false).expect("a turned display");
        println!("{:?} then {:?}", display.stage(), turned.stage());
        assert_eq!((turned.stage().width, turned.stage().height), (786, 1704));
        let wide_left = display.stage().left;
        drop(display);
        // Windows closes the gap: the turned display moves where the first one was, and is found there by its name.
        let mut turned = turned;
        let deadline = Instant::now() + Duration::from_secs(3);
        let moved = loop {
            let now = turned.settle(false);
            if now.is_some_and(|now| now.left == wide_left) || Instant::now() >= deadline {
                break now;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        println!("after the first went: {moved:?}");
        assert_eq!(moved.map(|stage| (stage.left, stage.width, stage.height)), Some((wide_left, 786, 1704)));
        drop(turned);
        wait_for_plug_sounds();
    }

    /// As above, on a PC with a monitor of its own: the primary one goes to the phone's display and back.
    #[test]
    #[ignore]
    fn a_mirrored_display_is_the_primary_one() {
        run_as_the_host();
        // Long enough for Explorer to follow, and for Windows to change its mind.
        let place = |display: &VirtualDisplay, what: &str| {
            std::thread::sleep(Duration::from_secs(3));
            println!("{what}: {:?}", capture::stages());
            let stage = display.stage_now().expect("the display is on the desktop");
            (stage.left, stage.top)
        };
        // Another test's display may still be going.
        std::thread::sleep(Duration::from_secs(2));
        let before = capture::stages();
        let mut display = VirtualDisplay::create(WIDE, 200, 60, 0, true).expect("a display");
        assert_eq!((display.stage().left, display.stage().top), (0, 0), "at once");
        assert_eq!(place(&display, "mirrored"), (0, 0));
        assert_ne!(own_origin(), (0, 0));
        display.settle(false);
        assert_ne!(place(&display, "extended"), (0, 0));
        assert_eq!(own_origin(), (0, 0));
        display.settle(true);
        assert_eq!(place(&display, "mirrored again"), (0, 0));
        // The phone turns: the display that takes over is the primary one, and stays it once this one goes.
        let mut turned = VirtualDisplay::create(TALL, 200, 60, 1, true).expect("a turned display");
        assert_eq!(place(&turned, "turned"), (0, 0));
        drop(display);
        std::thread::sleep(Duration::from_secs(1));
        println!("as the first one went: {:?}", capture::stages());
        turned.settle(true);
        assert_eq!(place(&turned, "after the first one went"), (0, 0));
        let started = Instant::now();
        assert!(turned.set_primary(false));
        println!("given back in {} ms", started.elapsed().as_millis());
        drop(turned);
        wait_for_plug_sounds();
        assert_eq!(capture::stages(), before, "the PC's own monitors are as they were");
    }
}
