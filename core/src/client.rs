//! Talks to a dark scruple node that was started with `--wallet-server`. Every
//! function blocks.

use std::{io::Read as _, time::Duration};

use dark_scruple_types::{
    Transaction,
    light::{
        self, API_VERSION, CompactBlock, CompactTx, Info, Status, TreeState,
        path,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("Cannot reach the server: {0}")]
    Network(String),
    /// The server understood the request, and refused it
    #[error("{0}")]
    Rejected(String),
    #[error("The server sent an invalid response")]
    Invalid,
    #[error("The server is not compatible with this version of the wallet")]
    Version,
}

/// Where to start scanning
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Birthday {
    Height(u32),
    /// Unix time
    Time(u64),
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    url: String,
}

const MAX_RESPONSE: u64 = 256 * 1024 * 1024;

impl Client {
    pub fn new(url: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            // Longer than the server waits for changes
            .timeout_read(Duration::from_secs(45))
            .timeout_write(Duration::from_secs(20))
            // Do not tell the server more than needed
            .user_agent("dark-scruple-wallet")
            .build();
        Self {
            agent,
            url: url.trim_end_matches('/').to_owned(),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn finish(
        result: Result<ureq::Response, ureq::Error>,
    ) -> Result<Vec<u8>, Error> {
        let response = match result {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                let mut message = String::new();
                let _read = response
                    .into_reader()
                    .take(1000)
                    .read_to_string(&mut message);
                // A proxy whose server is down says 502 or so
                return Err(if (400..500).contains(&status) {
                    Error::Rejected(message)
                } else {
                    Error::Network(format!("status {status}"))
                });
            }
            Err(ureq::Error::Transport(err)) => {
                return Err(Error::Network(err.kind().to_string()));
            }
        };
        let mut body = Vec::new();
        response
            .into_reader()
            .take(MAX_RESPONSE)
            .read_to_end(&mut body)
            .map_err(|err| Error::Network(err.to_string()))?;
        Ok(body)
    }

    fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        Self::finish(self.agent.get(&format!("{}{path}", self.url)).call())
    }

    fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        Self::finish(
            self.agent
                .post(&format!("{}{path}", self.url))
                .send_bytes(body),
        )
    }

    fn json<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        serde_json::from_slice(&self.get(path)?).map_err(|_| Error::Invalid)
    }

    fn binary<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        light::decode(&self.get(path)?).map_err(|_| Error::Invalid)
    }

    pub fn info(&self) -> Result<Info, Error> {
        let info: Info = self.json(path::INFO)?;
        if info.api_version != API_VERSION {
            return Err(Error::Version);
        }
        Ok(info)
    }

    /// Waits for a revision other than `after`, but not forever
    pub fn status(&self, after: Option<u64>) -> Result<Status, Error> {
        match after {
            Some(after) => {
                self.json(&format!("{}?after={after}", path::STATUS))
            }
            None => self.json(path::STATUS),
        }
    }

    pub fn blocks(
        &self,
        from: u32,
        limit: u32,
    ) -> Result<Vec<CompactBlock>, Error> {
        self.binary(&format!("{}?from={from}&limit={limit}", path::BLOCKS))
    }

    pub fn mempool(&self) -> Result<Vec<CompactTx>, Error> {
        self.binary(path::MEMPOOL)
    }

    /// `None` if a wallet that old has to start with the first block
    pub fn tree(&self, birthday: Birthday) -> Result<Option<TreeState>, Error> {
        let query = match birthday {
            Birthday::Height(height) => format!("height={height}"),
            Birthday::Time(time) => format!("time={time}"),
        };
        self.binary(&format!("{}?{query}", path::TREE))
    }

    pub fn submit(&self, transaction: &Transaction) -> Result<(), Error> {
        self.post(path::SUBMIT, &light::encode(transaction))?;
        Ok(())
    }
}
