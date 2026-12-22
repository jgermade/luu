#!/usr/bin/env node
// luu's page, driven from a terminal: what a person does there — read, type,
// approve, allow, click — one command at a time, by whoever cannot hold a
// mouse. Everything goes through the page: nothing here calls luu's API.
//
//   node scripts/ui.mjs open [URL] [--headed]   a browser that stays open
//   node scripts/ui.mjs see                     what the page says now
//   node scripts/ui.mjs say "TEXT"              type it, send it, wait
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
//   node scripts/ui.mjs close
//
// Exit code: 0 done, 1 it could not be done, 2 the turn is still running when
// the wait ran out (WAIT_S, 540 by default), 3 it waits for an answer.
//
// More than one browser at a time: LUU_UI=NAME, on every command.
//
// Playwright is `tests/smoke`'s: `cd tests/smoke && npm ci`. A browser other
// than its own is LUU_CHROME=/path/to/chrome.
// See RECORD/2026-12-22.a-program-through-the-page.WIP.md.
import { spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { createRequire } from "node:module"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"

const root = join(dirname(fileURLToPath(import.meta.url)), "..")
const { chromium } = createRequire(join(root, "tests/smoke/package.json"))("@playwright/test")
const STATE = join(root, `.tmp/ui${process.env.LUU_UI ? `-${process.env.LUU_UI}` : ""}.json`)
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
    await page.locator(".composer input").fill(args[0])
    await page.locator('.composer button[type="submit"]').click()
    await wait(page)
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
  fill: async page => { await page.getByLabel(args[0]).last().fill(args[1] ?? "") },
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
if (command !== "open" && !ACTIONS[command]) fail(`no command called ${command}: see the head of scripts/ui.mjs`)
const { page } = command === "open" ? await open() : await attach()
try {
  await ACTIONS[command]?.(page)
  await see(page)
} catch (error) {
  console.error(`${command}: ${error.message.split("\n")[0]}`)
  process.exitCode = 1
}
// The connection is dropped, never closed: the browser is the next command's.
process.exit()
