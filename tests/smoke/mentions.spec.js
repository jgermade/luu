// @ts-check
import { expect, test } from "@playwright/test"
import { execFileSync, spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

/**
 * `@file` in the page's prompt: offered as it is typed, sent with it, said
 * under it, and kept by a reload. Against a live `luu serve` on the mock. See
 * `RECORD/2026-12-22.luu-code.WIP.md`.
 */

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const PORT = 7919
const BASE = `http://127.0.0.1:${PORT}`

function binary() {
  const named = process.env.LUU_BIN
  const candidates = named
    ? [resolve(root, named)]
    : [join(root, "target/release/luu"), join(root, "target/debug/luu")]
  const found = candidates.find(path => existsSync(path))
  if (!found) {
    throw new Error(
      `no luu binary at ${candidates.join(" or ")} — run \`cargo build --bin luu\`` +
        " or point LUU_BIN at one",
    )
  }
  return found
}

/** @type {import("node:child_process").ChildProcess | null} */
let server = null
/** @type {string} */
let home
/** @type {string} */
let folder

test.beforeAll(async () => {
  home = mkdtempSync(join(tmpdir(), "luu-mentions-"))
  writeFileSync(join(home, "config.toml"), '[provider.here]\nbackend = "mock"\nmodel = "mock"\n')
  folder = join(home, "project")
  mkdirSync(join(folder, "src"), { recursive: true })
  execFileSync("git", ["init", "-q", folder])
  writeFileSync(join(folder, ".gitignore"), "local.txt\n")
  writeFileSync(join(folder, "local.txt"), "ignored by git\n")
  writeFileSync(join(folder, "src/cart.py"), "def total():\n    return 41\n")
  writeFileSync(join(folder, "src/my cart.py"), "x = 1\n")
  writeFileSync(join(folder, "cartoons.txt"), "a line of it\n".repeat(1000))
  server = spawn(
    binary(),
    [
      "serve",
      "--bind", `127.0.0.1:${PORT}`,
      "--no-store",
      "--mock-delay-ms", "0",
      "--mock-reply", "Read.",
      "--mock-cycle",
    ],
    { cwd: folder, env: { ...process.env, LUU_HOME: home }, stdio: "pipe" },
  )
  let output = ""
  server.stdout?.on("data", chunk => (output += chunk))
  server.stderr?.on("data", chunk => (output += chunk))

  const deadline = Date.now() + 30_000
  for (;;) {
    if (server.exitCode !== null) {
      throw new Error(`luu serve exited with ${server.exitCode}:\n${output}`)
    }
    try {
      const answer = await fetch(`${BASE}/api/settings`)
      if (answer.ok) return
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error(`luu serve never answered:\n${output}`)
    await new Promise(again => setTimeout(again, 200))
  }
})

test.afterAll(() => {
  server?.kill("SIGTERM")
  rmSync(home, { recursive: true, force: true })
})

/** The folder question a fresh browser gets first — see `gate.spec.js`. */
async function chooseFolder(page) {
  const picker = page.locator("dialog.modal").first()
  await picker.waitFor({ state: "visible", timeout: 5_000 }).catch(() => {})
  if (await picker.isVisible()) {
    await picker.locator('button:has-text("Use this folder")').click()
    await expect(picker).toBeHidden()
  }
}

test("a file named with @ goes with the prompt", async ({ page }) => {
  const errors = []
  page.on("pageerror", error => errors.push(`uncaught: ${error.message}`))
  page.on("console", message => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`)
  })
  const sent = []
  page.on("websocket", socket =>
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(String(payload))
      if (message.type === "prompt") sent.push(message)
    }))
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.goto(`${BASE}/index.html`)
  await chooseFolder(page)

  const composer = page.locator(".composer input")
  const offered = page.locator(".offered button")
  const metas = page.locator(".transcript button.meta")
  const beside = page.locator(".transcript .with")
  await expect(composer).toBeEnabled()

  // The nearest first, and what the server would cut says so.
  await composer.pressSequentially("why is @cart")
  await expect(offered).toHaveCount(3)
  await expect(offered.first()).toContainText("cartoons.txt")
  await expect(offered.first()).toContainText("the first 8 KB of 12")
  await composer.press("ArrowDown")
  await expect(offered.nth(1)).toHaveAttribute("aria-selected", "true")
  await composer.press("Enter")
  await expect(composer).toHaveValue("why is @src/cart.py ")
  await expect(offered).toHaveCount(0)
  expect(sent).toHaveLength(0)
  await composer.pressSequentially("wrong, @property and @src/my")
  await expect(offered).toHaveCount(1)
  await offered.first().click()
  await expect(composer).toHaveValue('why is @src/cart.py wrong, @property and @"src/my cart.py" ')
  await expect(composer).toBeFocused()
  await composer.press("Enter")
  await expect(metas).toHaveCount(1, { timeout: 20_000 })
  expect(sent[0].files).toEqual(["src/cart.py", "src/my cart.py"])
  await expect(beside).toHaveText(["with src/cart.py", "with src/my cart.py"])
  const turn = await (await fetch(`${BASE}/api/sessions/live/turns/1/prompt`)).json()
  expect(turn.text).toContain("return 41")

  // Escape leaves it as text, and is not the column's.
  await composer.pressSequentially("@cart")
  await expect(offered).toHaveCount(3)
  await composer.press("Escape")
  await expect(offered).toHaveCount(0)
  await expect(composer).toBeFocused()

  // Pasted and sent at once, and lines that are not there: refused, and what
  // was written is not lost.
  await composer.fill("look at @src/cart.py:90-99")
  await composer.press("Enter")
  await expect(page.locator(".refused")).toContainText("90-99")
  await expect(composer).toHaveValue("look at @src/cart.py:90-99")
  await expect(metas).toHaveCount(1)
  await composer.fill("look at @src/cart.py:2-2")
  await composer.press("Enter")
  await expect(metas).toHaveCount(2, { timeout: 20_000 })
  await expect(beside).toHaveCount(3)

  // The clip: the open file, though git ignores it.
  await page.click('.inspector .tabs button:has-text("Files")')
  await page.locator('.inspector .tree button:has-text("local.txt")').first().click()
  await expect(page.locator(".clip").first()).toBeEnabled()
  await page.locator(".composer .clip").click()
  await expect(composer).toHaveValue("@local.txt ")
  await composer.press("Enter")
  await expect(metas).toHaveCount(3, { timeout: 20_000 })
  expect(sent.at(-1).files).toEqual(["local.txt"])

  await page.reload()
  await expect(beside).toHaveText([
    "with src/cart.py", "with src/my cart.py", "with src/cart.py:2-2", "with local.txt",
  ])
  expect(errors).toEqual([])
})
