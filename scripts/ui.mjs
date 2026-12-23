#!/usr/bin/env node
// luu's page, driven from a terminal: what a person does there — read, type,
// approve, allow, click — one command at a time, by whoever cannot hold a
// mouse. Everything goes through the page: nothing here calls luu's API.
//
//   node scripts/ui.mjs open [URL] [--headed]   a browser that stays open
//   node scripts/ui.mjs see                     what the page says now
//   node scripts/ui.mjs say "TEXT"              type it, send it, wait; a tab in
//                                               it is Tab: "fix @serv<tab>, …"
//   node scripts/ui.mjs terminal "COMMAND"      type it in luu's terminal
//   node scripts/ui.mjs wait [SECONDS]          until it needs somebody, or ends
//   node scripts/ui.mjs allow [session|project] answer a held call
//   node scripts/ui.mjs deny [session]
//   node scripts/ui.mjs more | stop             answer the tool limit
//   node scripts/ui.mjs plan                    ask for a plan out of the draft
//   node scripts/ui.mjs amend read|write|command|domain VALUE
//   node scripts/ui.mjs approve | decline       answer the gate
//   node scripts/ui.mjs fold                    close & fold the open job
//   node scripts/ui.mjs cancel                  stop the turn
//   node scripts/ui.mjs click "NAME"            a button, by the name it shows
//   node scripts/ui.mjs fill "LABEL" "TEXT"     a field, by its label
//   node scripts/ui.mjs shot FILE.png
//   node scripts/ui.mjs tally                   what it took of a person so far
//   node scripts/ui.mjs close
//
// Exit code: 0 done, 1 it could not be done, 2 the turn is still running when
// the wait ran out (WAIT_S, 540 by default), 3 it waits for an answer.
//
// Typed a key at a time, as a person does, and written down with every click in
// .tmp/ui.log.jsonl, which `tally` adds up. `open` begins a new one.
//
// More than one browser at a time: LUU_UI=NAME, on every command.
//
// Playwright is `tests/smoke`'s: `cd tests/smoke && npm ci`. A browser other
// than its own is LUU_CHROME=/path/to/chrome.
// See RECORD/2026-12-22.a-program-through-the-page.WIP.md.
import { spawn } from "node:child_process"
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { createRequire } from "node:module"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"

const root = join(dirname(fileURLToPath(import.meta.url)), "..")
const { chromium } = createRequire(join(root, "tests/smoke/package.json"))("@playwright/test")
const STATE = join(root, `.tmp/ui${process.env.LUU_UI ? `-${process.env.LUU_UI}` : ""}.json`)
const LOG = STATE.replace(/json$/, "log.jsonl")
const WAIT_S = Number(process.env.WAIT_S || 540)
const [command = "see", ...args] = process.argv.slice(2)
const fail = message => { console.error(message); process.exit(1) }
const sleep = ms => new Promise(done => setTimeout(done, ms))

async function open() {
  if (existsSync(STATE)) fail(`a browser is open already (${STATE}): close it first`)
  const headed = args.includes("--headed")
  const url = args.find(arg => !arg.startsWith("--")) || "http://127.0.0.1:7878"
  const profile = mkdtempSync(join(tmpdir(), "luu-ui-"))
  const child = spawn(process.env.LUU_CHROME || chromium.executablePath(), [
    "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run",
    "--window-size=1440,900", ...(headed ? [] : ["--headless=new"]),
    ...(process.getuid?.() === 0 ? ["--no-sandbox"] : []), "about:blank",
  ], { detached: true, stdio: "ignore" })
  child.on("error", error => fail(`no browser: ${error.message}`))
  child.unref()
  const portFile = join(profile, "DevToolsActivePort")
  for (let i = 0; i < 100 && !existsSync(portFile); i++) await sleep(100)
  if (!existsSync(portFile)) fail("the browser did not open")
  const port = readFileSync(portFile, "utf8").split("\n")[0]
  mkdirSync(dirname(STATE), { recursive: true })
  rmSync(LOG, { force: true })
  writeFileSync(STATE, JSON.stringify({ port, pid: child.pid, profile }))
  const { browser, page } = await attach()
  await page.goto(url)
  await sleep(1500)
  return { browser, page }
}

