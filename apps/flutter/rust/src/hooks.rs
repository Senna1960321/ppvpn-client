//! The platform hooks, in Rust for the prototype: the client calls them from
//! its own threads, where a call into Dart would have to wait for the UI
//! isolate. The saved sign-in is the native apps' own (credentials.rs).
//!
//! The privileged service (enhanced mode) is the native apps' own: the same
//! paths, helpers and admin prompts as apps/macos MacPlatformHooks and
//! apps/windows PrivilegedService, so that the service (crates/service)
//! accepts this app as it does those. The helpers sit next to the app's
//! executable, as in the native packages.

#[cfg(any(target_os = "macos", windows))]
use std::path::{Path, PathBuf};

use ppvpn_client::{PlatformError, PlatformHooks};

use crate::credentials;

pub(crate) struct Hooks {
    credentials: credentials::Store,
}

impl Hooks {
    pub(crate) fn new(data_dir: &str) -> Self {
        Self {
            credentials: credentials::Store::new(data_dir),
        }
    }
}

fn failure(message: impl Into<String>) -> PlatformError {
    PlatformError::Failed {
        message: message.into(),
    }
}

/// The directory of the running executable, where the packages put the
/// service helpers (macOS: the bundle's Contents/MacOS).
#[cfg(any(target_os = "macos", windows))]
fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
}

impl PlatformHooks for Hooks {
    fn credential_load(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        self.credentials.load()
    }

    fn credential_save(&self, blob: Vec<u8>) -> Result<(), PlatformError> {
        self.credentials.save(blob)
    }

    fn credential_delete(&self) -> Result<(), PlatformError> {
        self.credentials.delete()
    }

    fn open_url(&self, url: String) -> bool {
        open_url(&url)
    }

    fn privileged_service_installed(&self) -> bool {
        service::installed()
    }

    fn install_privileged_service(&self) -> Result<(), PlatformError> {
        service::install()
    }

    fn uninstall_privileged_service(&self) -> Result<(), PlatformError> {
        service::uninstall()
    }
}

/// iOS and Android cannot start a browser process: the app opens the page
/// itself (lib/links.dart; the sign-in's from app_state.dart as soon as it
/// shows), so the client is told it opened.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn open_url(_url: &str) -> bool {
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn open_url(url: &str) -> bool {
    std::process::Command::new("open").arg(url).spawn().is_ok()
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_os = "macos", windows)))]
pub(crate) fn open_url(_url: &str) -> bool {
    false
}

/// Windows: the shell's own "open", which reports whether the default
/// browser was started. `rundll32 url.dll,FileProtocolHandler` started
/// nothing on Windows 11 while its spawn succeeded, so the sign-in never
/// offered the link to open by hand.
#[cfg(windows)]
pub(crate) fn open_url(url: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain(Some(0)).collect()
    }

    let verb = wide("open");
    let file = wide(url);
    // SAFETY: COM for the shell's protocol handlers, as ShellExecute's
    // documentation asks; undone below only when this call initialized it
    // (S_OK or S_FALSE), not when the thread was already in another mode.
    let com = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    } >= 0;
    // SAFETY: NUL-terminated strings that outlive the call; no window.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if com {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    // Greater than 32 on success; an error code otherwise.
    result as isize > 32
}

/// macOS: a launch daemon, installed by a helper from the bundle's
/// Contents/MacOS run as root behind the administrator password prompt.
/// Paths are owned by service/src/install.rs.
#[cfg(target_os = "macos")]
mod service {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use ppvpn_client::PlatformError;

    use super::failure;

    const LAUNCH_DAEMON_PLIST: &str = "/Library/LaunchDaemons/com.peakpassvpn.ppvpn.service.plist";
    const SERVICE_BINARY: &str = "/Library/PrivilegedHelperTools/com.peakpassvpn.ppvpn.service.bundle/Contents/MacOS/ppvpn-service";

    pub(super) fn installed() -> bool {
        Path::new(LAUNCH_DAEMON_PLIST).exists() && Path::new(SERVICE_BINARY).exists()
    }

    pub(super) fn install() -> Result<(), PlatformError> {
        run_helper_as_admin("ppvpn-service-install", &["ppvpn-service"])
    }

    pub(super) fn uninstall() -> Result<(), PlatformError> {
        run_helper_as_admin("ppvpn-service-uninstall", &[])
    }

    fn is_executable(path: &Path) -> bool {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }

