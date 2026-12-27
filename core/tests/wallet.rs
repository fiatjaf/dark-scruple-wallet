//! Runs wallets on a simulated chain, with real proofs.

use dark_scruple_types::{
    Amount, BlockHash, Coinbase, CreditedDeposit, Deposit, MainBlockHash,
    ShieldedAddress, Transaction, authorization,
    light::{self, CompactAction, CompactBlock, CompactTx, TreeState},
    orchard::{
        Builder, BundleFlags, Frontier, FullViewingKey, NoteValue, Scope,
        SpendAuthorizingKey, SpendingKey,
    },
};
use dsw_core::{
    keys::{Keys, generate_phrase},
    wallet::{
        ANCHOR_DEPTH, Error, EscrowChange, Finished, Order, SWAP_FEE, Source,
        Wallet,
    },
};
use temp_dir::TempDir;

const CHAIN: &str = "aa";

fn grains(grains: u64) -> Amount {
    Amount::from_grains(grains)
}

/// New coins, each amount in a bundle of its own
fn coins(address: ShieldedAddress, values: &[u64]) -> Vec<CompactAction> {
    let mut rng = rand::rng();
    values
        .iter()
        .flat_map(|value| {
            let mut builder = Builder::new_coinbase().unwrap();
            builder
                .add_output(address, NoteValue::from_raw(*value))
                .unwrap();
            let (bundle, _) = builder.build(&mut rng).unwrap().unwrap();
            let bundle = bundle.create_proof(&mut rng).unwrap();
            let sighash = Coinbase::sighash(None, &bundle);
            let bundle =
                bundle.apply_signatures(&mut rng, sighash, &[]).unwrap();
            CompactAction::from_bundle(&bundle)
        })
        .collect()
}

#[derive(Clone, Default)]
struct Chain {
    blocks: Vec<CompactBlock>,
    frontiers: Vec<Frontier>,
    /// Makes blocks of different forks different
    fork: u8,
}

impl Chain {
    fn mine(
        &mut self,
        coinbase: Vec<CompactAction>,
        transactions: &[&Transaction],
    ) {
        let key = SpendingKey::from_bytes([9; 32]).unwrap();
        let address =
            FullViewingKey::from(&key).address_at(0u32, Scope::External);
        self.mine_deposit(ShieldedAddress(address), 1, coinbase, transactions);
    }

    fn mine_deposit(
        &mut self,
        address: ShieldedAddress,
        value: u64,
        coinbase: Vec<CompactAction>,
        transactions: &[&Transaction],
    ) {
        let height = self.blocks.len() as u32;
        let mut hash = [self.fork; 32];
        hash[..4].copy_from_slice(&height.to_le_bytes());
        let mut frontier =
            self.frontiers.last().cloned().unwrap_or(Frontier::empty());
        let deposit = CreditedDeposit {
            main_block: MainBlockHash(hash),
            index: 0,
            deposit: Deposit {
                address: address.into(),
                value: grains(value),
            },
        };
        assert!(frontier.append(&deposit.note().unwrap().cmx()));
        for action in &coinbase {
            let cmx = action.parse().unwrap().cmx();
            assert!(frontier.append(&cmx.into()));
        }
        for tx in transactions {
            for cmx in tx.orchard_bundle.extracted_note_commitments() {
                assert!(frontier.append(cmx));
            }
        }
        self.blocks.push(CompactBlock {
            height,
            hash: BlockHash::from(hash),
            prev_hash: self.blocks.last().map(|block| block.hash),
            time: 1_000 + u64::from(height),
            orchard_root: frontier.root().into(),
            deposits: vec![deposit],
            coinbase,
            transactions: transactions
                .iter()
                .map(|tx| {
                    // As it arrives from the server
                    let bytes = light::encode(&CompactTx::new(tx));
                    light::decode(&bytes).unwrap()
                })
                .collect(),
        });
        self.frontiers.push(frontier);
    }

    fn mine_empty(&mut self, count: u32) {
        for _ in 0..count {
            self.mine(Vec::new(), &[]);
        }
    }

    fn state(&self, height: usize) -> TreeState {
        TreeState {
            height: height as u32,
            hash: self.blocks[height].hash,
            time: self.blocks[height].time,
            frontier: self.frontiers[height].clone(),
        }
    }

    fn sync(&self, wallet: &mut Wallet) {
        let tip = self.blocks.len() as u32 - 1;
        let next = wallet.next_height() as usize;
        // Batches of odd sizes
        for blocks in self.blocks[next..].chunks(7) {
            wallet.scan(blocks, tip).unwrap();
        }
    }
}

