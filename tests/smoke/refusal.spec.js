// @ts-check
import { expect, test } from "@playwright/test"
import { spawn } from "node:child_process"
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { homedir, tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

import { policyFix } from "../../web/helpers/policy-fix.js"

/**
 * Row 51: a refusal's *Add to the policy*. A call a list refused opens
 * Settings → Policies with the change filled in and unsaved: a denied program
 * out of `deny`, a path outside the folder into `allow`. Saved, it is in
 * `config.toml` and the next session has it; a person's own no offers nothing.
 * See `RECORD/2026-12-22.add-to-the-policy.completed.md`.
 */

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const PORT = 7914
const BASE = `http://127.0.0.1:${PORT}`

const call = (name, args) => `Trying.
\`\`\`tool
${JSON.stringify({ name, arguments: args })}
\`\`\``

const CONFIG = `[provider.here]
backend = "mock"
model = "mock"

[shell.tools]
allow = ["ls"]
deny = ["curl"]
`

function binary() {
  const named = process.env.LUU_BIN
  const candidates = named
    ? [resolve(root, named)]
    : [join(root, "target/release/luu"), join(root, "target/debug/luu")]
  const found = candidates.find(path => existsSync(path))
  if (!found) throw new Error(`no luu binary at ${candidates.join(" or ")}`)
  return found
}

/** @type {import("node:child_process").ChildProcess | null} */
let server = null
let home = ""
let outside = ""

test.beforeAll(async () => {
  home = mkdtempSync(join(tmpdir(), "luu-refusal-"))
  writeFileSync(join(home, "config.toml"), CONFIG)
  // Not in the temporary directory: that is a draft's scratch, which it reads.
  outside = join(realpathSync(mkdtempSync(join(homedir(), ".luu-outside-"))), "notes.txt")
  writeFileSync(outside, "from outside\n")
  const curl = call("run_command", { argv: ["curl", "--version"] })
  const git = call("run_command", { argv: ["git", "--version"] })
  const read = call("read_file", { path: outside })
  server = spawn(
    binary(),
    [
      "serve", "--bind", `127.0.0.1:${PORT}`, "--provider", "here", "--no-store",
      "--mock-delay-ms", "0",
      ...[curl, git, read, read].flatMap(reply => ["--mock-reply", reply, "--mock-reply", "Done."]),
    ],
    { cwd: root, env: { ...process.env, LUU_HOME: home }, stdio: "pipe" },
  )
  let output = ""
  server.stdout?.on("data", chunk => (output += chunk))
  server.stderr?.on("data", chunk => (output += chunk))
  const deadline = Date.now() + 30_000
  for (;;) {
    if (server.exitCode !== null) throw new Error(`luu serve exited with ${server.exitCode}:\n${output}`)
    try {
      if ((await fetch(`${BASE}/api/settings`)).ok) break
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error(`luu serve never answered:\n${output}`)
    await new Promise(again => setTimeout(again, 200))
  }
  const started = await fetch(`${BASE}/api/sessions`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ lists: { shell: "tools" } }),
  })
  if (!started.ok) throw new Error(`no session on the lists: ${await started.text()}`)
})

test.afterAll(() => {
  server?.kill("SIGTERM")
  if (home) rmSync(home, { recursive: true, force: true })
  if (outside) rmSync(dirname(outside), { recursive: true, force: true })
})

const file = () => readFileSync(join(home, "config.toml"), "utf8")

test("a refusal offers a list only where a list is the reason", () => {
  const lists = {
    composed: true,
    shell: { name: "tools", allow: ["ls"], deny: ["curl"] },
    network: { name: "(empty)" },
    files: { name: "(empty)", allow: [{ path: "../shared", access: "read" }] },
  }
  const floor = "the draft's floor, which writes only to scratch"
  const plan = "the approved plan for job 2"
  const fix = (name, args, rule, more = {}) =>
    policyFix({ name, arguments: args, verdict: { allowed: false, rule }, ...more }, lists, "/work/web")
  const run = (program, under, more) =>
    fix("run_command", { argv: [program] }, `\`${program}\` is not in commands = [ls], under ${under}`, more)

  expect(run("curl", floor)).toMatchObject({ op: "drop", zone: "deny", list: "tools", entry: "curl" })
  expect(run("curl", plan)).toMatchObject({ op: "drop" })
  // Signed approvals: a draft asks nobody, so the list is what refused it.
  expect(run("make", floor)).toMatchObject({ op: "add", zone: "allow", entry: "make" })
  expect(fix("install", { packages: ["jq"] }, `install runs \`apt-get\`, and \`apt-get\` is not in commands, under ${floor}`))
    .toMatchObject({ entry: "apt-get" })
  // The plan's reason, a person's, the kernel's.
  expect(run("make", plan)).toBeNull()
  expect(run("make", floor, { asked: false })).toBeNull()
  expect(run("make", floor, { grant: "session" })).toBeNull()
  expect(fix("run_command", { argv: ["ls"] }, "the kernel cannot hold this child (landlock)")).toBeNull()

  const path = (name, at, under = floor) => fix(name, { path: at }, `no rule grants read on ${at}, under ${under}`)
  expect(path("read_file", "../other/a.txt")).toMatchObject({
    kind: "files", list: null, op: "add", entry: { path: "/work/other/a.txt", access: "read" },
  })
  expect(path("edit_file", "/work/shared/a.txt")).toMatchObject({ entry: { access: "read-write" } })
  // Already allowed, and inside the folder: not a list's refusal.
  expect(path("read_file", "/work/shared/a.txt")).toBeNull()
  expect(path("write_file", "src/a.txt", plan)).toBeNull()
  // A session on a policy file has no list to add to.
  expect(policyFix({ name: "run_command", arguments: { argv: ["curl"] }, verdict: { allowed: false, rule: "`curl` is not in commands = []" } },
    { ...lists, composed: false }, "/work/web")).toBeNull()
})

