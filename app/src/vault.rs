//! Keeps the recovery phrase. In the system's credential store, or, if there is
//! none and the user agrees, in a file that is not encrypted.

use std::{io::Write as _, path::Path};

use anyhow::Context as _;
use rune::credentials::Credentials;
use zeroize::Zeroizing;

const SERVICE: &str = "cash.scruple.dark.wallet";
const ACCOUNT: &str = "recovery phrase";
const FILE: &str = "recovery-phrase";

pub type Phrase = Zeroizing<String>;

fn parse(bytes: &[u8]) -> anyhow::Result<Phrase> {
    let phrase = str::from_utf8(bytes).context("invalid recovery phrase")?;
    Ok(Zeroizing::new(phrase.trim().to_owned()))
}

/// `None` if there is no wallet yet
pub fn load(dir: &Path) -> anyhow::Result<Option<Phrase>> {
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => return parse(&Zeroizing::new(bytes)).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        Err(err) => return Err(err).context("failed to read the phrase"),
    }
    match Credentials::system().read(SERVICE) {
        Ok(Some(credential)) => parse(credential.secret()).map(Some),
        Ok(None) => Ok(None),
        // Without a store, nothing can have been stored there. If there is a
        // wallet, though, then do not pretend that there is none.
        Err(_) if !dir.join("wallet").exists() => Ok(None),
        Err(err) => Err(err).context("failed to read the recovery phrase"),
    }
}

pub fn save(phrase: &Phrase) -> anyhow::Result<()> {
    let store = Credentials::system();
    store
        .write(SERVICE, ACCOUNT, phrase.as_bytes())
        .context("failed to store the recovery phrase")?;
    // Losing it silently would be worse than failing now
    let stored = store
        .read(SERVICE)
        .ok()
        .flatten()
        .is_some_and(|stored| stored.secret() == phrase.as_bytes());
    anyhow::ensure!(stored, "the credential store lost the recovery phrase");
    Ok(())
}

/// Only the user account can read the file, but it is not encrypted
pub fn save_in_file(dir: &Path, phrase: &Phrase) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    file.write_all(phrase.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

pub fn delete(dir: &Path) -> anyhow::Result<()> {
    let path = dir.join(FILE);
    if path.exists() {
        return std::fs::remove_file(path)
            .context("failed to delete the recovery phrase");
    }
    Credentials::system()
        .delete(SERVICE)
        .context("failed to delete the recovery phrase")?;
    Ok(())
}