struct Fixture {
    _dir: TempDir,
    phrase: String,
    wallet: Wallet,
}

fn open(phrase: &str) -> Fixture {
    let dir = TempDir::new().unwrap();
    let keys = Keys::from_phrase(phrase).unwrap();
    let mut wallet = Wallet::open(dir.path(), keys).unwrap();
    wallet.restart(CHAIN, None).unwrap();
    Fixture {
        _dir: dir,
        phrase: phrase.to_owned(),
        wallet,
    }
}

fn create() -> Fixture {
    open(&generate_phrase())
}

fn pay(to: &Wallet, value: u64) -> Order {
    Order {
        payment: Some((to.address(), grains(value))),
        is_escrow: false,
    }
}

fn send(wallet: &mut Wallet, order: Order) -> Finished {
    let finished = wallet.prepare(order).unwrap().finish().unwrap();
    authorization::verify_transaction(&finished.transaction).unwrap();
    wallet.add_outgoing(&finished, 5_000).unwrap();
    finished
}

fn is_out_of_funds(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref(), Some(Error::NotEnoughFunds))
}

#[test]
fn pay_and_restore() {
    let mut alice = create();
    let mut bob = create();
    let mut chain = Chain::default();
    chain.mine_empty(5);
    chain.mine(coins(alice.wallet.address(), &[1_000_000]), &[]);
    chain.sync(&mut alice.wallet);
    let balance = alice.wallet.balance().unwrap();
    assert_eq!(balance.total, grains(1_000_000));
    assert_eq!(balance.spendable, Amount::ZERO);
    let too_early = alice.wallet.prepare(pay(&bob.wallet, 1)).err().unwrap();
    assert!(is_out_of_funds(&too_early));

    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut alice.wallet);
    let balance = alice.wallet.balance().unwrap();
    assert_eq!(balance.spendable, grains(1_000_000));
    let (max, max_fee) = alice.wallet.max_payment().unwrap();
    assert_eq!(max.checked_add(max_fee), Some(grains(1_000_000)));
    let too_much = pay(&bob.wallet, max.to_grains() + 1);
    let err = alice.wallet.prepare(too_much).err().unwrap();
    assert!(is_out_of_funds(&err));
    assert!(
        alice
            .wallet
            .prepare(pay(&bob.wallet, max.to_grains()))
            .is_ok()
    );

    let sent = send(&mut alice.wallet, pay(&bob.wallet, 300_000));
    let fee = sent.transaction.get_fee().unwrap();
    let left = grains(700_000).checked_sub(fee).unwrap();
    // Pending on both sides
    assert_eq!(alice.wallet.balance().unwrap().total, left);
    assert_eq!(alice.wallet.balance().unwrap().spendable, Amount::ZERO);
    chain.sync(&mut bob.wallet);
    bob.wallet
        .set_mempool(vec![CompactTx::new(&sent.transaction)])
        .unwrap();
    assert_eq!(bob.wallet.balance().unwrap().total, grains(300_000));
    assert!(bob.wallet.entries().next().unwrap().block.is_none());

    chain.mine(Vec::new(), &[&sent.transaction]);
    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut alice.wallet);
    chain.sync(&mut bob.wallet);
    assert_eq!(alice.wallet.balance().unwrap().spendable, left);
    assert_eq!(bob.wallet.balance().unwrap().spendable, grains(300_000));
    assert!(alice.wallet.missing_transactions().is_empty());
    let entries: Vec<_> = alice.wallet.entries().cloned().collect();
    assert_eq!(entries.len(), 2);
    let txid = sent.transaction.txid();
    assert_eq!(entries[0].source, Source::Transaction(txid));
    assert_eq!(entries[0].fee, fee);
    let (receiver, value) = alice.wallet.sent(&txid).unwrap().payment.unwrap();
    assert_eq!(
        (receiver, value.to_grains()),
        (bob.wallet.address(), 300_000)
    );

    // Everything but the receiver is found again from the phrase alone
    let mut restored = open(&alice.phrase);
    chain.sync(&mut restored.wallet);
    assert_eq!(restored.wallet.balance().unwrap().spendable, left);

    // Bob spends what was received, from a wallet that starts later
    let mut late = open(&bob.phrase);
    late.wallet.restart(CHAIN, Some(chain.state(7))).unwrap();
    assert_eq!(late.wallet.next_height(), 8);
    chain.sync(&mut late.wallet);
    assert_eq!(late.wallet.balance().unwrap().spendable, grains(300_000));
    send(&mut late.wallet, pay(&alice.wallet, 200_000));

    // It may still be mined after scanning again, but not on another chain
    late.wallet.restart(CHAIN, None).unwrap();
    assert_eq!(late.wallet.missing_transactions().len(), 1);
    late.wallet.restart("bb", None).unwrap();
    assert!(late.wallet.missing_transactions().is_empty());
    assert_eq!(late.wallet.balance().unwrap().total, grains(0));
}