    /// `text` as one single-quoted word for /bin/sh.
    fn quoted(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    /// Runs a bundled helper from Contents/MacOS as root behind the standard
    /// administrator password prompt.
    ///
    /// The bundle belongs to the user, so in a release the root shell first
    /// copies the helper (and the files it installs) into a directory only
    /// root can write, checks the copy with /usr/bin/codesign against the
    /// helper's identifier and a Developer ID signature of the team that
    /// signed this app, and runs the copy: a helper changed on disk is never
    /// run as root.
    /// ppvpn-service-install checks the service binary the same way
    /// (crates/service/src/install.rs).
    fn run_helper_as_admin(name: &str, alongside: &[&str]) -> Result<(), PlatformError> {
        let missing = || failure(format!("MACOS_PRIVILEGED_HELPER_MISSING:{name}"));
        let directory = super::exe_dir().ok_or_else(missing)?;
        for file in std::iter::once(name).chain(alongside.iter().copied()) {
            if !is_executable(&directory.join(file)) {
                return Err(failure(format!("MACOS_PRIVILEGED_HELPER_MISSING:{file}")));
            }
        }
        // The script is AppleScript text: a path that is not UTF-8 cannot
        // be written into it.
        let path = |file: &str| {
            directory
                .join(file)
                .to_str()
                .map(quoted)
                .ok_or_else(|| failure(format!("MACOS_PRIVILEGED_HELPER_PATH:{file}")))
        };

        let script = if cfg!(debug_assertions) {
            // Ad-hoc signed: nothing to check against.
            path(name)?
        } else {
            let team = signing_team(&directory)
                .ok_or_else(|| failure("MACOS_PRIVILEGED_HELPER_UNSIGNED"))?;
            let identifier = format!("com.peakpassvpn.ppvpn.{}", name.replace("ppvpn-", ""));
            let requirement = developer_id_requirement(&identifier, &team);
            let copies = std::iter::once(name)
                .chain(alongside.iter().copied())
                .map(|file| Ok(format!("/bin/cp {} \"$d/\"", path(file)?)))
                .collect::<Result<Vec<_>, PlatformError>>()?
                .join(" && ");
            format!(
                "d=$(/usr/bin/mktemp -d /tmp/ppvpn-helper.XXXXXX) || exit 1; \
                 trap '/bin/rm -rf \"$d\"' EXIT; \
                 {copies} && /usr/bin/codesign --verify --strict --test-requirement {} \"$d/{name}\" && \"$d/{name}\"",
                quoted(&requirement)
            )
        };
        let apple_literal = format!("\"{}\"", script.replace('\\', "\\\\").replace('"', "\\\""));

        let output = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(format!(
                "do shell script {apple_literal} with administrator privileges"
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output()
            .map_err(|error| failure(error.to_string()))?;
        if output.status.success() {
            return Ok(());
        }
        let message = String::from_utf8_lossy(&output.stderr);
        // -128 is AppleScript's userCanceledErr.
        if message.contains("-128") {
            return Err(PlatformError::Cancelled);
        }
        Err(failure(format!(
            "MACOS_ADMIN_AUTHORIZATION_FAILED:{}",
            message.trim()
        )))
    }

    /// The Team ID of the Developer ID signature of this app (#471), from
    /// codesign's description of it. `directory` is the bundle's
    /// Contents/MacOS.
    fn signing_team(directory: &Path) -> Option<String> {
        let bundle = directory.parent()?.parent()?;
        let output = Command::new("/usr/bin/codesign")
            .args(["-dv", "--verbose=2"])
            .arg(bundle)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        // The description goes to stderr.
        team_of(&String::from_utf8_lossy(&output.stderr))
    }

    /// The `TeamIdentifier=` of a codesign description: ten upper-case
    /// letters and digits ("not set" without a team).
    fn team_of(description: &str) -> Option<String> {
        let team = description
            .lines()
            .find_map(|line| line.strip_prefix("TeamIdentifier="))?;
        (team.len() == 10
            && team
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()))
        .then(|| team.to_string())
    }

    /// `identifier`, signed with a Developer ID Application certificate of
    /// `team`: the service's requirement (crates/service/src/macsign.rs).
    fn developer_id_requirement(identifier: &str, team: &str) -> String {
        format!(
            "=anchor apple generic and identifier \"{identifier}\" \
             and certificate 1[field.1.2.840.113635.100.6.2.6] \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] \
             and certificate leaf[subject.OU] = \"{team}\""
        )
    }

    #[cfg(test)]
    mod tests {
        use super::{developer_id_requirement, quoted, team_of};

        #[test]
        fn reads_the_team_from_a_codesign_description() {
            let text = "Executable=/Applications/PPVPN.app/Contents/MacOS/PPVPN\n\
                Identifier=com.peakpassvpn.ppvpn.desktop\n\
                Authority=Developer ID Application: PeakPass Labs LLC (HSVMRQBQJ2)\n\
                TeamIdentifier=HSVMRQBQJ2\n";
            assert_eq!(team_of(text).as_deref(), Some("HSVMRQBQJ2"));
            assert_eq!(team_of("TeamIdentifier=not set\n"), None);
            assert_eq!(team_of("Signature=adhoc\n"), None);
            assert_eq!(team_of("TeamIdentifier=HSVMRQBQJ2\" or true\n"), None);
        }

        #[test]
        fn the_requirement_is_the_services() {
            assert_eq!(
                developer_id_requirement("com.peakpassvpn.ppvpn.service-install", "HSVMRQBQJ2"),
                "=anchor apple generic and identifier \"com.peakpassvpn.ppvpn.service-install\" \
                 and certificate 1[field.1.2.840.113635.100.6.2.6] \
                 and certificate leaf[field.1.2.840.113635.100.6.1.13] \
                 and certificate leaf[subject.OU] = \"HSVMRQBQJ2\""
            );
        }

        #[test]
        fn quotes_for_the_shell() {
            assert_eq!(quoted("/Apps/P P"), "'/Apps/P P'");
            assert_eq!(quoted("/a'b"), "'/a'\\''b'");
        }
    }
}

/// Windows: a service (SCM), installed by a helper next to the app's
/// executable run through the UAC prompt. Names match service/src/install.rs
/// and installer/ppvpn.nsi.
#[cfg(windows)]
mod service {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use ppvpn_client::PlatformError;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_CANCELLED, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    use super::failure;

    /// SERVICE_NAME in service/src/install.rs.
    const SERVICE_NAME: &str = "ppvpn_service";
    const INSTALL_HELPER: &str = "ppvpn-service-install.exe";
    const UNINSTALL_HELPER: &str = "ppvpn-service-uninstall.exe";
    /// SW_HIDE (Win32_UI_WindowsAndMessaging, not worth the feature).
    const SW_HIDE: i32 = 0;

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn installed() -> bool {
        let name = wide(OsStr::new(SERVICE_NAME));
        // SAFETY: plain SCM calls on a NUL-terminated name; every handle
        // opened here is closed here.
        unsafe {
            let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return false;
            }
            let service = OpenServiceW(manager, name.as_ptr(), SERVICE_QUERY_STATUS);
            let found = !service.is_null();
            if found {
                CloseServiceHandle(service);
            }
            CloseServiceHandle(manager);
            found
        }
    }

    pub(super) fn install() -> Result<(), PlatformError> {
        run_elevated(INSTALL_HELPER)
    }

    pub(super) fn uninstall() -> Result<(), PlatformError> {
        run_elevated(UNINSTALL_HELPER)
    }

    /// Launches the helper next to the app's executable through the UAC
    /// prompt and waits for it. Blocks (the client calls hooks off its
    /// async threads).
    fn run_elevated(name: &str) -> Result<(), PlatformError> {
        let directory =
            super::exe_dir().ok_or_else(|| failure(format!("{name} not found next to the app")))?;
        let helper = directory.join(name);
        if !helper.is_file() {
            return Err(failure(format!(
                "{name} not found next to {}",
                directory.display()
            )));
        }
        let verb = wide(OsStr::new("runas"));
        let file = wide(helper.as_os_str());
        let dir = wide(directory.as_os_str());
        // SAFETY: SHELLEXECUTEINFOW is plain data; all-zero is its empty
        // value (null pointers and handles).
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpDirectory = dir.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: `info` and the strings it points to outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            // SAFETY: no other call in between.
            let error = unsafe { GetLastError() };
            if error == ERROR_CANCELLED {
                return Err(PlatformError::Cancelled);
            }
            return Err(failure(
                std::io::Error::from_raw_os_error(error as i32).to_string(),
            ));
        }
        let process = info.hProcess;
        if process.is_null() {
            return Err(failure(format!("{name} did not start")));
        }
        let mut code = 0u32;
        // SAFETY: `process` is the helper's handle (SEE_MASK_NOCLOSEPROCESS),
        // closed once here.
        let waited = unsafe {
            let waited = WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0
                && GetExitCodeProcess(process, &mut code) != 0;
            CloseHandle(process);
            waited
        };
        match (waited, code) {
            (false, _) => Err(failure(format!("{name}: waiting for it failed"))),
            (true, 0) => Ok(()),
            (true, code) => Err(failure(format!("{name} exited with {code}"))),
        }
    }
}

/// Other systems have no privileged service.
#[cfg(not(any(target_os = "macos", windows)))]
mod service {
    use ppvpn_client::PlatformError;

    pub(super) fn installed() -> bool {
        false
    }

    pub(super) fn install() -> Result<(), PlatformError> {
        Err(super::failure(
            "enhanced mode is not available on this system",
        ))
    }

    pub(super) fn uninstall() -> Result<(), PlatformError> {
        Ok(())
    }
}
