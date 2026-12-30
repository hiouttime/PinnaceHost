//! The hosts a person saved: how each is known and reached, how its sessions start, and what the accounts and the network
//! say of them meanwhile. The one place that tells which of them are the same.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use pinnace_core::transport::PORT;
use serde::{Deserialize, Serialize};

use super::afar::random_id;
use super::stream::{StreamBudget, StreamLevel};
use crate::SavedAddress;
use crate::codec::{DeviceKind, HostInfo, Integer};

/// The most addresses one host keeps.
const MOST_ADDRESSES: usize = 3;

#[uniffi::export]
pub fn most_saved_addresses() -> u32 {
    MOST_ADDRESSES as u32
}

/// A host the person added. Its unlock password, if they gave it, is the app's to keep, under `host_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct SavedDevice {
    pub id: String,
    /// What the person calls it; empty for its own name.
    pub name: String,
    /// Each tried at once when connecting, so the session runs over the quickest from where the client is.
    pub addresses: Vec<SavedAddress>,
    /// The key it is known by once this device paired with it: one presenting another is refused until it pairs again.
    pub host_key: Option<String>,
    /// The key it advertised before pairing, trusted for nothing but telling whether two entries are one host.
    pub hint_key: Option<String>,
    /// The machine an account said `host_key` belongs to, which finds this entry again once that machine has a new key.
    pub machine: Option<String>,
    /// The person typed `addresses`, so what the accounts list doesn't replace them.
    pub custom_addresses: bool,
    /// The name the host gives itself.
    pub mac_name: Option<String>,
    /// What it is, once it or an account said so.
    pub kind: Option<DeviceKind>,
    /// The coding agents installed there, as it last said; `None` before it did.
    pub agent_providers: Option<Vec<String>>,
    pub settings: SessionSettings,
}

#[uniffi::export]
impl SavedDevice {
    /// The name the person gave it, else its own, else its first address.
    pub fn title(&self) -> Option<String> {
        let given = Some(self.name.trim()).filter(|name| !name.is_empty());
        let address = self.addresses.first().map(|address| address.host.as_str());
        given.or(self.mac_name.as_deref()).or(address).map(str::to_owned)
    }

    /// The addresses as they are shown.
    pub fn address_label(&self) -> String {
        self.addresses.iter().map(SavedAddress::label).collect::<Vec<_>>().join(" · ")
    }

    /// Every address it can be reached at: its own, then those `accounts` list for its key.
    pub fn reachable_addresses(&self, accounts: Vec<AccountHost>) -> Vec<SavedAddress> {
        let mut reachable = self.addresses.clone();
        for host in accounts.iter().filter(|host| self.host_key.as_ref() == Some(&host.key)) {
            for address in host.addresses.iter().map(|host| at(host)) {
                if !reachable.contains(&address) {
                    reachable.push(address);
                }
            }
        }
        reachable
    }

    pub fn has_agents(&self) -> bool {
        self.agent_providers.as_ref().is_some_and(|providers| !providers.is_empty())
    }
}

impl SavedDevice {
    fn of(host: AccountHost) -> Self {
        let mut device = new_device(String::new(), addresses(&host.addresses), None, given(&host.name), host.kind);
        device.host_key = Some(host.key);
        device.machine = host.machine;
        device
    }

    /// Takes in what another entry for the same host has and this one doesn't.
    fn absorb(&mut self, other: SavedDevice) {
        if self.name.is_empty() {
            self.name = other.name;
        }
        self.mac_name = self.mac_name.take().or(other.mac_name);
        self.kind = self.kind.or(other.kind);
        self.machine = self.machine.take().or(other.machine);
        self.agent_providers = self.agent_providers.take().or(other.agent_providers);
        self.custom_addresses |= other.custom_addresses;
        for address in other.addresses {
            if !self.addresses.contains(&address) && self.addresses.len() < MOST_ADDRESSES {
                self.addresses.push(address);
            }
        }
    }

