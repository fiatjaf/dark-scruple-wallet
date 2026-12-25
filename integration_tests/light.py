#!/usr/bin/env python3
"""End-to-end test of light wallets and their server on a real scruple devnet.

Runs a scruple node, a dark scruple node that merge-mines, the light server,
and two wallets: private payments, restoring from the recovery phrase, a server
that is restarted, and a reorg of scruple that orphans a payment. See swap.js for
swaps.

Usage: light.py, after
  cargo build --release -p dark-scruple-lightd
  cargo build --release -p dsw_core --examples

Environment variables:
  SCRUPLE         scruple binary (default: ../scruple/target/release/scruple)
  TARGET          directory with the built binaries (default: from cargo)
  DARK_SCRUPLE    source of the node, whose test harness this uses
                  (default: ../dark-scruple), with its release binaries
  KEEP_DIR        keep the data and logs in this directory
"""

import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
os.environ.setdefault(
    "SCRUPLE", str(ROOT.parent / "scruple/target/release/scruple")
)
sys.path.insert(
    0,
    str(
        Path(os.environ.get("DARK_SCRUPLE", ROOT.parent / "dark-scruple"))
        / "integration_tests"
    ),
)
sys.dont_write_bytecode = True
import devnet  # noqa: E402
from devnet import COIN, SLOT, Scruple, free_port, log, spawn, stop, wait_for  # noqa: E402


def target_dir():
    if target := os.environ.get("TARGET"):
        return Path(target)
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout  # fmt: skip
    return Path(json.loads(metadata)["target_directory"]) / "release"


TARGET = target_dir()
ALICE = "legal winner thank year wave sausage worth useful legal winner thank yellow"
BOB = "letter advice cage absurd amount doctor acoustic avoid letter advice cage above"


class Server:
    def __init__(self, dir, scruple, peer):
        self.dir = dir
        self.listen = f"127.0.0.1:{free_port()}"
        self.url = f"http://{self.listen}"
        self.args = [
            TARGET / "dark-scruple-lightd", "--datadir", dir / "server",
            "--listen", self.listen, "--net-addr", f"127.0.0.1:{free_port()}",
            "--add-peer", peer, "--network", "devnet", "--slot", SLOT,
            "--scruple-datadir", scruple.dir, "--scruple-rpc-addr", scruple.rpc,
        ]  # fmt: skip
        self.start()

    def start(self):
        self.process = spawn("server", self.args, self.dir)
        wait_for("server is running", self.is_up)

    def is_up(self):
        try:
            return self.get("info")
        except OSError:
            return None

    def get(self, path):
        with urllib.request.urlopen(f"{self.url}/v1/{path}", timeout=40) as r:
            return json.load(r)

    def height(self):
        tip = self.get("status")["tip"]
        return tip["height"] if tip else -1


