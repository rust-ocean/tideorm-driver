//! Environment settings that must not silently become their defaults.

use std::str::FromStr;

use crate::error::Error;
use crate::PgConnectOptions;

impl PgConnectOptions {
    /// Fails with what `PGPORT` or `PGSSLMODE` could not be read as: the default in its place
    /// would reach another server, or drop the certificate checks.
    pub(crate) fn check_environment(&self) -> Result<(), Error> {
        match self.port_error.as_ref().or(self.ssl_mode_error.as_ref()) {
            Some(error) => Err(Error::Configuration(error.clone().into())),
            None => Ok(()),
        }
    }
}

/// The environment variable `name`'s `value` parsed, or why it cannot be; empty counts as unset.
pub(super) fn env_setting<T: FromStr>(
    name: &str,
    value: Option<String>,
    accepted: &str,
) -> (Option<T>, Option<String>) {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return (None, None);
    };
    match value.parse() {
        Ok(parsed) => (Some(parsed), None),
        Err(_) => (
            None,
            Some(format!("invalid {name} {value:?}: expected {accepted}")),
        ),
    }
}
