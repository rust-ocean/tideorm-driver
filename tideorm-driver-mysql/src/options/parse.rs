use std::str::FromStr;

use driver_core::connection::url_login;
use driver_core::Url;

use crate::error::Error;

use super::MySqlConnectOptions;

impl MySqlConnectOptions {
    pub(crate) fn parse_from_url(url: &Url) -> Result<Self, Error> {
        let mut options = Self::new();

        if let Some(host) = url.host_str() {
            // `url` keeps an IPv6 host's brackets, which neither the resolver
            // nor a TLS server name accepts.
            options = options.host(host.trim_matches(['[', ']']));
        }

        if let Some(port) = url.port() {
            options = options.port(port);
        }

        let [username, password, database] = url_login(url)?;
        if let Some(username) = username {
            options = options.username(&username);
        }
        if let Some(password) = password {
            options = options.password(&password);
        }
        if let Some(database) = database {
            options = options.database(&database);
        }

        for (key, value) in url.query_pairs().into_iter() {
            // `_` and `-` spell the same parameter
            match &*key.to_ascii_lowercase().replace('_', "-") {
                "sslmode" | "ssl-mode" => {
                    options = options.ssl_mode(value.parse().map_err(Error::config)?);
                }

                "sslca" | "ssl-ca" => {
                    options = options.ssl_ca(&*value);
                }

                "charset" => {
                    options = options.charset(&value);
                }

                "collation" => {
                    options = options.collation(&value);
                }

                "sslcert" | "ssl-cert" => options = options.ssl_client_cert(&*value),

                "sslkey" | "ssl-key" => options = options.ssl_client_key(&*value),

                "statement-cache-capacity" => {
                    options =
                        options.statement_cache_capacity(value.parse().map_err(Error::config)?);
                }

                "socket" => {
                    options = options.socket(&*value);
                }

                "timezone" | "time-zone" => {
                    options = options.timezone(Some(value.to_string()));
                }

                // ignoring a misspelt one would leave verification off
                name if name.starts_with("ssl") || name.starts_with("tls") => {
                    return Err(Error::Configuration(
                        format!("unknown MySQL URL parameter `{key}`").into(),
                    ));
                }

                _ => tracing::warn!(parameter = %key, "ignoring an unknown MySQL URL parameter"),
            }
        }

        Ok(options)
    }
}

impl FromStr for MySqlConnectOptions {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let url: Url = s.parse().map_err(Error::config)?;
        Self::parse_from_url(&url)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/options_parse_tests.rs"]
mod tests;
