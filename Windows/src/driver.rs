//! Installs and removes the SudoVDA virtual display driver (`vdisplay`) the host carries (`../drivers/sudovda`), so
//! that nobody has to find and install it first.
//!
//! SudoVDA's catalog is signed by SudoMaker's own self-signed certificate, which Windows trusts only once it is a root
//! certificate. Rather than trust SudoMaker's key on the PC for good, the host signs the same catalog afresh with a
//! certificate it makes on the PC for this install, and trusts that one: its private key lives in memory only, for the
//! one signature, so nobody can sign anything else with it. A user-mode driver needs no more: no Microsoft signature,
//! Secure Boot or not.
//!
//! Both take an administrator: `--install-display-driver` and `--uninstall-display-driver`, which the panel runs through
//! a UAC prompt (`autostart::run_as_administrator`).

use std::path::{Path, PathBuf};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, DIUNINSTALLDRIVER_FLAGS, DiUninstallDriverW, GUID_DEVCLASS_DISPLAY,
    HDEVINFO, SETUP_DI_GET_CLASS_DEVS_FLAGS, SP_DEVINFO_DATA, SPDRP_HARDWAREID, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW, SetupDiSetDeviceRegistryPropertyW,
    UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS, UpdateDriverForPlugAndPlayDevicesW,
};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Security::Cryptography::{
    BCRYPT_RSA_ALGORITHM, CERT_CONTEXT, CERT_CREATE_SELFSIGN_NO_KEY_INFO, CERT_EXTENSION, CERT_EXTENSIONS,
    CERT_FIND_SUBJECT_STR_W, CERT_KEY_SPEC, CERT_NCRYPT_KEY_SPEC, CERT_OPEN_STORE_FLAGS, CERT_STORE_ADD_REPLACE_EXISTING,
    CERT_STORE_PROV_SYSTEM_W, CERT_SYSTEM_STORE_LOCAL_MACHINE, CERT_X500_NAME_STR, CMSG_CONTENT_PARAM,
    CMSG_INNER_CONTENT_TYPE_PARAM, CMSG_SIGNED, CMSG_SIGNED_ENCODE_INFO, CMSG_SIGNER_ENCODE_INFO,
    CMSG_SIGNER_ENCODE_INFO_0, CRYPT_ALGORITHM_IDENTIFIER, CRYPT_ATTRIBUTE, CRYPT_INTEGER_BLOB, CertAddEncodedCertificateToStore,
    CertCloseStore, CertCreateSelfSignCertificate, CertDeleteCertificateFromStore, CertDuplicateCertificateContext,
    CertFindCertificateInStore, CertFreeCertificateContext, CertOpenStore, CertStrToNameW, CryptMsgClose, CryptMsgGetParam,
    CryptMsgOpenToDecode, CryptMsgOpenToEncode, CryptMsgUpdate, HCERTSTORE, HCRYPTPROV_OR_NCRYPT_KEY_HANDLE,
    MS_KEY_STORAGE_PROVIDER, NCRYPT_FLAGS, NCRYPT_HANDLE, NCRYPT_KEY_HANDLE, NCRYPT_LENGTH_PROPERTY, NCRYPT_PROV_HANDLE,
    NCryptCreatePersistedKey, NCryptFinalizeKey, NCryptFreeObject, NCryptOpenStorageProvider, NCryptSetProperty,
    PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::core::{BOOL, HSTRING, PCSTR, PCWSTR, PSTR, s, w};

const INF: &[u8] = include_bytes!("../drivers/sudovda/SudoVDA.inf");
const DLL: &[u8] = include_bytes!("../drivers/sudovda/SudoVDA.dll");
const CATALOG: &[u8] = include_bytes!("../drivers/sudovda/sudovda.cat");

/// The adapter's hardware ID, as the INF matches it and `vdisplay` finds it.
const HARDWARE_ID: &str = "root\\sudomaker\\sudovda";
/// The subject of each certificate an install made, to find them again when the driver goes.
const SUBJECT: &str = "Pinnace Host virtual display driver";
/// A catalog's content: a certificate trust list.
const CTL: &str = "1.3.6.1.4.1.311.10.1";
/// The certificate can sign code (the extended key usage `1.3.6.1.5.5.7.3.3`), and only that.
const CODE_SIGNING_ONLY: &[u8] = &[0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03];
/// An empty `SpcSpOpusInfo`, the authenticated attribute Authenticode signatures carry; with it, the content type and
/// digest go in as attributes too.
const OPUS_INFO: &[u8] = &[0x30, 0x00];

const ENCODING: u32 = X509_ASN_ENCODING.0 | PKCS_7_ASN_ENCODING.0;

/// Installs the driver unless its adapter is there already, signing its catalog on the way.
pub fn install() -> anyhow::Result<()> {
    if crate::vdisplay::adapter_installed() {
        log::info!("The virtual display driver is installed already");
        return Ok(());
    }
    let folder = unpack(&sign_catalog()?)?;
    let result = install_from(&folder);
    let _ = std::fs::remove_dir_all(&folder);
    result
}

/// Removes the adapter, the driver package and the certificates installs made.
pub fn uninstall() -> anyhow::Result<()> {
    let removed = remove_adapters();
    // The package is named by an INF with the same contents; the catalog has nothing to do with which one it is.
    let folder = unpack(CATALOG)?;
    let inf = HSTRING::from(folder.join("SudoVDA.inf").as_os_str());
    let mut reboot = BOOL(0);
    // SAFETY: the path lives for the call.
    let package = unsafe { DiUninstallDriverW(None, &inf, DIUNINSTALLDRIVER_FLAGS(0), Some(&mut reboot)) };
    let _ = std::fs::remove_dir_all(&folder);
    if let Err(error) = &package {
        log::info!("No driver package removed: {error}");
    }
    for store in [w!("Root"), w!("TrustedPublisher")] {
        forget_certificates(store)?;
    }
    log::info!("Removed the virtual display driver ({removed} adapter(s))");
    Ok(())
}

/// SudoVDA's catalog, signed by a certificate made now and trusted on this PC, whose private key is gone once this
/// returns.
fn sign_catalog() -> anyhow::Result<Vec<u8>> {
    let content = catalog_content(CATALOG)?;
    let key = EphemeralKey::new()?;
    let certificate = key.self_signed()?;
    // SAFETY: `certificate` is a live context; its encoding lives as long as it does.
    let encoded = unsafe {
        let context = &*certificate.0;
        std::slice::from_raw_parts(context.pbCertEncoded, context.cbCertEncoded as usize).to_vec()
    };
    let signed = sign(&content, &certificate, &key)?;
    for store in [w!("Root"), w!("TrustedPublisher")] {
        trust(store, &encoded)?;
    }
    log::info!("Signed the virtual display driver's catalog with a certificate of this PC's own");
    Ok(signed)
}

/// The certificate trust list a signed catalog carries: the files and their hashes.
fn catalog_content(catalog: &[u8]) -> anyhow::Result<Vec<u8>> {
    // SAFETY: the message is closed on every path; each parameter is read into a buffer of the size it gave.
    unsafe {
        let message = CryptMsgOpenToDecode(ENCODING, 0, 0, None, None, None);
        if message.is_null() {
            anyhow::bail!("can't read the catalog: {}", windows::core::Error::from_win32());
        }
        let read = (|| {
            CryptMsgUpdate(message, Some(catalog), true)?;
            let inner = parameter(message, CMSG_INNER_CONTENT_TYPE_PARAM)?;
            if inner.split(|byte| *byte == 0).next() != Some(CTL.as_bytes()) {
                anyhow::bail!("the catalog holds no trust list");
            }
            parameter(message, CMSG_CONTENT_PARAM)
        })();
        let _ = CryptMsgClose(Some(message));
        read
    }
}

/// # Safety
/// `message` is an open message.
unsafe fn parameter(message: *const core::ffi::c_void, kind: u32) -> anyhow::Result<Vec<u8>> {
    let mut length = 0u32;
    // SAFETY: the caller's message; the buffer is the size the first call gave.
    unsafe {
        CryptMsgGetParam(message, kind, 0, None, &mut length)?;
        let mut buffer = vec![0u8; length as usize];
        CryptMsgGetParam(message, kind, 0, Some(buffer.as_mut_ptr().cast()), &mut length)?;
        buffer.truncate(length as usize);
        Ok(buffer)
    }
}

/// `content`, a trust list, signed with SHA-256 by `key` as `certificate`, with the certificate inside: a catalog.
fn sign(content: &[u8], certificate: &Certificate, key: &EphemeralKey) -> anyhow::Result<Vec<u8>> {
    let mut opus = CRYPT_INTEGER_BLOB { cbData: OPUS_INFO.len() as u32, pbData: OPUS_INFO.as_ptr().cast_mut() };
    let mut attribute = CRYPT_ATTRIBUTE { pszObjId: PSTR(s!("1.3.6.1.4.1.311.2.1.12").as_ptr().cast_mut()), cValue: 1, rgValue: &mut opus };
    // SAFETY: the certificate is live for the call, and every pointer below outlives the message.
    unsafe {
        let context = &*certificate.0;
        let mut signer = CMSG_SIGNER_ENCODE_INFO {
            cbSize: size_of::<CMSG_SIGNER_ENCODE_INFO>() as u32,
            pCertInfo: context.pCertInfo,
            Anonymous: CMSG_SIGNER_ENCODE_INFO_0 { hNCryptKey: key.key },
            dwKeySpec: CERT_NCRYPT_KEY_SPEC.0,
            HashAlgorithm: algorithm(s!("2.16.840.1.101.3.4.2.1")),
            pvHashAuxInfo: std::ptr::null_mut(),
            cAuthAttr: 1,
            rgAuthAttr: &mut attribute,
            cUnauthAttr: 0,
            rgUnauthAttr: std::ptr::null_mut(),
        };
        let mut encoded = CRYPT_INTEGER_BLOB { cbData: context.cbCertEncoded, pbData: context.pbCertEncoded };
        let info = CMSG_SIGNED_ENCODE_INFO {
            cbSize: size_of::<CMSG_SIGNED_ENCODE_INFO>() as u32,
            cSigners: 1,
            rgSigners: &mut signer,
            cCertEncoded: 1,
            rgCertEncoded: &mut encoded,
            cCrlEncoded: 0,
            rgCrlEncoded: std::ptr::null_mut(),
        };
        let inner = std::ffi::CString::new(CTL)?;
        let message =
            CryptMsgOpenToEncode(ENCODING, 0, CMSG_SIGNED, (&raw const info).cast(), PCSTR(inner.as_ptr().cast()), None);
        if message.is_null() {
            anyhow::bail!("can't sign the catalog: {}", windows::core::Error::from_win32());
        }
        let signed = CryptMsgUpdate(message, Some(content), true)
            .map_err(anyhow::Error::from)
            .and_then(|()| parameter(message, CMSG_CONTENT_PARAM));
        let _ = CryptMsgClose(Some(message));
        signed
    }
}

fn algorithm(oid: PCSTR) -> CRYPT_ALGORITHM_IDENTIFIER {
    CRYPT_ALGORITHM_IDENTIFIER { pszObjId: PSTR(oid.0.cast_mut()), Parameters: CRYPT_INTEGER_BLOB::default() }
}

/// An RSA key that never touches the disk: made without a name, it lives in this process until it is freed.
struct EphemeralKey {
    provider: NCRYPT_PROV_HANDLE,
    key: NCRYPT_KEY_HANDLE,
}

impl EphemeralKey {
    fn new() -> anyhow::Result<Self> {
        let mut provider = NCRYPT_PROV_HANDLE::default();
        let mut key = NCRYPT_KEY_HANDLE::default();
        // SAFETY: both handles are freed on drop; the length outlives its call.
        unsafe {
            NCryptOpenStorageProvider(&mut provider, MS_KEY_STORAGE_PROVIDER, 0)?;
            let mut made = EphemeralKey { provider, key };
            NCryptCreatePersistedKey(provider, &mut key, BCRYPT_RSA_ALGORITHM, PCWSTR::null(), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0))?;
            made.key = key;
            NCryptSetProperty(NCRYPT_HANDLE(key.0), NCRYPT_LENGTH_PROPERTY, &3072u32.to_le_bytes(), NCRYPT_FLAGS(0))?;
            NCryptFinalizeKey(key, NCRYPT_FLAGS(0))?;
            Ok(made)
        }
    }

    /// A self-signed certificate for signing code, of this key, good until 2099: a driver whose signature expired
    /// would no longer load, and with no key left there is nothing to renew it with.
    fn self_signed(&self) -> anyhow::Result<Certificate> {
        let subject: Vec<u16> = format!("CN={SUBJECT}").encode_utf16().chain([0]).collect();
        let mut length = 0u32;
        // SAFETY: the name is read into a buffer of the size the first call gave; every pointer outlives the call.
        unsafe {
            CertStrToNameW(X509_ASN_ENCODING, PCWSTR(subject.as_ptr()), CERT_X500_NAME_STR, None, None, &mut length, None)?;
            let mut name = vec![0u8; length as usize];
            CertStrToNameW(
                X509_ASN_ENCODING,
                PCWSTR(subject.as_ptr()),
                CERT_X500_NAME_STR,
                None,
                Some(name.as_mut_ptr()),
                &mut length,
                None,
            )?;
            let name = CRYPT_INTEGER_BLOB { cbData: length, pbData: name.as_mut_ptr() };
            let mut usage = CERT_EXTENSION {
                pszObjId: PSTR(s!("2.5.29.37").as_ptr().cast_mut()),
                fCritical: BOOL(0),
                Value: CRYPT_INTEGER_BLOB { cbData: CODE_SIGNING_ONLY.len() as u32, pbData: CODE_SIGNING_ONLY.as_ptr().cast_mut() },
            };
            let extensions = CERT_EXTENSIONS { cExtension: 1, rgExtension: &mut usage };
            let until = SYSTEMTIME { wYear: 2099, wMonth: 12, wDay: 31, ..Default::default() };
            let signature = algorithm(s!("1.2.840.113549.1.1.11"));
            let made = CertCreateSelfSignCertificate(
                Some(HCRYPTPROV_OR_NCRYPT_KEY_HANDLE(self.key.0)),
                &name,
                // The key has no name to point at, and nothing on the certificate should lead to it.
                CERT_CREATE_SELFSIGN_NO_KEY_INFO,
                None,
                Some(&signature),
                None,
                Some(&until),
                Some(&extensions),
            );
            if made.is_null() {
                anyhow::bail!("can't make a certificate: {}", windows::core::Error::from_win32());
            }
            Ok(Certificate(made))
        }
    }
}