    fn is_at(&self, address: &SavedAddress) -> bool {
        self.addresses.iter().any(|own| own.port == address.port && own.host.eq_ignore_ascii_case(&address.host))
    }

    /// Whether this one, not paired yet, is `host`: by the key it advertised, or by an address and no other name.
    fn may_be(&self, host: &AccountHost, addresses: &[SavedAddress]) -> bool {
        self.host_key.is_none()
            && (self.hint_key.as_ref() == Some(&host.key)
                || self.mac_name.as_ref().is_none_or(|name| *name == host.name)
                    && addresses.iter().any(|address| self.is_at(address)))
    }
}

/// A device to save, not in any list yet.
#[uniffi::export(default(name = "", hint_key = None, mac_name = None, kind = None))]
pub fn new_device(
    name: String,
    addresses: Vec<SavedAddress>,
    hint_key: Option<String>,
    mac_name: Option<String>,
    kind: Option<DeviceKind>,
) -> SavedDevice {
    SavedDevice {
        id: random_id(),
        name,
        addresses,
        host_key: None,
        hint_key,
        machine: None,
        custom_addresses: false,
        mac_name,
        kind,
        agent_providers: None,
        settings: SessionSettings::default(),
    }
}

/// How sessions to one host start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct SessionSettings {
    /// The host's sound starts off.
    pub starts_muted: bool,
    pub performance: StreamLevel,
    /// `max_frame_rate`, `max_bitrate` and `motion` instead of `performance`.
    pub uses_custom_limits: bool,
    pub max_frame_rate: Integer,
    pub max_bitrate: Integer,
    pub motion: StreamMotion,
    /// With custom limits, whether the video may be HDR on a screen that shows it; without, it is whenever it can.
    pub high_dynamic_range: bool,
    /// The keys beside a phone's camera cutout in landscape.
    pub shortcut_above_cutout: Shortcut,
    pub shortcut_below_cutout: Shortcut,
}

impl Default for SessionSettings {
    fn default() -> Self {
        SessionSettings {
            starts_muted: false,
            performance: StreamLevel::Automatic,
            uses_custom_limits: false,
            max_frame_rate: Integer(60),
            max_bitrate: Integer(20_000_000),
            motion: StreamMotion::Smooth,
            high_dynamic_range: true,
            shortcut_above_cutout: Shortcut::Copy,
            shortcut_below_cutout: Shortcut::Paste,
        }
    }
}

#[uniffi::export]
impl SessionSettings {
    pub fn budget(&self) -> StreamBudget {
        if !self.uses_custom_limits {
            return StreamBudget::Level { level: self.performance };
        }
        let frame_spread = self.motion.frame_spread();
        StreamBudget::Custom { max_bitrate: self.max_bitrate, max_fps: self.max_frame_rate, frame_spread }
    }
}

/// The bitrates custom limits can be set to.
#[uniffi::export]
pub fn bitrate_steps() -> Vec<Integer> {
    [1, 2, 3, 5, 8, 12, 20, 30, 50, 80, 120, 150].map(|megabits| Integer(megabits * 1_000_000)).into()
}

/// The frame rates custom limits can be set to.
#[uniffi::export]
pub fn frame_rate_steps() -> Vec<Integer> {
    [15, 30, 60].map(Integer).into()
}

/// What a fast scroll gives up when the link can't carry it sharp: smooth it blurs and stays on time, sharp it comes later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum StreamMotion {
    Smooth,
    Balanced,
    Sharp,
}

impl StreamMotion {
    fn frame_spread(self) -> Integer {
        Integer(match self {
            StreamMotion::Smooth => 1,
            StreamMotion::Balanced => 2,
            StreamMotion::Sharp => 4,
        })
    }
}

/// A key press that a button beside the camera cutout sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum Shortcut {
    Copy,
    Paste,
    Cut,
    Undo,
    Redo,
    SelectAll,
    Find,
    Save,
    NewTab,
    CloseWindow,
    PreviousApp,
    Escape,
}

const TAB: u32 = 0xFF09;
const SHIFT: u32 = 0xFFE1;
const COMMAND: u32 = 0xFFEB;

