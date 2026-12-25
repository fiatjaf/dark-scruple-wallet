#!/usr/bin/env node
// This wallet swaps with the page of ../swap-market, against real devnet nodes. Lightning
// is pretended, nostr is a local relay, and iroh uses the public relays.
//
//   node integration_tests/swap.js [claim] [release] [refund]
//
// By default all three, each with the wallet as buyer and as seller where it matters.
// After, in the directory above:
//   cargo build --release -p dark-scruple-lightd
//   cargo build --release -p dsw_swap --examples
// and `just build` in ../swap-market. TARGET names the directory with the binaries, CHROME
// the browser. KEEP=1 keeps the data directory.
import { execFile, spawn } from 'node:child_process'
import { createWriteStream } from 'node:fs'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'

const root = fileURLToPath(new URL('..', import.meta.url))
const page_dir = process.env.SWAP_MARKET ?? join(root, '../swap-market')
const { start: startLightning } = await import(join(page_dir, 'test/fake-lightning.js'))
const { chromium } = createRequire(join(page_dir, 'web/'))('playwright-core')
const run = promisify(execFile)

const TARGET = process.env.TARGET ?? join(root, 'target/release')
const SCRUPLE = process.env.SCRUPLE ?? join(root, '../scruple/target/release/scruple')
const NODE = join(root, '../dark-scruple/target/release/dark_scruple_app')
const CLI = join(root, '../dark-scruple/target/release/dark_scruple_app_cli')
const SLOT = '1'
const PHRASE = 'legal winner thank year wave sausage worth useful legal winner thank yellow'
const COIN = 1e8
const scenarios = process.argv.length > 2 ? process.argv.slice(2) : ['claim', 'release', 'refund']

const began = Date.now()
const log = message => console.log(`[${((Date.now() - began) / 1000).toFixed(1).padStart(6)}s] ${message}`)
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
const dir = await mkdtemp(join(process.env.E2E_DIR ?? tmpdir(), 'wallet-swap-'))
const children = []
const cleanups = []

function start(name, command, args, options = {}) {
  const child = spawn(command, args, { stdio: ['pipe', 'pipe', 'pipe'], ...options })
  const out = createWriteStream(join(dir, `${name}.log`), { flags: 'a' })
  child.stderr.pipe(out)
  if (!options.ownOutput) child.stdout.pipe(out)
  child.on('error', err => log(`${name}: ${err.message}`))
  child.on('exit', code => !child.stopping && log(`${name} exited with ${code}`))
  children.push(child)
  return child
}

const freePort = () =>
  new Promise(resolve => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address()
      server.close(() => resolve(port))
    })
  })

async function waitFor(what, f, seconds = 90) {
  let error
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await sleep(300)) {
    try {
      const res = await f()
      if (res) return log(`ok: ${what}`), res
    } catch (err) {
      error = err.stderr || err.message
    }
  }
  throw new Error(`timed out: ${what} (last error: ${error})`)
}

function check(condition, message) {
  if (!condition) throw new Error(message)
}

/** The wallet of this repository, driven through swap/examples/swapper.rs */
class Wallet {
  constructor(server, env) {
    this.child = start('wallet', join(TARGET, 'examples/swapper'), [join(dir, 'wallet'), server, PHRASE], {
      ownOutput: true,
      env: { ...process.env, ...env },
    })
    this.answers = createInterface({ input: this.child.stdout })[Symbol.asyncIterator]()
    this.last = Promise.resolve()
  }

  /** Commands are answered in order */
  call(...args) {
    const next = this.last.then(async () => {
      this.child.stdin.write(args.join(' ') + '\n')
      const { value, done } = await this.answers.next()
      if (done) throw new Error('the wallet exited')
      const { ok, error } = JSON.parse(value)
      if (error) throw new Error(error)
      return ok
    })
    this.last = next.catch(() => {})
    return next
  }

  status = () => this.call('status')
  newest = async () => (await this.status()).swaps[0]

  async stop() {
    this.child.stopping = true
    const exited = new Promise(resolve => this.child.on('exit', resolve))
    this.child.stdin.end()
    await exited
  }
}