test("a refused call opens Settings with the list changed, and nothing is written until it is saved", async ({ page }) => {
  const errors = []
  page.on("pageerror", error => errors.push(`uncaught: ${error.message}`))
  page.on("console", message => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`)
  })
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.goto(`${BASE}/index.html`)
  const picker = page.locator("dialog.modal").first()
  await picker.waitFor({ state: "visible", timeout: 5_000 }).catch(() => {})
  if (await picker.isVisible()) {
    await picker.locator('button:has-text("Use this folder")').click()
    await expect(picker).toBeHidden()
  }
  const composer = page.locator(".composer input")
  const ask = async text => {
    await expect(composer).toBeEnabled({ timeout: 15_000 })
    await composer.fill(text)
    await expect(page.locator('.composer button[type="submit"]')).toBeEnabled()
    await page.click('.composer button[type="submit"]')
  }
  const card = subject => page.locator(".transcript .call", { hasText: subject }).last()
  const notice = page.locator(".from-refusal")
  const save = page.locator(".policies-pane .section-actions button", { hasText: /save/i })
  const close = async () => {
    await page.keyboard.press("Escape")
    await expect(page.locator(".modal .rail")).toHaveCount(0)
  }

  // Denied by the list: never asked, and lifted from it.
  await ask("fetch it")
  await expect(card("curl").locator(".status")).toHaveText("denied", { timeout: 15_000 })
  await card("curl").locator(".head").click()
  await card("curl").getByRole("button", { name: "Lift it in the policy" }).click()
  await expect(notice).toContainText("curl is out of deny in [shell.tools]")
  const tools = page.locator('[data-kind="shell"] [data-list="tools"]')
  await expect(tools.locator("code", { hasText: "curl" })).toHaveCount(0)
  expect(file(), "nothing is written by opening it").toContain('"curl"')
  // Put back by Discard, and offered again from Permissions.
  await page.locator(".policies-pane").getByRole("button", { name: "Discard" }).click()
  await expect(tools.locator("code", { hasText: "curl" })).toBeVisible()
  await expect(notice).toHaveCount(0)
  await close()
  await page.getByRole("button", { name: /permissions/i }).first().click()
  const permissions = page.getByRole("dialog", { name: "Permissions" })
  await permissions.locator(".rows button.who", { hasText: "forbidden" }).click()
  await permissions.getByRole("button", { name: "Lift it in the policy" }).click()
  await expect(notice).toContainText("curl is out of deny")
  await save.click()
  await expect.poll(file).not.toContain('"curl"')
  await close()

  // A person's own no: nothing to fix.
  await ask("which git?")
  await page.locator(".question").last().getByRole("button", { name: "Deny" }).click()
  await expect(card("git").locator(".status")).toHaveText("you denied it", { timeout: 15_000 })
  await card("git").locator(".head").click()
  await expect(card("git").locator(".body")).toBeVisible()
  await expect(card("git").getByRole("button", { name: /policy/ })).toHaveCount(0)

  // Outside the folder, from a session with no files list: a new one.
  await ask("read the notes")
  await expect(card("notes.txt").locator(".status")).toHaveText("denied", { timeout: 15_000 })
  await card("notes.txt").locator(".head").click()
  await card("notes.txt").getByRole("button", { name: "Add to the policy" }).click()
  await expect(notice).toContainText("a new list")
  const name = page.locator('[data-kind="files"] .rename input')
  await name.fill("notes")
  await name.press("Enter")
  await expect(notice).toContainText("[files.notes]")
  await save.click()
  await expect.poll(file).toContain("[[files.notes.allow]]")
  expect(file()).toContain(outside)
  await close()

  // The next session, started on it, reads the file.
  const started = await fetch(`${BASE}/api/sessions`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ lists: { shell: "tools", files: "notes" } }),
  })
  expect(started.ok, await started.text()).toBe(true)
  await page.reload()
  await ask("read them now")
  await expect(card("notes.txt").locator(".status")).toHaveText("done", { timeout: 15_000 })
  expect(errors).toEqual([])
})
