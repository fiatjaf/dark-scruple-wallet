//! Whole swaps between two wallets on a simulated chain, with real proofs. The
//! relay is `nak serve`, and iroh uses its public relays.

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Once},
    time::{Duration, Instant},
};

use dark_scruple_types::{
    BlockHash, Coinbase, ShieldedAddress, Transaction, authorization,
    light::{
        self, API_VERSION, CompactAction, CompactBlock, CompactTx, Info,
        Status as ChainStatus, Tip, TreeState,
    },
    orchard::{Builder, Frontier, NoteValue},
    program,
};
use dsw_core::{
    client::Birthday,
    engine::{Engine, unix_time},
    keys::{Keys, generate_phrase},
};
use dsw_swap::{Role, Side, Status, Summary, Swaps};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use temp_dir::TempDir;

const COINS: u64 = 500_000_000;
const SOLD: u64 = 100_000_000;
const FEES: u64 = 20_000;
const SATS: u64 = 1_000_000;
/// Payments of this many sats never arrive
const NO_ROUTE: u64 = 666;

type Answer = Result<Vec<u8>, String>;

fn serve(
    port: u16,
    handle: impl Fn(&str, &[u8]) -> Answer + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = Arc::new(handle);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handle = handle.clone();
            std::thread::spawn(move || answer(stream, &*handle));
        }
    });
    url
}

fn answer(
    stream: TcpStream,
    handle: &dyn Fn(&str, &[u8]) -> Answer,
) -> Option<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.to_owned();
    let mut len = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
        let line = line.to_lowercase();
        if let Some(value) = line.strip_prefix("content-length:") {
            len = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    let (status, body) = match handle(&path, &body) {
        Ok(body) => ("200 OK", body),
        Err(err) => ("400 Bad Request", err.into_bytes()),
    };
    let mut stream = reader.into_inner();
    let len = body.len();
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n"
    )
    .ok()?;
    stream.write_all(&body).ok()
}

#[derive(Default)]
struct Chain {
    blocks: Vec<CompactBlock>,
    frontiers: Vec<Frontier>,
    mempool: Vec<Transaction>,
    spent: HashSet<String>,
    mined: Vec<Transaction>,
    revision: u64,
}

fn nullifiers(transaction: &Transaction) -> Vec<String> {
    transaction
        .orchard_bundle
        .nullifiers()
        .map(|nullifier| format!("{nullifier:?}"))
        .collect()
}

impl Chain {
    fn height(&self) -> u32 {
        self.blocks.len() as u32 - 1
    }

    fn mine(&mut self, payment: Option<(ShieldedAddress, u64)>) {
        let height = self.blocks.len() as u32;
        let mut hash = [9; 32];
        hash[..4].copy_from_slice(&height.to_le_bytes());
        let mut frontier =
            self.frontiers.last().cloned().unwrap_or(Frontier::empty());
        let mut coinbase = Vec::new();
        if let Some((address, value)) = payment {
            let mut seed = [0; 32];
            getrandom::fill(&mut seed).unwrap();
            let mut rng: rand::rngs::ChaCha20Rng =
                rand::SeedableRng::from_seed(seed);
            let mut builder = Builder::new_coinbase().unwrap();
            builder
                .add_output(address, NoteValue::from_raw(value))
                .unwrap();
            let (bundle, _) = builder.build(&mut rng).unwrap().unwrap();
            let bundle = bundle.create_proof(&mut rng).unwrap();
            let sighash = Coinbase::sighash(None, &bundle);
            let bundle =
                bundle.apply_signatures(&mut rng, sighash, &[]).unwrap();
            for cmx in bundle.extracted_note_commitments() {
                assert!(frontier.append(cmx));
            }
            coinbase = CompactAction::from_bundle(&bundle);
        }
        let transactions = std::mem::take(&mut self.mempool);
        for transaction in &transactions {
            self.spent.extend(nullifiers(transaction));
            for cmx in transaction.orchard_bundle.extracted_note_commitments() {
                assert!(frontier.append(cmx));
            }
        }
        self.blocks.push(CompactBlock {
            height,
            hash: BlockHash::from(hash),
            prev_hash: self.blocks.last().map(|block| block.hash),
            time: unix_time(),
            orchard_root: frontier.root().into(),
            deposits: Vec::new(),
            coinbase,
            transactions: transactions.iter().map(CompactTx::new).collect(),
        });
        self.mined.extend(transactions);
        self.frontiers.push(frontier);
        self.revision += 1;
    }