impl Drop for EphemeralKey {
    fn drop(&mut self) {
        // SAFETY: handles this owns, freed once; an unnamed key is gone with its handle.
        unsafe {
            if self.key.0 != 0 {
                let _ = NCryptFreeObject(NCRYPT_HANDLE(self.key.0));
            }
            if self.provider.0 != 0 {
                let _ = NCryptFreeObject(NCRYPT_HANDLE(self.provider.0));
            }
        }
    }
}

struct Certificate(*mut CERT_CONTEXT);

impl Drop for Certificate {
    fn drop(&mut self) {
        // SAFETY: a context this owns, freed once.
        unsafe {
            let _ = CertFreeCertificateContext(Some(self.0));
        }
    }
}

/// The local machine's certificate store `name`, closed on drop.
struct Store(HCERTSTORE);

impl Store {
    fn open(name: PCWSTR) -> anyhow::Result<Self> {
        // SAFETY: the name is a static string.
        let store = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                Default::default(),
                None,
                CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE),
                Some(name.0.cast()),
            )?
        };
        Ok(Store(store))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: a store this owns, closed once.
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

/// Adds the certificate `encoded`, nothing but its bytes, to the local machine's store `name`.
fn trust(name: PCWSTR, encoded: &[u8]) -> anyhow::Result<()> {
    let store = Store::open(name)?;
    // SAFETY: the store is open; the bytes outlive the call.
    unsafe { CertAddEncodedCertificateToStore(Some(store.0), X509_ASN_ENCODING, encoded, CERT_STORE_ADD_REPLACE_EXISTING, None)? };
    Ok(())
}

