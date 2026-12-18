//! The process environment, behind a type so tests can supply their own
//! values without mutating process-wide state.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};

use crate::error::{CliError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Macos,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }
}

#[derive(Debug, Clone)]
pub struct Env {
    pub os: Os,
    vars: HashMap<OsString, OsString>,
}

impl Env {
    pub fn from_process() -> Env {
        Env {
            os: Os::current(),
            // Unix permits arbitrary bytes in both names and values. Only
            // decode the variables a particular command actually uses.
            vars: std::env::vars_os().collect(),
        }
    }

    /// An environment with exactly these variables (tests, embedding).
    pub fn with_vars(os: Os, vars: &[(&str, &str)]) -> Env {
        Env {
            os,
            vars: vars
                .iter()
                .map(|&(k, v)| (OsString::from(k), OsString::from(v)))
                .collect(),
        }
    }

    /// Best-effort text, for optional hints such as the user's locale.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.var_os(name)?.to_str()
    }

    pub(crate) fn var_os(&self, name: &str) -> Option<&OsStr> {
        self.vars
            .get(OsStr::new(name))
            .map(OsString::as_os_str)
            .filter(|v| !v.is_empty())
    }

    /// A supplied override that cannot be decoded must not silently choose
    /// a different settings directory, profile or backend.
    pub(crate) fn checked_var(&self, name: &str) -> Result<Option<&str>> {
        self.var_os(name)
            .map(|v| {
                v.to_str().ok_or_else(|| {
                    CliError::environment(
                        "ENVIRONMENT_INVALID",
                        format!("{name} must be valid UTF-8"),
                    )
                })
            })
            .transpose()
    }
}