    fn submit(&mut self, transaction: Transaction) -> Result<(), String> {
        let is_known = |known: &Transaction| known.txid() == transaction.txid();
        if self.mempool.iter().any(is_known) {
            return Ok(());
        }
        authorization::verify_transaction(&transaction)
            .map_err(|err| err.to_string())?;
        let height = self.blocks.len() as u32;
        program::verify(
            &transaction.program,
            &transaction.payload,
            program::Context { height },
        )
        .map_err(|err| err.to_string())?;
        let taken: HashSet<_> =
            self.mempool.iter().flat_map(nullifiers).collect();
        if nullifiers(&transaction)
            .iter()
            .any(|spent| self.spent.contains(spent) || taken.contains(spent))
        {
            return Err("double spend".to_owned());
        }
        self.mempool.push(transaction);
        self.revision += 1;
        Ok(())
    }
}

fn query(path: &str, name: &str) -> Option<u64> {
    path.split(['?', '&']).find_map(|part| {
        part.strip_prefix(name)?.strip_prefix('=')?.parse().ok()
    })
}

fn serve_chain(chain: Arc<Mutex<Chain>>) -> String {
    serve(0, move |path, body| {
        let route = path.split('?').next().unwrap_or_default();
        if route == light::path::STATUS {
            let end = Instant::now() + Duration::from_secs(5);
            while query(path, "after") == Some(chain.lock().revision)
                && Instant::now() < end
            {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let mut chain = chain.lock();
        match route {
            light::path::INFO => Ok(serde_json::to_vec(&Info {
                api_version: API_VERSION,
                chain_id: "aa".to_owned(),
                network: "devnet".to_owned(),
                slot: 0,
            })
            .unwrap()),
            light::path::STATUS => Ok(serde_json::to_vec(&ChainStatus {
                revision: chain.revision,
                tip: chain.blocks.last().map(|block| Tip {
                    height: block.height,
                    hash: block.hash,
                    time: block.time,
                }),
            })
            .unwrap()),
            light::path::BLOCKS => {
                let from = query(path, "from").unwrap() as usize;
                let limit = query(path, "limit").unwrap() as usize;
                let blocks: Vec<_> =
                    chain.blocks.iter().skip(from).take(limit).collect();
                Ok(light::encode(&blocks))
            }
            light::path::MEMPOOL => {
                let transactions: Vec<_> =
                    chain.mempool.iter().map(CompactTx::new).collect();
                Ok(light::encode(&transactions))
            }
            light::path::TREE => Ok(light::encode(&None::<TreeState>)),
            light::path::SUBMIT => {
                let transaction =
                    light::decode(body).map_err(|err| err.to_string())?;
                chain.submit(transaction).map(|()| Vec::new())
            }
            _ => Err("not found".to_owned()),
        }
    })
}

struct Invoice {
    payee: String,
    payer: Option<String>,
    sats: u64,
    preimage: String,
    state: &'static str,
}

#[derive(Default)]
struct Lightning {
    wallets: HashMap<String, u64>,
    invoices: HashMap<String, Invoice>,
}

impl Lightning {
    fn call(&mut self, method: &str, params: &Value) -> Value {
        let id = params["id"].as_str().unwrap().to_owned();
        let available = *self.wallets.entry(id.clone()).or_insert(SATS);
        let hash = params["hash"].as_str().unwrap_or_default();
        match method {
            "balance" => json!({ "available": available, "pending": 0 }),
            "invoice" => {
                let mut preimage = [0; 32];
                getrandom::fill(&mut preimage).unwrap();
                let hash = const_hex::encode(Sha256::digest(preimage));
                let sats = params["sats"].as_u64().unwrap();
                let data = json!({
                    "hash": hash,
                    "msats": sats * 1000,
                    "expiresAt": unix_time() + 3600,
                });
                let invoice = Invoice {
                    payee: id,
                    payer: None,
                    sats,
                    preimage: const_hex::encode(preimage),
                    state: "waiting",
                };
                self.invoices.insert(hash, invoice);
                json!({ "invoice": encode_invoice(&data) })
            }
            "receive-state" => json!({ "state": self.invoices[hash].state }),
            "cancel" => {
                let invoice = self.invoices.get_mut(hash).unwrap();
                if invoice.state == "paid" {
                    return json!({ "error": "already paid" });
                }
                invoice.state = "cancelled";
                json!({})
            }
            "pay" => {
                let data = decode_invoice(params["invoice"].as_str().unwrap());
                let hash = data["hash"].as_str().unwrap();
                let invoice = self.invoices.get_mut(hash).unwrap();
                if invoice.state != "waiting"
                    || invoice.sats == NO_ROUTE
                    || available < invoice.sats
                {
                    return json!({ "error": "no route" });
                }
                invoice.state = "paid";
                invoice.payer = Some(id.clone());
                *self.wallets.get_mut(&id).unwrap() -= invoice.sats;
                *self.wallets.get_mut(&invoice.payee).unwrap() += invoice.sats;
                json!({})
            }
            "send-state" => {
                let invoice = &self.invoices[hash];
                if invoice.payer.as_ref() == Some(&id) {
                    json!({ "type": "paid", "preimage": invoice.preimage })
                } else {
                    json!({ "type": "unknown" })
                }
            }
            _ => unreachable!("{method}"),
        }
    }
}

const BASE64: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_invoice(data: &Value) -> String {
    let mut data = data.to_string();
    while !data.len().is_multiple_of(3) {
        data.push(' ');
    }
    let text: String = data
        .as_bytes()
        .chunks(3)
        .flat_map(|chunk| {
            let bits = chunk
                .iter()
                .fold(0, |bits, byte| bits << 8 | usize::from(*byte));
            [18, 12, 6, 0].map(|shift| BASE64[bits >> shift & 63] as char)
        })
        .collect();
    format!("lnfake{text}")
}

fn decode_invoice(invoice: &str) -> Value {
    let bytes: Vec<u8> = invoice.as_bytes()["lnfake".len()..]
        .chunks(4)
        .flat_map(|chunk| {
            let bits = chunk.iter().fold(0u32, |bits, char| {
                let value = BASE64.iter().position(|c| c == char).unwrap();
                bits << 6 | value as u32
            });
            let [_, bytes @ ..] = bits.to_be_bytes();
            bytes
        })
        .collect();
    serde_json::from_slice(&bytes).unwrap()
}

fn start_lightning() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let lightning = Mutex::new(Lightning::default());
        serve(8788, move |path, body| {
            let params = serde_json::from_slice(body).unwrap();
            let answer = lightning.lock().call(&path[1..], &params);
            Ok(answer.to_string().into_bytes())
        });
    });
}