async function attach() {
  if (!existsSync(STATE)) fail("no browser is open: node scripts/ui.mjs open")
  const { port } = JSON.parse(readFileSync(STATE, "utf8"))
  const browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`)
    .catch(error => fail(`the browser is gone (${error.message.split("\n")[0]}): remove ${STATE}`))
  const page = browser.contexts()[0].pages()[0]
  // Attached over CDP the page keeps the window's own size.
  await page.setViewportSize({ width: 1440, height: 900 })
  page.setDefaultTimeout(10_000)
  return { browser, page }
}

/** What this command asked of a person. */
const done = { command, typed: "", keys: 0, clicks: 0 }

function countClicks(page) {
  const locator = Object.getPrototypeOf(page.locator("body"))
  const click = locator.click
  locator.click = async function (...how) {
    await click.apply(this, how)
    done.clicks++
  }
}

/** Into whatever has the focus, a key at a time. */
async function type(page, words) {
  for (const key of words) {
    // The files an `@` offers are asked for once: a person sees them come.
    if (key === "\t") await page.locator(".offered button").first().waitFor({ timeout: 3000 }).catch(() => {})
    await page.keyboard.press({ "\t": "Tab", "\n": "Enter", " ": "Space" }[key] || key).catch(() => page.keyboard.insertText(key))
    await sleep(15)
  }
  done.typed += words
  done.keys += [...words].length
}

// Once, and before the waiting: a command ended while it waits was still typed.
function note() {
  if (done.noted || !(done.keys || done.clicks)) return
  appendFileSync(LOG, `${JSON.stringify({ at: new Date().toISOString(), ...done })}\n`)
  done.noted = true
}

function tally() {
  if (!existsSync(LOG)) fail("nothing was written down")
  const all = readFileSync(LOG, "utf8").trim().split("\n").map(line => JSON.parse(line))
  const sum = (of, what) => of.reduce((total, one) => total + what(one), 0)
  const words = one => one.typed.split(/\s+/).filter(Boolean).length
  const row = (name, of) =>
    console.log(`${name.padEnd(10)} ${String(of.length).padStart(3)} times  ${String(sum(of, words)).padStart(4)} words  ${String(sum(of, one => one.keys)).padStart(5)} keys  ${String(sum(of, one => one.clicks)).padStart(3)} clicks`)
  const kinds = [...new Set(all.map(one => one.command))]
  for (const kind of kinds) row(kind, all.filter(one => one.command === kind))
  row("all", all)
}

const seen = locator => locator.first().isVisible().catch(() => false)

/** What the page is waiting for, in one word. */
async function phase(page) {
  if (await seen(page.locator("dialog.modal[open]"))) return "dialog"
  if (await seen(page.locator(".chat .question"))) return "question"
  if (await seen(page.locator(".limit-ask"))) return "limit"
  if (await seen(page.locator(".gate"))) return "gate"
  if (await seen(page.locator(".composer button.cancel")) || await seen(page.locator("article.sending"))) return "running"
  return "idle"
}

async function wait(page, seconds = WAIT_S) {
  note()
  // A prompt just sent takes a moment to be a turn.
  await sleep(700)
  const until = Date.now() + seconds * 1000
  while (await phase(page) === "running" && Date.now() < until) await sleep(500)
}

const text = async locator => (await locator.innerText().catch(() => "")).replace(/\n{2,}/g, "\n").trim()

async function see(page) {
  const now = await phase(page)
  if (now === "dialog") {
    const dialogs = page.locator("dialog.modal[open]")
    console.log(`--- dialog\n${await text(dialogs.last())}`)
  } else {
    const last = page.locator(".transcript article.assistant").last()
    if (await seen(last)) console.log(`--- luu\n${await text(last)}`)
    for (const [name, selector] of [["refused", ".chat-pinned .refused"], ["error", ".chat-pinned .error"], ["gate", ".gate"]]) {
      if (await seen(page.locator(selector))) console.log(`--- ${name}\n${await text(page.locator(selector).first())}`)
    }
  }
  console.log(`--- ${now}`)
  process.exitCode = now === "running" ? 2 : now === "idle" ? 0 : 3
}

const button = (scope, name) => scope.getByRole("button", { name, exact: true }).last()

const ACTIONS = {
  see: async () => {},
  wait: page => wait(page, args[0] ? Number(args[0]) : WAIT_S),
  say: async page => {
    if (!args[0]) fail("say what?")
    const now = await phase(page)
    if (now !== "idle") fail(`the page is not taking a prompt: ${now}`)
    await page.locator(".composer input").focus()
    await type(page, `${args[0]}\n`)
    await wait(page)
  },
  terminal: async page => {
    const screen = page.locator(".terminal .xterm")
    if (!await seen(screen)) await page.locator('.foot-btn.term').last().click()
    await screen.first().waitFor()
    await screen.first().click()
    await type(page, `${args[0] ?? ""}\n`)
    await sleep(1500)
    console.log(`--- terminal\n${await text(page.locator(".terminal .xterm-rows").first())}`)
  },
  allow: async page => {
    const question = page.locator(".chat .question").last()
    if (args[0] === "project") await button(question, "Always in this project").click()
    else {
      if (args[0] === "session") await question.locator(".session").getByText("Apply to session").click()
      await button(question, "Allow").click()
    }
    await wait(page)
  },
  deny: async page => {
    const question = page.locator(".chat .question").last()
    if (args[0] === "session") await question.locator(".session").getByText("Apply to session").click()
    await button(question, "Deny").click()
    await wait(page)
  },
  more: async page => { await page.locator(".limit-ask button.primary").click(); await wait(page) },
  stop: async page => { await button(page.locator(".limit-ask"), "Stop here").click(); await wait(page) },
  plan: async page => {
    await page.locator(".chat .col-head .job-menu button.trigger").click()
    await page.getByRole("menuitem", { name: /plan/i }).first().click()
    await wait(page)
  },
  amend: async page => {
    const [kind, value] = args
    if (!["read", "write", "command", "domain"].includes(kind) || !value) fail("amend read|write|command|domain VALUE")
    await page.locator('.amend input[placeholder*="the plan forgot"]').fill(value)
    await button(page.locator(".gate"), `add ${kind}`).click()
  },
  approve: async page => { await button(page.locator(".gate"), "Approve").click(); await wait(page) },
  decline: async page => { await button(page.locator(".gate"), "Decline").click(); await wait(page) },
  fold: async page => {
    await page.locator(".chat .col-head .job-menu button.trigger").click()
    await page.getByRole("menuitem", { name: /Close & fold/ }).click()
    await wait(page)
  },
  cancel: async page => { await page.locator(".composer button.cancel").click(); await wait(page, 20) },
  click: async page => {
    const dialog = page.locator("dialog.modal[open]").last()
    const scope = await seen(dialog) ? dialog : page
    const named = scope.getByRole("button", { name: args[0] })
    await (await named.count() ? named.first() : scope.getByText(args[0]).first()).click()
    await sleep(600)
  },
  fill: async page => {
    await page.getByLabel(args[0]).last().fill("")
    await page.getByLabel(args[0]).last().focus()
    await type(page, args[1] ?? "")
  },
  shot: async page => { await page.screenshot({ path: args[0] || join(root, ".tmp/ui.png") }) },
}

if (command === "close") {
  if (!existsSync(STATE)) process.exit(0)
  const { pid, profile } = JSON.parse(readFileSync(STATE, "utf8"))
  const { browser } = await attach()
  // Its own session, so the browser itself ends and not only this connection.
  await (await browser.newBrowserCDPSession()).send("Browser.close").catch(() => {})
  for (let i = 0; i < 50; i++) {
    try { process.kill(pid, 0) } catch { break }
    await sleep(100)
  }
  rmSync(profile, { recursive: true, force: true, maxRetries: 5 })
  rmSync(STATE)
  process.exit(0)
}
if (command === "tally") {
  tally()
  process.exit(0)
}
if (command !== "open" && !ACTIONS[command]) fail(`no command called ${command}: see the head of scripts/ui.mjs`)
const { page } = command === "open" ? await open() : await attach()
countClicks(page)
try {
  await ACTIONS[command]?.(page)
  await see(page)
} catch (error) {
  console.error(`${command}: ${error.message.split("\n")[0]}`)
  process.exitCode = 1
}
note()
// The connection is dropped, never closed: the browser is the next command's.
process.exit()
