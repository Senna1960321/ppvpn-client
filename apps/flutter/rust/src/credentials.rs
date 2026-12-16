//! The saved sign-in: the client's one opaque blob, kept where and as the
//! native apps keep it, so that either app finds the other's:
//! - macOS: the 0600 file `credentials` in the data directory, out of Time
//!   Machine (apps/macos FileCredentialStore; its Debug builds use
//!   `credentials.debug`, this app always the release name);
//! - Windows: one generic credential in the Credential Manager, target
//!   `PPVPN/desktop.credentials`, user `PPVPN`, persisted per machine
//!   (apps/windows CredentialStore);
//! - iOS: one generic password in the app's Keychain (#473), out of the
//!   App Group container the data directory is: the packet tunnel does not
//!   need the sign-in.
//! - Android: the 0600 file `credentials.sealed` in the app's own files,
//!   the blob sealed with an AES-GCM key that never leaves the Android
//!   Keystore (#473, runner/android Credentials.kt, over JNI: android.rs);
//!   the plain file `credentials` earlier builds wrote is moved over.
//!
//! With `PPVPN_FLUTTER_HOME` (the end-to-end tests) it is always the file,
//! in that home, so a test never touches a keyring.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ppvpn_client::PlatformError;

/// The native apps' file name (macOS release builds, Linux).
const FILE: &str = "credentials";
/// Android's sealed blob, beside it.
#[cfg(target_os = "android")]
const SEALED_FILE: &str = "credentials.sealed";

fn failure(message: impl Into<String>) -> PlatformError {
    PlatformError::Failed {
        message: message.into(),
    }
}

fn failed(error: std::io::Error) -> PlatformError {
    failure(error.to_string())
}

pub(crate) enum Store {
    File(FileStore),
    #[cfg(windows)]
    CredentialManager,
    #[cfg(target_os = "ios")]
    Keychain,
    #[cfg(target_os = "android")]
    Keystore(keystore::Sealed),
}

impl Store {
    pub(crate) fn new(data_dir: &str) -> Self {
        let file = || FileStore(Path::new(data_dir).join(FILE));
        if crate::dirs::home_override().is_some() {
            Self::File(file())
        } else {
            Self::native(file)
        }
    }

    #[cfg(windows)]
    fn native(_file: impl FnOnce() -> FileStore) -> Self {
        Self::CredentialManager
    }

    #[cfg(target_os = "ios")]
    fn native(_file: impl FnOnce() -> FileStore) -> Self {
        Self::Keychain
    }

    #[cfg(target_os = "android")]
    fn native(file: impl FnOnce() -> FileStore) -> Self {
        let plain = file();
        let sealed = FileStore(plain.0.with_file_name(SEALED_FILE));
        Self::Keystore(keystore::Sealed { sealed, plain })
    }

    #[cfg(not(any(windows, target_os = "ios", target_os = "android")))]
    fn native(file: impl FnOnce() -> FileStore) -> Self {
        Self::File(file())
    }

    pub(crate) fn load(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        match self {
            Self::File(file) => file.load(),
            #[cfg(windows)]
            Self::CredentialManager => credential_manager::load(),
            #[cfg(target_os = "ios")]
            Self::Keychain => keychain::load(),
            #[cfg(target_os = "android")]
            Self::Keystore(sealed) => sealed.load(),
        }
    }

    pub(crate) fn save(&self, blob: Vec<u8>) -> Result<(), PlatformError> {
        match self {
            Self::File(file) => file.save(&blob),
            #[cfg(windows)]
            Self::CredentialManager => credential_manager::save(blob),
            #[cfg(target_os = "ios")]
            Self::Keychain => keychain::save(&blob),
            #[cfg(target_os = "android")]
            Self::Keystore(sealed) => sealed.save(&blob),
        }
    }

    pub(crate) fn delete(&self) -> Result<(), PlatformError> {
        match self {
            Self::File(file) => file.delete(),
            #[cfg(windows)]
            Self::CredentialManager => credential_manager::delete(),
            #[cfg(target_os = "ios")]
            Self::Keychain => keychain::delete(),
            #[cfg(target_os = "android")]
            Self::Keystore(sealed) => sealed.delete(),
        }
    }
}

/// The blob as a file, readable only by the owner on macOS and Linux.
pub(crate) struct FileStore(PathBuf);

impl FileStore {
    fn load(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        match fs::read(&self.0) {
            Ok(blob) => Ok(Some(blob)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(failed(error)),
        }
    }

    /// Written to a 0600 temporary file and renamed over the old one, so the
    /// blob is never readable by others, not even briefly.
    fn save(&self, blob: &[u8]) -> Result<(), PlatformError> {
        if let Some(directory) = self.0.parent() {
            fs::create_dir_all(directory).map_err(failed)?;
        }
        let partial = self.0.with_extension("new");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&partial).map_err(failed)?;
        std::io::Write::write_all(&mut file, blob).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        fs::rename(&partial, &self.0).map_err(failed)?;
        // Keep the sign-in out of Time Machine backups.
        #[cfg(target_os = "macos")]
        crate::cf::exclude_from_backup(&self.0);
        Ok(())
    }

    fn delete(&self) -> Result<(), PlatformError> {
        match fs::remove_file(&self.0) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }
}

