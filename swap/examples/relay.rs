//! A nostr relay in memory, for tests: `relay <port>`

use nostr_sdk::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::args().nth(1).unwrap_or("10547".to_owned());
    let relay = LocalRelay::builder().port(port.parse()?).build();
    relay.run().await?;
    println!("{}", relay.url().await);
    std::future::pending().await
}