#[uniffi::export]
impl Shortcut {
    /// The keys as a Mac's menus show them.
    pub fn symbol(&self) -> String {
        match self {
            Shortcut::Copy => "⌘C",
            Shortcut::Paste => "⌘V",
            Shortcut::Cut => "⌘X",
            Shortcut::Undo => "⌘Z",
            Shortcut::Redo => "⇧⌘Z",
            Shortcut::SelectAll => "⌘A",
            Shortcut::Find => "⌘F",
            Shortcut::Save => "⌘S",
            Shortcut::NewTab => "⌘T",
            Shortcut::CloseWindow => "⌘W",
            Shortcut::PreviousApp => "⌘⇥",
            Shortcut::Escape => "esc",
        }
        .into()
    }
}

impl Shortcut {
    /// The key, and those held down with it, as X11 keysyms.
    pub(crate) fn keys(self) -> (u32, &'static [u32]) {
        let letter = |letter: char| (u32::from(letter), &[COMMAND][..]);
        match self {
            Shortcut::Copy => letter('c'),
            Shortcut::Paste => letter('v'),
            Shortcut::Cut => letter('x'),
            Shortcut::Undo => letter('z'),
            Shortcut::Redo => (u32::from('z'), &[SHIFT, COMMAND]),
            Shortcut::SelectAll => letter('a'),
            Shortcut::Find => letter('f'),
            Shortcut::Save => letter('s'),
            Shortcut::NewTab => letter('t'),
            Shortcut::CloseWindow => letter('w'),
            Shortcut::PreviousApp => (TAB, &[COMMAND]),
            Shortcut::Escape => (super::live::ESCAPE, &[]),
        }
    }
}

/// A host one of the person's accounts lists: iCloud, Tailscale or Cloudflare.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AccountHost {
    pub key: String,
    pub name: String,
    pub addresses: Vec<String>,
    /// What it is, where the account says so.
    pub kind: Option<DeviceKind>,
    /// The machine it runs on, the same whatever its key. Only iCloud says so, where nobody but the person can write.
    pub machine: Option<String>,
    /// It has shown itself there lately.
    pub online: bool,
}

/// A host whose pairing window is open, found on the network or among the peers of a Tailnet.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NearbyHost {
    pub name: String,
    pub addresses: Vec<SavedAddress>,
    /// The key it advertises: only a hint of which host it is, never a reason to trust it.
    pub key: String,
}

/// A host as its Bonjour record has it, whose `addresses` are its names and IP addresses with commas between.
#[uniffi::export]
pub fn nearby_host(name: String, addresses: String, key: String) -> Option<NearbyHost> {
    let addresses: Vec<_> = addresses.split(',').filter(|host| !host.is_empty()).take(MOST_ADDRESSES).map(at).collect();
    (!addresses.is_empty()).then_some(NearbyHost { name, addresses, key })
}

fn at(host: &str) -> SavedAddress {
    SavedAddress { host: host.to_owned(), port: PORT }
}

fn addresses(hosts: &[String]) -> Vec<SavedAddress> {
    hosts.iter().take(MOST_ADDRESSES).map(|host| at(host)).collect()
}

fn given(name: &str) -> Option<String> {
    (!name.is_empty()).then(|| name.to_owned())
}

/// The passwords the app keeps, each under its host's key, so one is found again whatever entry the host is saved as.
#[uniffi::export(with_foreign)]
pub trait DevicePasswords: Send + Sync {
    fn forget(&self, key: String);
    /// A machine has a new key: `new` takes the password of `old`, unless it has its own.
    fn rekey(&self, old: String, new: String);
}

/// What is saved, in the file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Contents {
    devices: Vec<SavedDevice>,
    /// The hosts on an account that the person deleted: they stay out until restored or paired with again.
    deleted: HashSet<String>,
    /// The key of the host on this very device, which isn't one to connect to.
    local: Option<String>,
}