struct Wallet {
    swaps: Swaps,
    engine: Arc<Engine>,
    _dir: TempDir,
}

impl Wallet {
    fn open(url: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let phrase = generate_phrase();
        let keys = Keys::from_phrase(&phrase).unwrap();
        let engine =
            Engine::start(dir.path(), keys, url, Birthday::Height(0), || ());
        let engine = Arc::new(engine.unwrap());
        let swaps =
            Swaps::start(engine.clone(), dir.path(), &phrase, || ()).unwrap();
        Self {
            swaps,
            engine,
            _dir: dir,
        }
    }

    fn swap(&self) -> Summary {
        self.swaps.snapshot().swaps[0].clone()
    }

    fn sats(&self) -> u64 {
        self.swaps.snapshot().lightning.unwrap().available
    }

    fn coins(&self) -> u64 {
        self.engine.snapshot().balance.total.to_grains()
    }
}

fn wait(what: &str, mut is_done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !is_done() {
        assert!(began.elapsed().as_secs() < 120, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{what}: {:.1}s", began.elapsed().as_secs_f32());
}

struct Net {
    chain: Arc<Mutex<Chain>>,
    seller: Wallet,
    buyer: Wallet,
}

impl Net {
    fn new() -> Self {
        start_lightning();
        let chain = Arc::new(Mutex::new(Chain::default()));
        let url = serve_chain(chain.clone());
        let (seller, buyer) = (Wallet::open(&url), Wallet::open(&url));
        let address = seller.engine.new_address().unwrap();
        chain.lock().mine(Some((address, COINS)));
        let net = Self {
            chain,
            seller,
            buyer,
        };
        net.mine(12);
        let balance = || net.seller.engine.snapshot().balance;
        wait("coins", || balance().spendable.to_grains() == COINS);
        net
    }

    fn mine(&self, count: u32) {
        for _ in 0..count {
            self.chain.lock().mine(None);
        }
        let height = Some(self.chain.lock().height());
        wait("synced", || {
            [&self.seller, &self.buyer]
                .iter()
                .all(|wallet| wallet.engine.snapshot().height == height)
        });
    }

    fn mine_until(&self, seller: Status, buyer: Status) {
        for _ in 0..40 {
            let statuses =
                (self.seller.swap().status, self.buyer.swap().status);
            if statuses == (seller, buyer) {
                return;
            }
            self.mine(1);
            std::thread::sleep(Duration::from_secs(2));
        }
        panic!("{:?} {:?}", self.seller.swap(), self.buyer.swap());
    }

    fn agree(&self, side: Side, sats: u64) {
        let (maker, taker) = match side {
            Side::Sell => (&self.seller, &self.buyer),
            Side::Buy => (&self.buyer, &self.seller),
        };
        wait("online", || {
            [maker, taker].iter().all(|wallet| {
                let snapshot = wallet.swaps.snapshot();
                snapshot.is_online && snapshot.lightning.is_some()
            })
        });
        maker.swaps.make_offer(side, SOLD, sats).unwrap();
        let own = maker.swaps.snapshot().own_offer.clone().unwrap();
        let find = || {
            let offers = &taker.swaps.snapshot().offers;
            offers
                .iter()
                .find(|offer| offer.pubkey == own.pubkey)
                .cloned()
        };
        wait("offer", || find().is_some());
        taker.swaps.take_offer(find().unwrap()).unwrap();
        wait("offer is gone", || {
            maker.swaps.snapshot().own_offer.is_none() && find().is_none()
        });
        let (sold, bought) = (self.seller.swap(), self.buyer.swap());
        assert_eq!((sold.role, bought.role), (Role::Seller, Role::Buyer));
        assert_eq!((sold.id, sold.timeout), (bought.id, bought.timeout));
        wait("funded", || !self.chain.lock().mempool.is_empty());
    }

    /// Of the transaction that spent the escrow
    fn program(&self) -> Vec<u8> {
        let chain = self.chain.lock();
        let [funding, spend] = &chain.mined[..] else {
            panic!("expected two transactions");
        };
        assert!(funding.program.is_empty());
        spend.program.clone()
    }

    fn check_refunded(&self) {
        wait("refunded", || self.seller.coins() == COINS - FEES);
        assert_eq!(self.buyer.coins(), 0);
        assert_eq!((self.seller.sats(), self.buyer.sats()), (SATS, SATS));
    }
}

fn swap(side: Side) {
    let net = Net::new();
    net.agree(side, 25_000);
    net.mine_until(Status::Paid, Status::Done);
    wait("sats", || {
        (net.seller.sats(), net.buyer.sats()) == (SATS + 25_000, SATS - 25_000)
    });
    assert_eq!(net.seller.coins(), COINS - SOLD - FEES);
    assert_eq!(net.buyer.coins(), SOLD);
    let program = net.program();
    assert_eq!((&program[..3], &program[35..]), (&[2, 1, 32][..], &[3][..]));
}

#[test]
#[ignore = "needs `nak serve`, and the internet"]
fn seller_makes_the_offer() {
    swap(Side::Sell);
}

#[test]
#[ignore = "needs `nak serve`, and the internet"]
fn buyer_makes_the_offer() {
    swap(Side::Buy);
}

#[test]
#[ignore = "needs `nak serve`, and the internet"]
fn buyer_releases_the_escrow() {
    let net = Net::new();
    net.agree(Side::Sell, 25_000);
    net.mine(1);
    wait("seen", || net.seller.swap().status == Status::Funded);
    net.seller.swaps.cancel(&net.seller.swap().id).unwrap();
    net.mine_until(Status::Refunded, Status::Released);
    net.check_refunded();
    assert!(net.program().is_empty());
}

#[test]
#[ignore = "needs `nak serve`, and the internet"]
fn seller_takes_a_refund() {
    let net = Net::new();
    net.agree(Side::Sell, NO_ROUTE);
    net.mine(5);
    wait("payment failed", || {
        net.buyer.swap().status == Status::Failed
    });
    let timeout = net.seller.swap().timeout;
    let height = net.chain.lock().height();
    net.mine(timeout - 2 - height);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(net.seller.swap().status, Status::Funded);
    net.mine_until(Status::Refunded, Status::Failed);
    net.check_refunded();
    let height = timeout.to_le_bytes();
    assert_eq!(net.program(), [&[1, 4][..], &height, &[4]].concat());
}
