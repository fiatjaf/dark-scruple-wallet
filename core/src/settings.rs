//! What the user chose. Holds no secrets.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::client::Birthday;

/// Servers can be built in with the environment variable `DSW_DEFAULT_SERVER`
pub const DEFAULT_SERVER: &str = match option_env!("DSW_DEFAULT_SERVER") {
    Some(server) => server,
    None => "http://127.0.0.1:4180",
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub server: String,
    pub hide_balances: bool,
    /// Whether the user confirmed that the recovery phrase is written down
    pub backed_up: bool,
    /// Nothing was received before that. `None` if it is not known.
    pub birthday: Option<Birthday>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.to_owned(),
            hide_balances: false,
            backed_up: false,
            birthday: None,
        }
    }
}

impl Settings {
    fn path(dir: &Path) -> PathBuf {
        dir.join("settings.json")
    }

    /// Defaults if there is no file
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        match std::fs::read(Self::path(dir)) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("invalid settings.json")
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::default())
            }
            Err(err) => Err(err).context("failed to read settings.json"),
        }
    }

    /// Replaces the file at once, so that a crash cannot leave half of it
    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir)?;
        let temporary = dir.join("settings.json.new");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, Self::path(dir))?;
        Ok(())
    }
}

/// Accepts `example.com`, which means https
pub fn normalize_server(url: &str) -> anyhow::Result<String> {
    let url = url.trim();
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .context("The server must start with https:// or http://")?;
    anyhow::ensure!(
        !host.starts_with(['/', ':'])
            && !host.is_empty()
            && !host.contains(char::is_whitespace),
        "Enter the address of a server"
    );
    Ok(url.trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers() {
        for (input, expected) in [
            ("example.com/", "https://example.com"),
            (" http://10.0.0.1:4180 ", "http://10.0.0.1:4180"),
        ] {
            assert_eq!(normalize_server(input).unwrap(), expected);
        }
        for bad in ["", "ftp://example.com", "https://", "a b"] {
            assert!(normalize_server(bad).is_err(), "{bad}");
        }
    }
}
