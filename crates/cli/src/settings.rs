//! Per-device user choices. Core does not persist them: the CLI passes the
//! routing mode, the selected node and the ingress pins with every apply
//! (`docs/host-integration.md`, section 4.1).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{CliError, Result};
use crate::paths::{ensure_private_dir, stage_private_file};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    /// The profile's rules, then its final action.
    #[default]
    Rules,
    /// Only the profile's baseline rules; everything else via the selected node.
    Global,
}

impl RoutingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RoutingMode::Rules => "rules",
            RoutingMode::Global => "global",
        }
    }

    pub fn parse(value: &str) -> Option<RoutingMode> {
        match value {
            "rules" => Some(RoutingMode::Rules),
            "global" => Some(RoutingMode::Global),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Unknown values fall back to rules rather than blocking start.
    #[serde(default, deserialize_with = "lenient_mode")]
    pub routing_mode: RoutingMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_node_id: Option<String>,
    /// Node ID to pinned endpoint key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ingress_pins: BTreeMap<String, String>,
}

fn lenient_mode<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<RoutingMode, D::Error> {
    let value = Option::<String>::deserialize(d)?;
    Ok(value
        .as_deref()
        .and_then(RoutingMode::parse)
        .unwrap_or_default())
}

const MAX_SIZE: u64 = 64 << 10;

pub(crate) struct SettingsLock(fs::File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        // A concurrent fork can inherit the descriptor until exec. Closing
        // our copy alone would keep the flock held until the last close.
        let _ = self.0.unlock();
    }
}

impl Settings {
    /// Serializes a live change and its saved choices across CLI processes.
    /// The lock file stays in place while settings.json is atomically replaced.
    pub(crate) fn lock(dir: &Path) -> Result<SettingsLock> {
        use std::os::unix::fs::OpenOptionsExt;
        let acquire = || -> io::Result<fs::File> {
            ensure_private_dir(dir, true)?;
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dir.join("settings.lock"))?;
            file.lock()?;
            Ok(file)
        };
        acquire().map(SettingsLock).map_err(|err| {
            CliError::environment(
                "SETTINGS_UNAVAILABLE",
                format!("could not lock settings: {err}"),
            )
        })
    }

    /// Reads the settings file; a missing file means defaults.
    pub fn load(path: &Path) -> Result<Settings> {
        let unreadable = |detail: String| {
            CliError::environment(
                "SETTINGS_UNAVAILABLE",
                format!("could not read the settings file: {detail}"),
            )
        };
        match fs::metadata(path) {
            Ok(meta) if meta.len() > MAX_SIZE => return Err(unreadable("too large".into())),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(err) => return Err(unreadable(err.to_string())),
        }
        let data = fs::read(path).map_err(|e| unreadable(e.to_string()))?;
        serde_json::from_slice(&data).map_err(|e| unreadable(e.to_string()))
    }

    /// The automatic replacement of a missing node may have a longer ID.
    /// An absent selection asks core to use the same profile default, so
    /// persisting that ID must never crowd out explicit choices.
    pub(crate) fn reset_selection(&mut self, default: Option<&str>) {
        self.selected_node_id = default.map(str::to_owned);
        if serde_json::to_vec(self).is_ok_and(|data| data.len() as u64 > MAX_SIZE) {
            self.selected_node_id = None;
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.save_after(path, || Ok(()))
    }

    /// Stage the exact bytes before changing the daemon. Only replace the
    /// saved choices if the live change succeeds.
    pub(crate) fn save_after<T>(
        &self,
        path: &Path,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let unwritable = |err: io::Error| {
            CliError::environment(
                "SETTINGS_UNAVAILABLE",
                format!("could not save the settings file: {err}"),
            )
        };
        let dir = path
            .parent()
            .ok_or_else(|| unwritable(io::Error::other("no parent directory")))?;
        ensure_private_dir(dir, true).map_err(unwritable)?;
        let mut data =
            serde_json::to_vec_pretty(self).map_err(|e| unwritable(io::Error::other(e)))?;
        // Include the newline in the reader's limit. Prefer compact JSON
        // before rejecting an edit that would make the next load fail.
        data.push(b'\n');
        if data.len() as u64 > MAX_SIZE {
            data = serde_json::to_vec(self).map_err(|e| unwritable(io::Error::other(e)))?;
            if data.len() as u64 > MAX_SIZE {
                return Err(unwritable(io::Error::other("too large (64 KiB limit)")));
            }
            if (data.len() as u64) < MAX_SIZE {
                data.push(b'\n');
            }
        }
        let pending = stage_private_file(path, &data).map_err(unwritable)?;
        let result = apply()?;
        pending.commit().map_err(unwritable)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releasing_settings_does_not_wait_for_an_inherited_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let lock = Settings::lock(&config).unwrap();
        // Share the open file description without racing a real fork.
        let _inherited = lock.0.try_clone().unwrap();
        let other = fs::File::options()
            .read(true)
            .write(true)
            .open(config.join("settings.lock"))
            .unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(lock);
        other.try_lock().expect("another command can edit settings");
    }

    #[test]
    fn missing_file_means_rules_and_no_choices() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(&dir.path().join("missing/settings.json")).unwrap();
        assert_eq!(settings, Settings::default());
        assert_eq!(settings.routing_mode, RoutingMode::Rules);
    }

    #[test]
    fn round_trip_keeps_mode_selection_and_pins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ppvpn-cli/settings.json");
        let mut settings = Settings {
            routing_mode: RoutingMode::Global,
            selected_node_id: Some("hk-1".into()),
            ..Settings::default()
        };
        settings.ingress_pins.insert("hk-1".into(), "9002".into());
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), settings);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"routing_mode\": \"global\""), "{text}");
    }

    #[test]
    fn unknown_values_and_fields_are_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, br#"{"routing_mode":"direct","future":1}"#).unwrap();
        assert_eq!(
            Settings::load(&path).unwrap().routing_mode,
            RoutingMode::Rules
        );
    }

    #[test]
    fn oversized_edits_preserve_the_last_readable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings {
            selected_node_id: Some(String::new()),
            ..Settings::default()
        };
        let space = MAX_SIZE as usize - serde_json::to_vec(&settings).unwrap().len();
        settings.selected_node_id = Some("a".repeat(space));
        settings.save(&path).unwrap();
        let previous = fs::read(&path).unwrap();
        assert_eq!(previous.len() as u64, MAX_SIZE);
        assert_eq!(Settings::load(&path).unwrap(), settings);

        let mut larger = settings.clone();
        larger.routing_mode = RoutingMode::Global;
        let error = larger.save(&path).unwrap_err();
        assert_eq!(error.code, "SETTINGS_UNAVAILABLE");
        assert_eq!(error.exit_code(), 8);
        assert_eq!(fs::read(&path).unwrap(), previous);
        assert_eq!(Settings::load(&path).unwrap(), settings);
    }

    #[test]
    fn a_rejected_live_edit_discards_only_the_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let old = Settings::default();
        old.save(&path).unwrap();

        let mut next = old.clone();
        next.routing_mode = RoutingMode::Global;
        let error = next
            .save_after(&path, || {
                assert_eq!(Settings::load(&path).unwrap(), old);
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
                Err::<(), _>(CliError::argument("rejected edit"))
            })
            .unwrap_err();
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert_eq!(Settings::load(&path).unwrap(), old);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn corrupt_files_are_an_environment_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(Settings::load(&path).unwrap_err().exit_code(), 8);
    }
}
