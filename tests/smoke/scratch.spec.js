// @ts-check
import { expect, test } from "@playwright/test"
import { spawn } from "node:child_process"
import { chmodSync, existsSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { homedir, tmpdir } from "node:os"
import { delimiter, dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

/**
 * A yes to a draft's command adds to what the draft may do. It runs with the
 * temporary folder the draft already had, and where it does not reach, the
 * page says the call was denied and never that a person denied it.
 * See `RECORD/2026-12-22.a-program-through-the-page.WIP.md`.
 *
 * And it runs a program that lives in the home, as a Homebrew there does, in
 * the folder the question names. See
 * `RECORD/2026-12-23.a-yes-runs-the-program-it-names.completed.md`.
 */

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const PORT = 7915
const BASE = `http://127.0.0.1:${PORT}`

const call = (name, args) => `Trying.
\`\`\`tool
${JSON.stringify({ name, arguments: args })}
\`\`\``

const CONFIG = `[provider.here]
backend = "mock"
model = "mock"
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
let made = ""

test.beforeAll(async () => {
  home = mkdtempSync(join(tmpdir(), "luu-scratch-"))
  writeFileSync(join(home, "config.toml"), CONFIG)
  made = join(realpathSync(home), "made-by-the-call")
  outside = realpathSync(mkdtempSync(join(homedir(), ".luu-outside-")))
  const touch = call("run_command", { argv: ["touch", made] })
  const there = call("run_command", { argv: ["touch", "x"], cwd: outside })
  // In a folder of the home that is on PATH and that no list names.
  const program = join(outside, "luu-elsewhere")
  writeFileSync(program, "#!/bin/sh\necho ran in \"$(pwd)\"\n")
  chmodSync(program, 0o755)
  const elsewhere = call("run_command", { argv: ["luu-elsewhere"], cwd: "scripts" })
  server = spawn(
    binary(),
    [
      "serve", "--bind", `127.0.0.1:${PORT}`, "--provider", "here", "--no-store",
      "--mock-delay-ms", "0",
      ...[touch, there, elsewhere].flatMap(reply => ["--mock-reply", reply, "--mock-reply", "Done."]),
    ],
    { cwd: root, env: { ...process.env, LUU_HOME: home, PATH: `${outside}${delimiter}${process.env.PATH}` }, stdio: "pipe" },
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
    body: "{}",
  })
  if (!started.ok) throw new Error(`no session: ${await started.text()}`)
})

test.afterAll(async () => {
  server?.kill()
  if (home) rmSync(home, { recursive: true, force: true })
  if (outside) rmSync(outside, { recursive: true, force: true })
})

test("a yes keeps the draft's scratch, and a refusal after it is nobody's no", async ({ page }) => {
  await page.goto(BASE)
  const folder = page.locator("dialog.modal").first()
  await folder.locator('button:has-text("Use this folder")').click()
  // Closing, it moves the focus, and text typed in that instant goes nowhere.
  await expect(folder).toBeHidden()
  const say = async text => {
    await page.locator(".composer input").fill(text)
    await page.locator('.composer button[type="submit"]').click()
  }

  await say("make it")
  const question = page.locator(".chat .question")
  await question.getByText("Apply to session").click()
  await question.getByRole("button", { name: "Allow", exact: true }).click()
  const first = page.locator("article.assistant .call").first()
  await expect(first.locator(".status")).toHaveText("allowed for the session")
  expect(existsSync(made)).toBe(true)

  await say("make the other")
  const second = page.locator("article.assistant .call").nth(1)
  await expect(second.locator(".status")).toHaveText("denied")
  await second.locator(".name").click()
  await expect(second).toContainText("no rule grants read")
  await expect(second).not.toContainText("by you")
  expect(existsSync(join(outside, "x"))).toBe(false)

  await say("run the one in the home")
  await expect(question).toContainText("in scripts")
  await question.getByRole("button", { name: "Allow", exact: true }).click()
  const third = page.locator("article.assistant .call").nth(2)
  await expect(third.locator(".status")).toHaveText("allowed once")
  await third.locator(".name").click()
  await expect(third).toContainText(`ran in ${join(root, "scripts")}`)
})