const text = (page, selector) => page.locator(selector).innerText()
const swapText = page => page.locator('#swaps .row').first().innerText()
const swapCount = page => page.locator('#swaps .row').count()
const pageBalance = async page => ({
  coins: Math.round(Number(await text(page, '#dark-balance')) * COIN),
  sats: Number((await text(page, '#ln-balance')).replaceAll(',', '')),
})
const near = (actual, expected) => Math.abs(actual - expected) <= 20_000

async function startAll() {
  const ports = await Promise.all(Array.from({ length: 9 }, freePort))
  const [rpc, p2p, darkRpc, darkNet, gatewayPort, relayPort, lightningPort, lightPort, lightNet] = ports
  const lightning = startLightning(lightningPort)
  cleanups.push(lightning.close)
  start('relay', join(TARGET, 'examples/relay'), [String(relayPort)])

  const data = join(dir, 'scruple')
  start('scruple', SCRUPLE, ['node', '--network', 'devnet', '--data-dir', data, '--rpc', `127.0.0.1:${rpc}`,
    '--p2p', `127.0.0.1:${p2p}`, '--no-dns-seeds'])
  const scruple = async (...args) =>
    (await run(SCRUPLE, [...args, '--rpc', `127.0.0.1:${rpc}`, '--data-dir', data])).stdout
  await waitFor('scruple runs', () => scruple('info'))
  const wallet = join(dir, 'miner.json')
  await run(SCRUPLE, ['wallet', 'new', '--wallet', wallet])
  const miner = (await run(SCRUPLE, ['wallet', 'list', '--wallet', wallet])).stdout.match(/xsl1[^\s,"']*/)[0]
  await writeFile(join(dir, 'mnemonic'), 'abandon '.repeat(11) + 'about')
  start('node', NODE, ['--headless', '--network', 'devnet', '--datadir', join(dir, 'node'),
    '--mnemonic-seed-phrase-path', join(dir, 'mnemonic'), '--slot', SLOT,
    '--rpc-addr', `127.0.0.1:${darkRpc}`, '--private-rpc-addr', `127.0.0.1:${darkRpc}`,
    '--net-addr', `127.0.0.1:${darkNet}`, '--scruple-rpc-addr', `127.0.0.1:${rpc}`,
    '--scruple-datadir', data, '--mine', '--mine-scruple-payout', miner])
  const dark = async (...args) =>
    (await run(CLI, ['--rpc-url', `http://127.0.0.1:${darkRpc}`, ...args])).stdout.trim()
  start('server', join(TARGET, 'dark-scruple-lightd'), ['--datadir', join(dir, 'server'), '--listen', `127.0.0.1:${lightPort}`,
    '--net-addr', `127.0.0.1:${lightNet}`, '--add-peer', `127.0.0.1:${darkNet}`, '--network', 'devnet',
    '--slot', SLOT, '--scruple-datadir', data, '--scruple-rpc-addr', `127.0.0.1:${rpc}`])
  start('gateway', process.execPath, [join(page_dir, 'gateway/server.js'), '--listen', `127.0.0.1:${gatewayPort}`,
    '--dark-rpc', `http://127.0.0.1:${darkRpc}`, '--scruple-rpc', `http://127.0.0.1:${rpc}`,
    '--scruple-datadir', data, '--slot', SLOT])
  await waitFor('dark scruple is mined', async () => Number(await dark('get-blockcount')) >= 5)

  const relay = `ws://127.0.0.1:${relayPort}`
  const fakeLightning = `http://127.0.0.1:${lightningPort}`
  const url = `http://127.0.0.1:${gatewayPort}`
  await waitFor('gateway serves the chain', async () => (await fetch(`${url}/api/tip`)).ok)
  const openWallet = () =>
    new Wallet(`http://127.0.0.1:${lightPort}`, { DSW_NOSTR_RELAYS: relay, DSW_FAKE_LIGHTNING: fakeLightning })
  await waitFor('server runs', async () => (await fetch(`http://127.0.0.1:${lightPort}/v1/info`)).ok)

  const context = await chromium.launchPersistentContext(join(dir, 'page'), {
    executablePath: process.env.CHROME ?? '/usr/bin/google-chrome-stable',
    headless: true,
    viewport: { width: 1000, height: 900 },
  })
  cleanups.push(() => context.close())
  const page = context.pages()[0] ?? (await context.newPage())
  const out = createWriteStream(join(dir, 'page.log'))
  page.on('console', message => out.write(`${message.type()} ${message.text()}\n`))
  page.on('pageerror', err => out.write(`pageerror ${err.stack}\n`))
  await page.goto(`${url}/?network=devnet`)
  await page.evaluate(settings => {
    localStorage.setItem('network', 'devnet')
    localStorage.setItem('settings:devnet', settings)
  }, JSON.stringify({ relays: [relay], fakeLightning }))
  await page.goto(url)

  // The node's own wallet gets coins from scruple, and pays both
  const send = (to, grains) => scruple('send', '--wallet', wallet, '--to', to, '--amount', (grains / COIN).toFixed(8))
  const info = () => scruple('drivechain', 'info')
  const slotBalance = text => text.match(new RegExp(`slot ${SLOT}: balance (\\d+) grains`))[1]
  await waitFor('treasury is paid', async () => send((await info()).match(/not bootstrapped; pay (\S+)/)[1], COIN / 10))
  await waitFor('treasury exists', async () => !(await info()).includes('not bootstrapped'))
  const output = JSON.parse(await dark('create-deposit-output', await dark('get-new-deposit-address')))
  const before = slotBalance(await info())
  await waitFor('deposit is sent', () => send(output.address, 10 * COIN))
  await waitFor('deposit is announced or swept', async () =>
    slotBalance(await info()) !== before || dark('announce-scruple-output', ...output.fake_keys))
  return { lightning, dark, page, context, openWallet }
}

/** They agree on a swap. `maker` and `side` are of the offer. */
async function agree({ wallet, page }, maker, side, coins, sats) {
  const pageCount = await swapCount(page)
  const walletCount = (await wallet.status()).swaps.length
  if (maker === 'wallet') {
    await wallet.call('offer', side, Math.round(coins * COIN), sats)
    await waitFor('the page shows the offer', async () =>
      (await text(page, '#offers')).includes(`for ${sats.toLocaleString('en-US')} sats`))
    await page.locator('#offers button.primary').click()
  } else {
    await page.selectOption('[name=side]', side)
    await page.selectOption('[name=asset]', 'dark-scruple')
    await page.fill('[name=coins]', String(coins))
    await page.fill('#offer-form [name=sats]', String(sats))
    await page.click('#offer-form button')
    const [offer] = await waitFor('the wallet knows the offer', async () => {
      const { offers } = await wallet.status()
      return offers.length === 1 && offers[0].sats === sats && offers
    })
    check(offer.side === side && offer.grains === Math.round(coins * COIN), `wrong offer: ${JSON.stringify(offer)}`)
    await wallet.call('take')
  }
  await waitFor('both agreed', async () =>
    (await swapCount(page)) > pageCount && (await wallet.status()).swaps.length > walletCount, 180)
  await waitFor('the offer is gone', async () => {
    const status = await wallet.status()
    return !status.offers.length && !status.own_offer && !(await page.locator('#offers button').count())
  })
}

try {
  const { lightning, dark, page, context, openWallet } = await startAll()
  let wallet = openWallet()
  await waitFor('the wallet is ready', async () => {
    const status = await wallet.status()
    return status.synced && status.online && status.sats === 1_000_000
  })
  await waitFor('the page is ready', () => page.isHidden('#market-status'))
  await page.click('#dark-receive')
  await waitFor('the page shows an address', () => page.isVisible('dialog code'))
  const pageAddress = await text(page, 'dialog code')
  await page.click('dialog .quiet')
  const pay = async (address) =>
    waitFor('the node pays', () => dark('create-transfer', address, '--value-grains', String(3 * COIN), '--fee-grains', '10000'), 300)
  await pay((await wallet.status()).address)
  await waitFor('the wallet has coins', async () => (await wallet.status()).spendable === 3 * COIN)
  await pay(pageAddress)
  await waitFor('the page has coins', async () => (await pageBalance(page)).coins === 3 * COIN)

  const both = () => ({ wallet, page })
  const totals = async () => {
    const status = await wallet.status()
    return { wallet: { coins: status.total, sats: status.sats }, page: await pageBalance(page) }
  }
  /** Changes since `before`, apart from fees */
  const changed = (before, coins, sats) =>
    waitFor('balances are right', async () => {
      const now = await totals()
      return near(now.wallet.coins, before.wallet.coins + coins) && near(now.page.coins, before.page.coins - coins) &&
        now.wallet.sats === before.wallet.sats + sats && now.page.sats === before.page.sats - sats
    })
  const walletIs = (status, seconds = 180) =>
    waitFor(`the wallet's swap is ${status}`, async () => (await wallet.newest()).status === status, seconds)
  const pageSays = (part, seconds = 180) =>
    waitFor(`the page says "${part}"`, async () => (await swapText(page)).includes(part), seconds)

  if (scenarios.includes('claim')) {
    log('--- the wallet offers coins, and is closed for a moment')
    let before = await totals()
    await agree(both(), 'wallet', 'sell', 0.5, 10_000)
    await wallet.stop()
    wallet = openWallet()
    await Promise.all([walletIs('paid'), pageSays('the escrow is yours')])
    await changed(before, -0.5 * COIN, 10_000)

    log('--- the wallet takes coins that the page offers, and is closed for a moment')
    before = await totals()
    await waitFor('the wallet is online again', async () => (await wallet.status()).online)
    await agree(both(), 'page', 'sell', 0.4, 8_000)
    await wallet.stop()
    wallet = openWallet()
    await Promise.all([walletIs('done'), pageSays('you were paid')])
    await changed(before, 0.4 * COIN, -8_000)

    log('--- the wallet offers sats')
    before = await totals()
    await waitFor('the wallet is online again', async () => (await wallet.status()).online)
    await agree(both(), 'wallet', 'buy', 0.3, 7_000)
    await Promise.all([walletIs('done'), pageSays('you were paid')])
    await changed(before, 0.3 * COIN, -7_000)
  }

  if (scenarios.includes('release')) {
    lightning.control.fail = true
    log('--- the payment of the page fails, and the wallet cancels')
    let before = await totals()
    await agree(both(), 'page', 'buy', 0.2, 5_000)
    await pageSays('The payment failed')
    const { id } = await wallet.newest()
    await waitFor('the page gives the escrow back', async () => (await wallet.call('cancel', id)) === null)
    await walletIs('refunded')
    await changed(before, 0, 0)

    log('--- the payment of the wallet fails, and the page cancels')
    before = await totals()
    // The taker sells, so it must find the maker again
    await agree(both(), 'page', 'sell', 0.2, 5_000)
    await walletIs('failed')
    await waitFor('the wallet gives the escrow back', async () => {
      const cancel = page.locator('#swaps .row').first().getByRole('button', { name: 'Cancel' })
      if (await cancel.isEnabled({ timeout: 300 }).catch(() => false)) await cancel.click()
      return (await swapText(page)).includes('was returned to you')
    })
    await walletIs('released')
    await changed(before, 0, 0)
    lightning.control.fail = false
  }

  if (scenarios.includes('refund')) {
    log('--- the page disappears after signing')
    const before = (await wallet.status()).total
    await agree(both(), 'wallet', 'sell', 0.3, 7_000)
    await context.close()
    await walletIs('refunded', 600)
    await waitFor('the wallet only lost fees', async () => near((await wallet.status()).total, before))
  }
  log('all good')
} catch (err) {
  console.error(err)
  process.exitCode = 1
  process.env.KEEP ??= '1'
} finally {
  for (const child of children) child.stopping = true
  for (const cleanup of cleanups) await Promise.resolve(cleanup()).catch(() => {})
  for (const child of children) child.kill()
  await sleep(1000)
  if (process.env.KEEP) log(`logs and data are in ${dir}`)
  else await rm(dir, { recursive: true, force: true })
  process.exit()
}