/// The saved devices, in the order the person put them, a new one last. Each change is written to the file at once.
#[derive(uniffi::Object)]
pub struct DeviceList {
    contents: Mutex<Contents>,
    /// `None` keeps the list only while the app runs.
    file: Option<PathBuf>,
    passwords: Arc<dyn DevicePasswords>,
}

#[uniffi::export]
impl DeviceList {
    /// The list kept in `file`.
    #[uniffi::constructor]
    pub fn new(file: String, passwords: Arc<dyn DevicePasswords>) -> Self {
        let contents = std::fs::read(&file).ok().and_then(|saved| serde_json::from_slice(&saved).ok());
        DeviceList { contents: Mutex::new(contents.unwrap_or_default()), file: Some(file.into()), passwords }
    }

    /// A made-up list, kept nowhere.
    #[uniffi::constructor]
    pub fn mock(devices: Vec<SavedDevice>, passwords: Arc<dyn DevicePasswords>) -> Self {
        let contents = Contents { devices, ..Contents::default() };
        DeviceList { contents: Mutex::new(contents), file: None, passwords }
    }

    pub fn devices(&self) -> Vec<SavedDevice> {
        self.read(|contents| contents.devices.clone())
    }

    pub fn local_host_key(&self) -> Option<String> {
        self.read(|contents| contents.local.clone())
    }

    /// This device runs the host with `key`, which leaves the list if it got there.
    pub fn set_local_host_key(&self, key: String) {
        self.change(|contents| {
            contents.local = Some(key.clone());
            contents.deleted.remove(&key);
            self.drop_where(contents, |device| device.host_key.as_ref().or(device.hint_key.as_ref()) == Some(&key));
        });
    }

    /// Another saved device at `address`, than the one `excluding`.
    pub fn duplicate(&self, address: SavedAddress, excluding: Option<String>) -> Option<SavedDevice> {
        self.read(|contents| {
            let mut others = contents.devices.iter().filter(|device| Some(&device.id) != excluding.as_ref());
            others.find(|device| device.is_at(&address)).cloned()
        })
    }

    /// Adds `device`, or takes what the person edited of the one with its id: its name, addresses and settings.
    pub fn save(&self, device: SavedDevice) {
        self.change(|contents| {
            let name = device.name.trim().to_owned();
            let Some(saved) = contents.devices.iter_mut().find(|saved| saved.id == device.id) else {
                let custom_addresses = device.hint_key.is_none() && !device.addresses.is_empty();
                contents.devices.push(SavedDevice { name, custom_addresses, ..device });
                return;
            };
            saved.custom_addresses |= saved.addresses != device.addresses;
            saved.name = name;
            saved.addresses = device.addresses;
            saved.settings = device.settings;
        });
    }

    /// Moves the device at `from` to `to`, counted without it.
    pub fn reorder(&self, from: u32, to: u32) {
        self.change(|contents| {
            let device = contents.devices.remove(from as usize);
            contents.devices.insert(to as usize, device);
        });
    }

    pub fn delete(&self, id: String) {
        self.change(|contents| {
            contents.deleted.extend(contents.find(&id).and_then(|device| device.host_key.clone()));
            self.drop_where(contents, |device| device.id == id);
        });
    }

    /// The hosts in `found` that aren't saved yet, each once.
    pub fn unsaved(&self, found: Vec<NearbyHost>) -> Vec<NearbyHost> {
        self.read(|contents| {
            let mut seen = HashSet::new();
            let is_saved = |host: &NearbyHost| {
                contents.devices.iter().any(|device| {
                    device.host_key.as_ref() == Some(&host.key)
                        || device.hint_key.as_ref() == Some(&host.key)
                        || host.addresses.iter().any(|address| device.is_at(address))
                })
            };
            found
                .into_iter()
                .filter(|host| {
                    contents.local.as_ref() != Some(&host.key) && !is_saved(host) && seen.insert(host.key.clone())
                })
                .collect()
        })
    }