/// Takes every certificate an install made out of the local machine's store `name`.
fn forget_certificates(name: PCWSTR) -> anyhow::Result<()> {
    let store = Store::open(name)?;
    let subject: Vec<u16> = SUBJECT.encode_utf16().chain([0]).collect();
    let mut previous: Option<*const CERT_CONTEXT> = None;
    // SAFETY: each found context is passed back to find the next; a deleted one is a duplicate, which deleting frees.
    unsafe {
        loop {
            let found = CertFindCertificateInStore(
                store.0,
                X509_ASN_ENCODING,
                0,
                CERT_FIND_SUBJECT_STR_W,
                Some(subject.as_ptr().cast()),
                previous,
            );
            if found.is_null() {
                break;
            }
            let _ = CertDeleteCertificateFromStore(CertDuplicateCertificateContext(Some(found)));
            previous = Some(found);
        }
    }
    Ok(())
}

/// Writes the INF, the DLL and `catalog` into a folder of their own.
fn unpack(catalog: &[u8]) -> anyhow::Result<PathBuf> {
    let folder = std::env::temp_dir().join(format!("PinnaceSudoVDA-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    for (name, bytes) in [("SudoVDA.inf", INF), ("SudoVDA.dll", DLL), ("sudovda.cat", catalog)] {
        std::fs::write(folder.join(name), bytes)?;
    }
    Ok(folder)
}

/// Makes the adapter's device node, as a root-enumerated display adapter, and installs the driver in `folder` on it.
fn install_from(folder: &Path) -> anyhow::Result<()> {
    let hardware_id: Vec<u16> = HARDWARE_ID.encode_utf16().chain([0, 0]).collect();
    let id_bytes: Vec<u8> = hardware_id.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    // SAFETY: the device list is destroyed on every path; every buffer outlives its call.
    unsafe {
        let devices = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None)?;
        let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        let registered = (|| -> windows::core::Result<()> {
            SetupDiCreateDeviceInfoW(
                devices,
                w!("Display"),
                &GUID_DEVCLASS_DISPLAY,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut device),
            )?;
            SetupDiSetDeviceRegistryPropertyW(devices, &mut device, SPDRP_HARDWAREID, Some(&id_bytes))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, devices, Some(&device))
        })();
        if let Err(error) = registered {
            let _ = SetupDiDestroyDeviceInfoList(devices);
            anyhow::bail!("can't make the virtual display adapter: {error}");
        }
        let inf = HSTRING::from(folder.join("SudoVDA.inf").as_os_str());
        let mut reboot = BOOL(0);
        let installed = UpdateDriverForPlugAndPlayDevicesW(
            None,
            PCWSTR(hardware_id.as_ptr()),
            &inf,
            UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS(0),
            Some(&mut reboot),
        );
        if let Err(error) = installed {
            // No adapter without its driver is left behind.
            let _ = SetupDiCallClassInstaller(DIF_REMOVE, devices, Some(&device));
            let _ = SetupDiDestroyDeviceInfoList(devices);
            anyhow::bail!("Windows didn't install the virtual display driver: {error}");
        }
        let _ = SetupDiDestroyDeviceInfoList(devices);
        log::info!("Installed the virtual display driver{}", if reboot.as_bool() { "; it starts after a restart" } else { "" });
    }
    Ok(())
}