class Wallet:
    def __init__(self, name, dir, server, phrase, *args):
        with open(dir / f"{name}.log", "ab") as err:
            self.process = subprocess.Popen(
                [
                    str(arg)
                    for arg in [
                        TARGET / "examples/cli", dir / name, server.url,
                        phrase, *args,
                    ]
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err,
                text=True, bufsize=1,
            )  # fmt: skip
        devnet.processes.append(self.process)

    def call(self, *args):
        self.process.stdin.write(" ".join(map(str, args)) + "\n")
        answer = json.loads(self.process.stdout.readline())
        if "error" in answer:
            raise RuntimeError(answer["error"])
        return answer["ok"]

    def status(self):
        return self.call("status")

    def find(self, **expected):
        for entry in self.status()["activity"]:
            if all(entry[key] == value for key, value in expected.items()):
                return entry
        return None

    def is_synced(self, server):
        status = self.status()
        return status["synced"] and status["height"] >= server.height()


def test(dir):
    scruple = Scruple("scruple", dir)
    miner_wallet, miner_address = scruple.new_wallet("miner")
    node = devnet.Node(
        "node", dir, scruple, devnet.MNEMONICS[0],
        ["--mine", "--mine-scruple-payout", miner_address],
    )  # fmt: skip
    server = Server(dir, scruple, node.net_addr)
    wait_for("server follows the chain", lambda: server.height() >= 5)
    wait_for(
        "treasury is paid",
        lambda: scruple.send(
            miner_wallet, scruple.bootstrap_address(), COIN // 10
        ),
    )
    wait_for("treasury exists", lambda: not scruple.bootstrap_address())

    alice = Wallet("alice", dir, server, ALICE)
    bob = Wallet("bob", dir, server, BOB)
    wait_for(
        "wallets are synced",
        lambda: alice.is_synced(server) and bob.is_synced(server),
    )

    # Coins only come from scruple through the wallet of a node
    devnet.deposit(node, scruple, miner_wallet, 5 * COIN)
    address = alice.status()["address"]
    wait_for(
        "the node pays alice",
        lambda: node.cli(
            "create-transfer", address, "--value-grains", 2 * COIN,
            "--fee-grains", devnet.FEE,
        ),
        timeout=300,
    )  # fmt: skip
    wait_for(
        "alice is paid", lambda: alice.status()["spendable"] == 2 * COIN
    )

    bob_address = bob.status()["address"]
    sent = alice.call("send", bob_address, COIN // 2)
    assert sent["result"] == "Accepted", sent
    entry = alice.find(txid=sent["txid"])
    assert entry["kind"] == "Sent" and entry["address"] == bob_address, entry
    wait_for("bob is paid", lambda: bob.status()["spendable"] == COIN // 2)
    entry = bob.find(txid=sent["txid"])
    assert (entry["kind"], entry["amount"]) == ("Received", COIN // 2), entry
    fee = alice.find(txid=sent["txid"])["fee"]
    assert alice.status()["total"] == 2 * COIN - COIN // 2 - fee

    # Fees go to the miner, whose phrase works in the light wallet as well
    miner = Wallet("miner-light", dir, server, devnet.MNEMONICS[0])
    wait_for(
        "the miner's phrase restores its fees",
        lambda: miner.find(kind="Mined", amount=fee),
    )

    # Wallets notice when the server returns
    stop(server.process)
    wait_for("alice is offline", lambda: alice.status()["error"])
    server.start()
    wait_for("alice reconnects", lambda: alice.is_synced(server), timeout=60)

    height = server.height()
    wait_for("server follows the chain again", lambda: server.height() > height)

    # Scruple abandons the block that has a payment
    fork = scruple.fork("fork")
    before = bob.status()["total"]
    orphan = alice.call("send", bob_address, COIN // 10)["txid"]
    wait_for(
        "another payment is confirmed",
        lambda: (bob.find(txid=orphan) or {}).get("height"),
    )
    assert bob.status()["total"] == before + COIN // 10
    # Otherwise the old branch would keep growing, and the payment could be
    # included in the new one right away
    node.process.send_signal(signal.SIGSTOP)
    time.sleep(1)
    blocks = scruple.height() - fork.height() + 10
    fork.cli("mine", "--to", miner_address, "--blocks", str(blocks))
    stop(scruple.process)
    scruple.start("--peer", fork.p2p)
    wait_for(
        "the payment is not confirmed any more",
        lambda: not (bob.find(txid=orphan) or {}).get("height"),
    )
    node.process.send_signal(signal.SIGCONT)
    height = server.height()
    wait_for("the chain goes on", lambda: server.height() > height + 3)
    wait_for(
        "wallets go on after the reorg",
        lambda: alice.is_synced(server) and bob.is_synced(server),
    )
    wait_for(
        "the payment is confirmed again",
        lambda: (bob.find(txid=orphan) or {}).get("height"),
    )
    assert bob.status()["total"] == before + COIN // 10
    sent = alice.call("send", bob_address, 1234)
    wait_for(
        "payments work after the reorg",
        lambda: (bob.find(txid=sent["txid"]) or {}).get("height"),
    )

    # Restore from the phrase, starting at an old block that the server knows
    wait_for("chain is long enough", lambda: server.height() >= 215, 1500)
    expected = bob.status()
    time.sleep(21)
    late = Wallet("late", dir, server, BOB, 100)
    wait_for("late wallet is synced", lambda: late.is_synced(server))
    assert late.status()["birthday"] == 100, late.status()
    restored = Wallet("restored", dir, server, BOB)
    wait_for("wallet is restored", lambda: restored.is_synced(server))
    assert restored.status()["total"] == expected["total"]
    bob.call("rescan")
    wait_for("wallet is scanned again", lambda: bob.is_synced(server))
    assert bob.status()["total"] == expected["total"]


def main():
    keep = os.environ.get("KEEP_DIR")
    with tempfile.TemporaryDirectory(prefix="light-") as temporary:
        dir = Path(keep or temporary)
        dir.mkdir(parents=True, exist_ok=True)
        try:
            test(dir)
            log("all tests passed")
        finally:
            for process in list(devnet.processes):
                stop(process)


if __name__ == "__main__":
    main()