    /// The hosts in `listed`, every account's together, that the person deleted, to offer them back. What one account
    /// leaves out of a host comes from the next that has it.
    pub fn deleted_hosts(&self, listed: Vec<AccountHost>) -> Vec<AccountHost> {
        self.read(|contents| {
            let mut offered: Vec<AccountHost> = Vec::new();
            for host in listed.into_iter().filter(|host| contents.deleted.contains(&host.key)) {
                let Some(known) = offered.iter_mut().find(|known| known.key == host.key) else {
                    offered.push(host);
                    continue;
                };
                if known.name.is_empty() {
                    known.name = host.name;
                }
                if known.addresses.is_empty() {
                    known.addresses = host.addresses;
                }
                known.kind = known.kind.or(host.kind);
                known.online |= host.online;
            }
            offered
        })
    }

    /// Puts a deleted host of an account back.
    pub fn restore(&self, host: AccountHost) -> SavedDevice {
        self.change(|contents| {
            contents.deleted.remove(&host.key);
            let device = SavedDevice::of(host);
            contents.devices.push(device.clone());
            device
        })
    }

    /// Saves each host an account lists, or brings the one already saved up to date. With `replaces_addresses`, those of
    /// a host that is online replace the ones the person didn't type; else they only fill in where there are none. A
    /// machine with a new key stays the one entry it was, and a host that isn't online is never added, as it may be a
    /// machine's old key.
    pub fn add_account_hosts(&self, hosts: Vec<AccountHost>, replaces_addresses: bool) {
        self.change(|contents| {
            for host in hosts {
                if contents.local.as_ref() == Some(&host.key) || contents.deleted.contains(&host.key) {
                    continue;
                }
                let addresses = addresses(&host.addresses);
                let devices = &mut contents.devices;
                let index = devices
                    .iter()
                    .position(|device| device.machine.is_some() && device.machine == host.machine)
                    .or_else(|| devices.iter().position(|device| device.host_key.as_ref() == Some(&host.key)))
                    .or_else(|| devices.iter().position(|device| device.may_be(&host, &addresses)));
                let Some(index) = index else {
                    if host.online {
                        devices.push(SavedDevice::of(host));
                    }
                    continue;
                };
                let id = devices[index].id.clone();
                self.pin(contents, host.key, host.machine, &id);
                let Some(device) = contents.find_mut(&id) else { continue };
                let replaces = replaces_addresses && host.online && !device.custom_addresses;
                if !addresses.is_empty() && (device.addresses.is_empty() || replaces) {
                    device.addresses = addresses;
                }
                device.mac_name = given(&host.name).or(device.mac_name.take());
                device.kind = device.kind.or(host.kind);
            }
        });
    }

    /// The host proved to have `key`.
    pub fn set_host_key(&self, key: String, id: String) {
        self.change(|contents| self.pin(contents, key, None, &id));
    }

    pub fn set_host_name(&self, name: String, id: String) {
        self.change(|contents| {
            if let Some(device) = contents.find_mut(&id) {
                device.mac_name = Some(name);
            }
        });
    }

    /// Takes in what the host said of itself, and the `key` it proved to have.
    pub fn note_host(&self, host: HostInfo, key: String, id: String) {
        self.change(|contents| {
            let Some(device) = contents.find_mut(&id) else { return };
            device.mac_name = Some(host.computer_name);
            device.kind = Some(host.platform.device_kind());
            device.agent_providers = Some(host.agent_providers);
            self.pin(contents, key, None, &id);
        });
    }
}