#[test]
fn reorg_and_replace() {
    let mut alice = create();
    let bob = create();
    let mut chain = Chain::default();
    let [first, second] =
        [100_000, 150_000].map(|value| coins(alice.wallet.address(), &[value]));
    chain.mine(first, &[]);
    chain.mine_empty(3);
    let mut fork = chain.clone();
    fork.fork = 1;
    chain.mine(second.clone(), &[]);
    chain.mine_empty(4);
    chain.sync(&mut alice.wallet);
    assert_eq!(alice.wallet.balance().unwrap().total, grains(250_000));

    // The second one arrives later on the other fork
    fork.mine_empty(7);
    let next = alice.wallet.next_height() as usize;
    let err = alice.wallet.scan(&fork.blocks[next..], 10).unwrap_err();
    assert!(matches!(err.downcast_ref(), Some(Error::Reorg)));
    alice.wallet.rollback(3).unwrap();
    assert_eq!(alice.wallet.balance().unwrap().total, grains(100_000));
    fork.sync(&mut alice.wallet);
    assert_eq!(alice.wallet.balance().unwrap().total, grains(100_000));
    fork.mine(second, &[]);
    fork.mine_empty(ANCHOR_DEPTH);
    fork.sync(&mut alice.wallet);
    assert_eq!(alice.wallet.balance().unwrap().spendable, grains(250_000));

    // Needs both notes
    let first = send(&mut alice.wallet, pay(&bob.wallet, 200_000));
    let txid = first.transaction.txid();
    assert!(alice.wallet.is_replaceable(&txid));
    assert_eq!(alice.wallet.missing_transactions().len(), 1);
    let bumped = alice.wallet.prepare_replacement(txid, false).unwrap();
    let bumped = bumped.finish().unwrap();
    authorization::verify_transaction(&bumped.transaction).unwrap();
    let fee = |tx: &Transaction| tx.get_fee().unwrap();
    assert!(fee(&bumped.transaction) > fee(&first.transaction));
    alice.wallet.add_outgoing(&bumped, 5_000).unwrap();
    alice.wallet.confirm_outgoing(&bumped).unwrap();
    assert!(!alice.wallet.is_replaceable(&txid));

    let txid = bumped.transaction.txid();
    let paid = alice.wallet.sent(&txid).unwrap().payment.unwrap().1;
    assert_eq!(paid, grains(200_000));
    let cancelled = alice.wallet.prepare_replacement(txid, true).unwrap();
    let cancelled = cancelled.finish().unwrap();
    alice.wallet.add_outgoing(&cancelled, 5_000).unwrap();

    // The payment is mined nevertheless, so the other one never can be
    fork.mine(Vec::new(), &[&bumped.transaction]);
    fork.sync(&mut alice.wallet);
    assert!(alice.wallet.missing_transactions().is_empty());
    let left = grains(50_000)
        .checked_sub(bumped.transaction.get_fee().unwrap())
        .unwrap();
    assert_eq!(alice.wallet.balance().unwrap().total, left);

    // It is pending again if its block is disconnected
    let height = alice.wallet.tip().unwrap().0;
    alice.wallet.rollback(height - 1).unwrap();
    assert_eq!(alice.wallet.missing_transactions().len(), 1);
    assert_eq!(alice.wallet.balance().unwrap().total, left);
    fork.sync(&mut alice.wallet);

    // Nothing is changed by a server that leaves out a note
    let mut lying = fork.clone();
    lying.mine_empty(1);
    lying.blocks.last_mut().unwrap().deposits.clear();
    let before = alice.wallet.tip();
    let err = alice
        .wallet
        .scan(&lying.blocks[height as usize + 1..], height + 1)
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref(),
        Some(Error::InconsistentBlocks)
    ));
    assert_eq!(alice.wallet.tip(), before);
    fork.mine_empty(ANCHOR_DEPTH);
    fork.sync(&mut alice.wallet);
    send(&mut alice.wallet, pay(&bob.wallet, 10_000));
}