/// Windows: the native app's generic credential (per user, protected by
/// Windows with DPAPI).
#[cfg(windows)]
mod credential_manager {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use ppvpn_client::PlatformError;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND, WIN32_ERROR};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    use super::failure;

    /// CredentialStore.Target in apps/windows (the fake backend's
    /// `.fake` target is the native app's screenshot mode, not used here).
    const TARGET: &str = "PPVPN/desktop.credentials";
    const USER_NAME: &str = "PPVPN";

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain(Some(0)).collect()
    }

    fn os_failure(code: WIN32_ERROR) -> PlatformError {
        failure(std::io::Error::from_raw_os_error(code as i32).to_string())
    }

    pub(super) fn load() -> Result<Option<Vec<u8>>, PlatformError> {
        let target = wide(TARGET);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: a NUL-terminated target and an out pointer for the result.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
            // SAFETY: no other call in between.
            let error = unsafe { GetLastError() };
            return match error {
                ERROR_NOT_FOUND => Ok(None),
                error => Err(os_failure(error)),
            };
        }
        // SAFETY: CredReadW succeeded, so `credential` is its result (freed
        // once here) and the blob is CredentialBlobSize bytes.
        let blob = unsafe {
            let read = &*credential;
            let blob = if read.CredentialBlob.is_null() || read.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(read.CredentialBlob, read.CredentialBlobSize as usize)
                    .to_vec()
            };
            CredFree(credential.cast_const().cast());
            blob
        };
        Ok(Some(blob))
    }

    pub(super) fn save(mut blob: Vec<u8>) -> Result<(), PlatformError> {
        if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(failure(format!(
                "credential blob is {} bytes; the limit is {CRED_MAX_CREDENTIAL_BLOB_SIZE}",
                blob.len()
            )));
        }
        let (mut target, mut user) = (wide(TARGET), wide(USER_NAME));
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: user.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: `credential` and the buffers it points to outlive the call.
        let written = unsafe { CredWriteW(&credential, 0) } != 0;
        // SAFETY: no other call in between.
        let error = (!written).then(|| unsafe { GetLastError() });
        // Wipe the plaintext copy before releasing it.
        blob.fill(0);
        match error {
            None => Ok(()),
            Some(error) => Err(os_failure(error)),
        }
    }

    /// Deleting a missing credential is not an error.
    pub(super) fn delete() -> Result<(), PlatformError> {
        let target = wide(TARGET);
        // SAFETY: a NUL-terminated target.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
            return Ok(());
        }
        // SAFETY: no other call in between.
        match unsafe { GetLastError() } {
            ERROR_NOT_FOUND => Ok(()),
            error => Err(os_failure(error)),
        }
    }
}

/// iOS: a generic password of the app alone (no access group: the app's
/// own), readable after the first unlock since the device started, never
/// restored to another device (#473).
#[cfg(target_os = "ios")]
mod keychain {
    use ppvpn_client::PlatformError;
    use security_framework::access_control::{ProtectionMode, SecAccessControl};
    use security_framework::base::Error;
    use security_framework::passwords::{
        delete_generic_password_options, generic_password, set_generic_password_options,
        PasswordOptions,
    };

    use super::failure;

    const SERVICE: &str = "com.peakpassvpn.ppvpn";
    const ACCOUNT: &str = "credentials";
    /// errSecItemNotFound.
    const NOT_FOUND: i32 = -25300;

    fn options() -> PasswordOptions {
        PasswordOptions::new_generic_password(SERVICE, ACCOUNT)
    }

    fn keychain_failure(error: Error) -> PlatformError {
        failure(format!("keychain: {error} ({})", error.code()))
    }

    pub(super) fn load() -> Result<Option<Vec<u8>>, PlatformError> {
        match generic_password(options()) {
            Ok(blob) => Ok(Some(blob)),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(keychain_failure(error)),
        }
    }

    /// A new item each time: an update would keep the old item's
    /// accessibility, and a query with access control matches nothing.
    pub(super) fn save(blob: &[u8]) -> Result<(), PlatformError> {
        delete()?;
        let access = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
            0,
        )
        .map_err(keychain_failure)?;
        let mut options = options();
        options.set_access_control(access);
        set_generic_password_options(blob, options).map_err(keychain_failure)
    }

    /// Deleting a missing item is not an error.
    pub(super) fn delete() -> Result<(), PlatformError> {
        match delete_generic_password_options(options()) {
            Err(error) if error.code() != NOT_FOUND => Err(keychain_failure(error)),
            _ => Ok(()),
        }
    }
}

/// Android: the blob sealed by the app's Keystore key (android.rs), in a
/// file only the app reads. A sealed blob whose key is gone (the app's data
/// restored elsewhere, the key invalidated) is no sign-in: it is dropped and
/// the user signs in again.
#[cfg(target_os = "android")]
mod keystore {
    use ppvpn_client::PlatformError;

    use super::FileStore;

    pub(crate) struct Sealed {
        pub(super) sealed: FileStore,
        /// The plain file of earlier builds, moved over on the first load.
        pub(super) plain: FileStore,
    }

    impl Sealed {
        pub(super) fn load(&self) -> Result<Option<Vec<u8>>, PlatformError> {
            if let Some(sealed) = self.sealed.load()? {
                if let Some(blob) = crate::android::open(&sealed)? {
                    return Ok(Some(blob));
                }
                tracing::warn!("the saved sign-in's key is gone: dropped");
                self.sealed.delete()?;
                return Ok(None);
            }
            let Some(blob) = self.plain.load()? else {
                return Ok(None);
            };
            self.save(&blob)?;
            Ok(Some(blob))
        }

        /// The plain file goes once the sealed one is written.
        pub(super) fn save(&self, blob: &[u8]) -> Result<(), PlatformError> {
            self.sealed.save(&crate::android::seal(blob)?)?;
            self.plain.delete()
        }

        pub(super) fn delete(&self) -> Result<(), PlatformError> {
            self.sealed.delete()?;
            self.plain.delete()
        }
    }
}