impl DeviceList {
    fn read<T>(&self, read: impl FnOnce(&Contents) -> T) -> T {
        read(&self.contents.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn change<T>(&self, change: impl FnOnce(&mut Contents) -> T) -> T {
        let mut contents = self.contents.lock().unwrap_or_else(PoisonError::into_inner);
        let before = contents.clone();
        let result = change(&mut contents);
        if let Some(file) = self.file.as_ref().filter(|_| *contents != before) {
            // Beside the file first, so one cut short never takes its place.
            let unfinished = file.with_extension("part");
            let saved = serde_json::to_vec(&*contents).expect("a list of plain values always serializes");
            if let Err(error) = std::fs::write(&unfinished, saved).and_then(|()| std::fs::rename(&unfinished, file)) {
                log::error!("The saved devices weren't written: {error}");
            }
        }
        result
    }

    fn drop_where(&self, contents: &mut Contents, drops: impl Fn(&SavedDevice) -> bool) {
        contents.devices.retain(|device| {
            let is_dropped = drops(device);
            if let Some(key) = device.host_key.clone().filter(|_| is_dropped) {
                self.passwords.forget(key);
            }
            !is_dropped
        });
    }

    /// The device `id` has `key`, on the `machine` an account says. Any other entry with that key was the same host all
    /// along: `id` stays, for the session running to it, and takes in the others, and the place of one that was higher.
    fn pin(&self, contents: &mut Contents, key: String, machine: Option<String>, id: &str) {
        if contents.local.as_ref() == Some(&key) {
            return self.drop_where(contents, |device| device.id == id);
        }
        let Some(mut index) = contents.devices.iter().position(|device| device.id == id) else { return };
        let mut device = contents.devices.remove(index);
        if let Some(old) = device.host_key.take_if(|old| *old != key) {
            // The machine may be another one too, unless an account says it only has a new key.
            device.machine = None;
            match machine {
                Some(_) => self.passwords.rekey(old, key.clone()),
                None => self.passwords.forget(old),
            }
        }
        device.machine = machine.or(device.machine);
        while let Some(other) = contents.devices.iter().position(|other| other.host_key.as_ref() == Some(&key)) {
            index = index.min(other);
            device.absorb(contents.devices.remove(other));
        }
        contents.deleted.remove(&key);
        // The Tailnet finds it by its key from now on. An address the person typed stays: Tailscale's own app may be
        // what reaches it there.
        if !device.custom_addresses {
            device.addresses.retain(|address| !address.is_on_tailnet());
        }
        device.hint_key = None;
        device.host_key = Some(key);
        contents.devices.insert(index, device);
    }
}

impl Contents {
    fn find(&self, id: &str) -> Option<&SavedDevice> {
        self.devices.iter().find(|device| device.id == id)
    }

    fn find_mut(&mut self, id: &str) -> Option<&mut SavedDevice> {
        self.devices.iter_mut().find(|device| device.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::HostPlatform;

    #[derive(Default)]
    struct Passwords(Mutex<Vec<String>>);

    impl DevicePasswords for Passwords {
        fn forget(&self, key: String) {
            self.0.lock().unwrap().push(format!("forget {key}"));
        }

        fn rekey(&self, old: String, new: String) {
            self.0.lock().unwrap().push(format!("{old} to {new}"));
        }
    }

    fn device(id: &str, host: &str, key: Option<&str>) -> SavedDevice {
        let device = new_device(String::new(), vec![at(host)], None, None, None);
        SavedDevice { id: id.into(), host_key: key.map(Into::into), ..device }
    }

    fn list(devices: Vec<SavedDevice>) -> (DeviceList, Arc<Passwords>) {
        let passwords = Arc::new(Passwords::default());
        (DeviceList::mock(devices, passwords.clone()), passwords)
    }

    fn host(key: &str, name: &str, addresses: &[&str]) -> AccountHost {
        let addresses = addresses.iter().map(|&address| address.into()).collect();
        let kind = Some(DeviceKind::Mac);
        AccountHost { key: key.into(), name: name.into(), addresses, kind, machine: None, online: true }
    }

    fn ids(list: &DeviceList) -> Vec<String> {
        list.devices().into_iter().map(|device| device.id).collect()
    }

    #[test]
    fn keeps_the_list_in_its_file() {
        let file = std::env::temp_dir().join(format!("pinnace-devices-{}.json", random_id()));
        let open = || DeviceList::new(file.to_str().unwrap().into(), Arc::new(Passwords::default()));
        let first = open();
        first.save(device("a", "a.local", None));
        first.set_local_host_key("own".into());
        let again = open();
        assert_eq!(again.devices(), first.devices());
        assert_eq!(again.local_host_key(), Some("own".into()));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn an_edit_leaves_what_the_host_said() {
        let (list, _) = list(vec![SavedDevice { mac_name: Some("Studio".into()), ..device("a", "a.local", Some("k")) }]);
        list.save(SavedDevice { name: " Mine ".into(), ..device("a", "b.local", None) });
        let saved = &list.devices()[0];
        assert_eq!(saved.host_key.as_deref(), Some("k"));
        assert_eq!(saved.mac_name.as_deref(), Some("Studio"));
        assert_eq!(saved.title().as_deref(), Some("Mine"));
        assert!(saved.custom_addresses);
    }

    #[test]
    fn pairing_folds_entries_for_one_host_together() {
        let named = SavedDevice { name: "Desk".into(), ..device("a", "a.local", Some("k")) };
        let (list, passwords) = list(vec![device("x", "x.local", Some("x")), named, device("b", "10.0.0.2", None)]);
        list.set_host_key("k".into(), "b".into());
        assert_eq!(ids(&list), ["x", "b"]);
        let kept = &list.devices()[1];
        assert_eq!(kept.name, "Desk");
        assert_eq!(kept.addresses, [at("10.0.0.2"), at("a.local")]);
        assert!(passwords.0.lock().unwrap().is_empty());
    }

    #[test]
    fn is_reached_where_its_accounts_say() {
        let accounts = vec![host("k", "", &["a.local", "100.64.0.1"]), host("other", "", &["b.local"])];
        let reachable = device("a", "a.local", Some("k")).reachable_addresses(accounts);
        assert_eq!(reachable, [at("a.local"), at("100.64.0.1")]);
    }

    #[test]
    fn this_devices_own_host_stays_out() {
        let (list, passwords) = list(vec![device("a", "a.local", Some("own")), device("b", "b.local", None)]);
        list.set_local_host_key("own".into());
        list.add_account_hosts(vec![host("own", "Me", &[])], true);
        list.set_host_key("own".into(), "b".into());
        assert_eq!(ids(&list), Vec::<String>::new());
        assert_eq!(*passwords.0.lock().unwrap(), ["forget own"]);
    }

    #[test]
    fn a_deleted_account_host_comes_back_only_when_asked() {
        let (list, _) = list(vec![device("a", "a.local", Some("k"))]);
        list.delete("a".into());
        let mut nameless = host("k", "", &["a.local"]);
        nameless.kind = None;
        list.add_account_hosts(vec![nameless.clone()], true);
        assert!(list.devices().is_empty());
        let offered = list.deleted_hosts(vec![nameless, host("k", "Studio", &["b.local"]), host("other", "", &[])]);
        assert_eq!(offered, [host("k", "Studio", &["a.local"])]);
        list.restore(offered[0].clone());
        assert_eq!(list.devices()[0].title().as_deref(), Some("Studio"));
        assert!(list.deleted_hosts(offered).is_empty());
    }

    #[test]
    fn accounts_refresh_only_what_the_person_did_not_type() {
        let typed = SavedDevice { custom_addresses: true, ..device("typed", "mine", Some("t")) };
        let (list, _) = list(vec![device("found", "old", Some("f")), typed, device("unpaired", "new.local", None)]);
        let hosts = || vec![host("f", "F", &["new"]), host("t", "T", &["new"]), host("u", "U", &["NEW.local"])];
        list.add_account_hosts(hosts(), false);
        assert_eq!(list.devices()[0].addresses, [at("old")]);
        list.add_account_hosts(hosts(), true);
        let devices = list.devices();
        assert_eq!(devices[0].addresses, [at("new")]);
        assert_eq!(devices[1].addresses, [at("mine")]);
        assert_eq!(devices[2].host_key.as_deref(), Some("u"));
        assert_eq!(devices.len(), 3);
    }

    #[test]
    fn a_paired_host_keeps_its_lan_address_instead_of_its_tailnet_one() {
        let typed = SavedDevice { custom_addresses: true, ..device("typed", "100.64.0.2", None) };
        let (list, _) = list(vec![device("found", "100.64.0.1", None), typed, device("lan", "100.128.0.1", None)]);
        list.set_host_key("f".into(), "found".into());
        list.set_host_key("t".into(), "typed".into());
        list.set_host_key("l".into(), "lan".into());
        let addresses = || list.devices().into_iter().map(|device| device.addresses).collect::<Vec<_>>();
        assert_eq!(addresses(), [vec![], vec![at("100.64.0.2")], vec![at("100.128.0.1")]]);
        list.add_account_hosts(vec![host("f", "", &["192.168.1.9"]), host("t", "", &["192.168.1.8"])], false);
        assert_eq!(addresses(), [vec![at("192.168.1.9")], vec![at("100.64.0.2")], vec![at("100.128.0.1")]]);
    }

    #[test]
    fn a_machine_with_a_new_key_stays_one_entry() {
        let (list, passwords) = list(vec![SavedDevice { name: "Desk".into(), ..device("a", "a.local", Some("1")) }]);
        let on_icloud = |key: &str| {
            let host = AccountHost { machine: Some("m".into()), ..host(key, "Studio", &["a.local"]) };
            list.add_account_hosts(vec![host], true);
        };
        on_icloud("1");
        on_icloud("2");
        assert_eq!(ids(&list), ["a"]);
        assert_eq!(list.devices()[0].host_key.as_deref(), Some("2"));
        // Tailscale lists the next key before iCloud says whose it is.
        list.add_account_hosts(vec![host("3", "Studio", &["100.64.0.1"])], false);
        assert_eq!(list.devices().len(), 2);
        on_icloud("3");
        let devices = list.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!((devices[0].name.as_str(), devices[0].host_key.as_deref()), ("Desk", Some("3")));
        assert_eq!((devices[0].id.as_str(), devices[0].machine.as_deref()), ("a", Some("m")));
        assert_eq!(*passwords.0.lock().unwrap(), ["1 to 2", "2 to 3"]);
        // Cloudflare still has the row of an old key.
        list.add_account_hosts(vec![AccountHost { online: false, ..host("1", "Studio", &["a.local"]) }], true);
        assert_eq!(list.devices().len(), 1);
    }

    #[test]
    fn an_entry_paired_with_another_machine_stays_with_it() {
        let (list, passwords) = list(vec![device("a", "a.local", None)]);
        let on_icloud = || vec![AccountHost { machine: Some("m".into()), ..host("1", "Studio", &["a.local"]) }];
        list.add_account_hosts(on_icloud(), true);
        list.set_host_key("2".into(), "a".into());
        list.add_account_hosts(on_icloud(), true);
        let keys: Vec<_> = list.devices().into_iter().filter_map(|device| device.host_key).collect();
        assert_eq!(keys, ["2", "1"]);
        assert_eq!(*passwords.0.lock().unwrap(), ["forget 1"]);
    }

    #[test]
    fn nearby_hosts_show_once_until_saved() {
        let (list, _) = list(vec![device("a", "a.local", None)]);
        let found = |name: &str, key: &str| nearby_host(name.into(), format!("{name}.local,,10.0.0.9"), key.into()).unwrap();
        let unsaved = list.unsaved(vec![found("a", "1"), found("b", "2"), found("c", "2")]);
        assert_eq!(unsaved, [found("b", "2")]);
        assert_eq!(nearby_host("d".into(), String::new(), "4".into()), None);
    }

    #[test]
    fn a_host_tells_what_it_is() {
        let (list, _) = list(vec![device("a", "a.local", None)]);
        let info = HostInfo {
            computer_name: "Pixel".into(),
            platform: HostPlatform::Android,
            version: "1".into(),
            features: Vec::new(),
            agent_providers: vec!["codex".into()],
            controller: None,
            locked: None,
            update: None,
            portholes: Vec::new(),
        };
        list.note_host(info, "k".into(), "a".into());
        let saved = &list.devices()[0];
        assert!(saved.has_agents());
        assert_eq!((saved.kind, saved.host_key.as_deref()), (Some(DeviceKind::Android), Some("k")));
    }
}