#[test]
fn deposits() {
    let mut alice = create();
    let bob = create();
    let mut chain = Chain::default();
    let address = alice.wallet.new_address().unwrap();
    chain.mine_deposit(address, 100_000, Vec::new(), &[]);
    chain.sync(&mut alice.wallet);
    assert_eq!(alice.wallet.balance().unwrap().total, grains(100_000));
    let entry = alice.wallet.entries().next().unwrap();
    assert!(matches!(entry.source, Source::Deposit(_, 0)));
    assert_eq!(entry.received, grains(100_000));

    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut alice.wallet);
    assert_eq!(alice.wallet.entries().count(), 1);
    let sent = send(&mut alice.wallet, pay(&bob.wallet, 30_000));
    chain.mine(Vec::new(), &[&sent.transaction]);
    chain.sync(&mut alice.wallet);
    let left = grains(70_000)
        .checked_sub(sent.transaction.get_fee().unwrap())
        .unwrap();
    assert_eq!(alice.wallet.balance().unwrap().total, left);
}

/// Pays the escrow note to somebody, as a claim or a refund does
fn spend_escrow(
    wallet: &Wallet,
    key: &SpendingKey,
    note: dark_scruple_types::orchard::Note,
    to: ShieldedAddress,
) -> anyhow::Result<Transaction> {
    let mut rng = rand::rng();
    let fvk = FullViewingKey::from(key);
    let (anchor, path) = wallet.escrow_witness(&note.nullifier(&fvk))?;
    let mut builder = Builder::new(BundleFlags::ENABLED, false, anchor)?;
    let value = note.value().checked_sub(SWAP_FEE).unwrap();
    builder.add_spend(fvk, note, path)?;
    builder.add_output(to, NoteValue::from_raw(value.to_grains()))?;
    let (orchard_bundle, _) = builder.build(&mut rng)?.unwrap();
    let transaction = Transaction {
        orchard_bundle,
        withdrawal: None,
        program: Vec::new(),
        payload: Vec::new(),
    }
    .create_proof(&mut rng)?;
    let keys = [SpendAuthorizingKey::from(key)];
    let transaction =
        authorization::sign_transaction(&mut rng, &keys, transaction)?;
    authorization::verify_transaction(&transaction)?;
    Ok(transaction)
}