/// Removes every adapter of SudoVDA's, present or not; how many.
fn remove_adapters() -> usize {
    let mut removed = 0;
    // SAFETY: the device list is destroyed once read; each property is read into a buffer of its stated size.
    unsafe {
        let Ok(devices) =
            SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, SETUP_DI_GET_CLASS_DEVS_FLAGS(0))
        else {
            return 0;
        };
        for index in 0.. {
            let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(devices, index, &mut device).is_err() {
                break;
            }
            if is_sudovda(devices, &device) && SetupDiCallClassInstaller(DIF_REMOVE, devices, Some(&device)).is_ok() {
                removed += 1;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(devices);
    }
    removed
}

/// # Safety
/// `device` is of `devices`, which is open.
unsafe fn is_sudovda(devices: HDEVINFO, device: &SP_DEVINFO_DATA) -> bool {
    let mut buffer = [0u8; 1024];
    // SAFETY: the caller's list; the buffer is its stated size.
    if unsafe { SetupDiGetDeviceRegistryPropertyW(devices, device, SPDRP_HARDWAREID, None, Some(&mut buffer), None) }.is_err() {
        return false;
    }
    let units: Vec<u16> = buffer.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    String::from_utf16_lossy(&units).to_lowercase().split('\0').any(|id| id == HARDWARE_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The catalog as signed afresh carries the same trust list, with the hashes of the INF and the DLL, as SudoMaker's.
    /// Makes and frees a key, and touches no certificate store.
    #[test]
    fn the_catalog_signed_afresh_lists_the_same_files() {
        let started = std::time::Instant::now();
        let content = catalog_content(CATALOG).unwrap();
        let key = EphemeralKey::new().unwrap();
        eprintln!("key in {:?}", started.elapsed());
        let certificate = key.self_signed().unwrap();
        eprintln!("certificate in {:?}", started.elapsed());
        let signed = sign(&content, &certificate, &key).unwrap();
        eprintln!("signed in {:?}", started.elapsed());
        assert_ne!(signed, CATALOG);
        assert_eq!(catalog_content(&signed).unwrap(), content);
    }

    #[test]
    fn the_driver_files_are_as_shipped() {
        // UTF-16 with its byte order mark, as the catalog hashed it: a line ending converted would change it.
        assert_eq!(&INF[..2], &[0xff, 0xfe]);
        assert_eq!(&DLL[..2], b"MZ");
    }
}