#[test]
fn escrow() {
    let mut seller = create();
    let mut buyer = create();
    let mut chain = Chain::default();
    let address = seller.wallet.address();
    chain.mine(coins(address, &[500_000, 100_000]), &[]);
    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut seller.wallet);
    chain.sync(&mut buyer.wallet);

    let key = SpendingKey::from_bytes([7; 32]).unwrap();
    let fvk = FullViewingKey::from(&key);
    for wallet in [&mut seller.wallet, &mut buyer.wallet] {
        wallet.watch_escrow(&fvk).unwrap();
    }
    let order = Order {
        payment: Some((
            ShieldedAddress(fvk.address_at(0u32, Scope::External)),
            grains(300_000),
        )),
        is_escrow: true,
    };
    // Its notes come back if the swap fails
    let given_up = send(&mut seller.wallet, order.clone());
    assert_eq!(seller.wallet.balance().unwrap().spendable, grains(100_000));
    let txid = given_up.transaction.txid();
    assert_eq!(seller.wallet.held_transactions(), [txid]);
    seller.wallet.remove_outgoing(&txid).unwrap();
    assert_eq!(seller.wallet.balance().unwrap().spendable, grains(600_000));

    // Nobody but the swap submits or replaces it
    let funding = send(&mut seller.wallet, order);
    let txid = funding.transaction.txid();
    assert_eq!(funding.transaction.get_fee().unwrap(), SWAP_FEE);
    assert!(seller.wallet.missing_transactions().is_empty());
    assert!(!seller.wallet.is_replaceable(&txid));
    let left = grains(600_000 - 300_000 - 10_000);
    assert_eq!(seller.wallet.balance().unwrap().total, left);

    chain.mine(Vec::new(), &[&funding.transaction]);
    chain.sync(&mut seller.wallet);
    chain.sync(&mut buyer.wallet);
    let height = chain.blocks.len() as u32 - 1;
    assert!(seller.wallet.held_transactions().is_empty());
    let entry = seller.wallet.entries().next().unwrap();
    let funded = EscrowChange::Funded(grains(300_000));
    assert_eq!(entry.escrow, Some(funded));
    // The escrow belongs to neither
    assert_eq!(seller.wallet.balance().unwrap().total, left);
    assert_eq!(buyer.wallet.balance().unwrap().total, Amount::ZERO);
    assert_eq!(buyer.wallet.entries().count(), 0);
    let ivk = fvk.to_ivk(Scope::External);
    let [(_, note)] = funding
        .transaction
        .orchard_bundle
        .decrypt_outputs_with_keys(&[ivk])[..]
    else {
        panic!("no escrow note")
    };
    let [found] = buyer.wallet.escrow_notes(&fvk)[..] else {
        panic!("the escrow was not found")
    };
    assert_eq!(found.nullifier, note.nullifier(&fvk));
    assert_eq!((found.height, found.spent), (height, None));

    // A reorg takes the funding back, but not the swap's hold on the notes
    seller.wallet.rollback(height - 1).unwrap();
    assert!(seller.wallet.escrow_notes(&fvk).is_empty());
    assert_eq!(seller.wallet.held_transactions(), [txid]);
    assert_eq!(seller.wallet.balance().unwrap().spendable, grains(100_000));
    chain.sync(&mut seller.wallet);

    let to = buyer.wallet.swap_address();
    let err = spend_escrow(&buyer.wallet, &key, note, to).unwrap_err();
    assert!(matches!(err.downcast_ref(), Some(Error::EscrowNotReady)));
    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut buyer.wallet);
    let claim = spend_escrow(&buyer.wallet, &key, note, to).unwrap();
    buyer
        .wallet
        .set_mempool(vec![CompactTx::new(&claim)])
        .unwrap();
    assert_eq!(buyer.wallet.balance().unwrap().total, grains(290_000));
    let spent = Some(EscrowChange::Spent(grains(300_000)));
    assert_eq!(buyer.wallet.entries().next().unwrap().escrow, spent);
    chain.mine(Vec::new(), &[&claim]);
    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut buyer.wallet);
    chain.sync(&mut seller.wallet);
    let spent = Some((height + ANCHOR_DEPTH + 1, claim.txid()));
    for wallet in [&buyer.wallet, &seller.wallet] {
        assert_eq!(wallet.escrow_notes(&fvk)[0].spent, spent);
    }
    assert_eq!(buyer.wallet.balance().unwrap().spendable, grains(290_000));
    assert_eq!(buyer.wallet.entries().count(), 1);
    assert_eq!(seller.wallet.balance().unwrap().spendable, left);

    // Forgetting it does not change what else is known
    buyer.wallet.forget_escrow(&fvk).unwrap();
    assert!(buyer.wallet.escrow_notes(&fvk).is_empty());
    send(&mut buyer.wallet, pay(&seller.wallet, 200_000));
    // The phrase alone restores what came out of the escrow
    let mut restored = open(&buyer.phrase);
    chain.sync(&mut restored.wallet);
    assert_eq!(
        restored.wallet.balance().unwrap().spendable,
        grains(290_000)
    );
}

#[test]
fn survives_restarts_and_long_scans() {
    let dir = TempDir::new().unwrap();
    let phrase = generate_phrase();
    let open = || {
        Keys::from_phrase(&phrase)
            .and_then(|keys| Wallet::open(dir.path(), keys))
    };
    let mut chain = Chain::default();
    let address = {
        let mut wallet = open().unwrap();
        wallet.restart(CHAIN, None).unwrap();
        chain.mine(coins(wallet.address(), &[80_000]), &[]);
        chain.mine_empty(400);
        chain.sync(&mut wallet);
        wallet.address()
    };
    let mut wallet = open().unwrap();
    assert_eq!(wallet.chain_id(), CHAIN);
    assert_eq!(wallet.next_height(), 401);
    assert_eq!(wallet.recent_blocks().len(), 100);
    assert_eq!(wallet.balance().unwrap().spendable, grains(80_000));
    chain.mine(coins(address, &[20_000]), &[]);
    chain.mine_empty(ANCHOR_DEPTH);
    chain.sync(&mut wallet);
    let order = pay(&wallet, 90_000);
    send(&mut wallet, order);
    drop(wallet);
    // Another phrase must not be mixed up with this wallet
    let other = Keys::from_phrase(&generate_phrase()).unwrap();
    assert!(Wallet::open(dir.path(), other).is_err());
    // What was not mined yet is still there
    let wallet = open().unwrap();
    assert_eq!(wallet.missing_transactions().len(), 1);
    assert_eq!(wallet.entries().count(), 3);
}
