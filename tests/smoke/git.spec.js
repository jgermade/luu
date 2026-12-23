// @ts-check
import { expect, test } from "@playwright/test"
import { execFileSync, spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

/**
 * The `git` tool, whole: ticked in a shell list in Settings → Policies, given
 * to a session on that list, a commit asked with its message and a push asked
 * with where it goes and what it carries — with no answer for longer than the
 * call — and the commit in the remote after the yes. The remote is a
 * repository in a temporary folder, reached by an `ssh` that is a script.
 *
 * `LUU_GIT_IMAGE=<image>` runs the session in docker, and then also checks
 * that a command there cannot write `.git`, with the tool or without. CI does not. See
 * `RECORD/2026-12-22.git-from-the-host.WIP.md`.
 */

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const PORT = process.env.LUU_GIT_IMAGE ? 7918 : 7919
const BASE = `http://127.0.0.1:${PORT}`
const IMAGE = process.env.LUU_GIT_IMAGE

const call = (name, args) => `Now.
\`\`\`tool
${JSON.stringify({ name, arguments: args })}
\`\`\``

const CONFIG = `[provider.here]
backend = "mock"
model = "mock"

[shell.tools]
allow = ["ls"]
${IMAGE ? `\n[image.worker]\nref = "${IMAGE}"\n` : ""}`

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
let dir = ""
let url = ""
const env = () => ({ ...process.env, LUU_HOME: join(dir, "home"), GIT_CONFIG_GLOBAL: join(dir, "gitconfig") })
const git = (...args) =>
  execFileSync("git", args, { cwd: join(dir, "project"), env: env(), encoding: "utf8" }).trim()

test.beforeAll(async () => {
  dir = realpathSync(mkdtempSync(join(tmpdir(), "luu-git-")))
  for (const made of ["home", "project"]) mkdirSync(join(dir, made))
  writeFileSync(join(dir, "home/config.toml"), CONFIG)
  writeFileSync(join(dir, "ssh"), '#!/bin/sh\nfor last; do :; done; exec sh -c "$last"\n', { mode: 0o755 })
  writeFileSync(join(dir, "gitconfig"),
    `[user]\n name = Ana\n email = ana@example.com\n[init]\n defaultBranch = main\n` +
    `[core]\n sshCommand = ${join(dir, "ssh")}\n[ssh]\n variant = ssh\n`)
  url = `ssh://git@host${join(dir, "remote.git")}`
  git("init", "-q", "--bare", "../remote.git")
  git("init", "-q")
  writeFileSync(join(dir, "project/a.txt"), "one\n")
  git("add", "-A")
  git("commit", "-qm", "first")
  git("remote", "add", "origin", url)
  git("push", "-q", "origin", "main")

  const replies = [
    call("write_file", { path: "a.txt", content: "two\n" }),
    call("git", { action: "commit", paths: ["a.txt"], message: "Say two\n\nOne was wrong." }),
    "Committed.",
    call("git", { action: "status" }), "Clean.",
    call("git", { action: "push" }), "Pushed.",
    call("run_command", { argv: ["sh", "-c", "echo planted > .git/hooks/post-commit"] }), "Tried.",
    call("run_command", { argv: ["sh", "-c", "echo ok > b.txt; echo planted > .git/hooks/post-commit"] }), "Tried again.",
  ]
  server = spawn(
    binary(),
    ["serve", "--bind", `127.0.0.1:${PORT}`, "--provider", "here", "--no-store", "--mock-delay-ms", "0",
      ...replies.flatMap(reply => ["--mock-reply", reply])],
    { cwd: join(dir, "project"), env: env(), stdio: "pipe" },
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
})

test.afterAll(() => {
  server?.kill("SIGTERM")
  if (dir) rmSync(dir, { recursive: true, force: true })
})

async function chooseFolder(page) {
  const picker = page.locator("dialog.modal").first()
  await picker.waitFor({ state: "visible", timeout: 5_000 }).catch(() => {})
  if (await picker.isVisible()) {
    await picker.locator('button:has-text("Use this folder")').click()
    await expect(picker).toBeHidden()
  }
}

test("a session commits and pushes from this machine, and each push is asked", async ({ page }) => {
  const errors = []
  page.on("pageerror", error => errors.push(`uncaught: ${error.message}`))
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.goto(`${BASE}/index.html`)
  await chooseFolder(page)

  // Given in the shell list, and written to the file.
  await page.click('.inspector .col-foot button[title="Settings"]')
  await page.click('.modal .rail button:has-text("Policies")')
  const list = page.locator('.list[data-list="tools"]')
  await list.getByLabel("git from this machine").check()
  await page.locator('.section-actions button:has-text("Save")').click()
  await expect
    .poll(() => readFileSync(join(dir, "home/config.toml"), "utf8"))
    .toContain("git = true")
  const started = await fetch(`${BASE}/api/sessions`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ lists: { shell: "tools" }, ...(IMAGE ? { runtime: "docker", image: IMAGE } : {}) }),
  })
  expect(started.ok, await started.text()).toBe(true)
  await page.goto(`${BASE}/index.html`)
  await chooseFolder(page)

  const composer = page.locator(".composer input")
  const say = async text => {
    await expect(composer).toBeEnabled({ timeout: 15_000 })
    await composer.fill(text)
    await page.click('.composer button[type="submit"]')
  }
  const card = page.locator(".transcript .call", { has: page.locator(".question") })
  const allow = () => card.locator('.answers button:has-text("Allow")').click()
  const calls = page.locator(".transcript .call", { has: page.locator("b.name", { hasText: /^git$/ }) })

  await say("change it and commit it")
  await expect(card).toContainText("write_file", { timeout: 30_000 })
  await allow()
  await expect(card.locator(".why")).toContainText("Let git commit here?")
  await expect(card.locator(".question pre")).toHaveText("Say two\n\nOne was wrong.")
  await expect(card.locator(".answers button")).toHaveText(["Allow", "Deny", "Always in this project"])
  if (process.env.LUU_SHOTS) await page.screenshot({ path: join(process.env.LUU_SHOTS, "commit.png") })
  await allow()
  await expect(page.locator(".transcript")).toContainText("Committed.")
  expect(git("log", "-1", "--format=%an %s")).toBe("Ana Say two")
  expect(git("status", "--short", "--untracked-files=no")).toBe("")

  // A read is not asked: it is a command with nothing to write.
  await say("status?")
  await expect(page.locator(".transcript")).toContainText("Clean.")
  await calls.nth(1).locator(".head").click()
  await expect(calls.nth(1)).toContainText("## main")

  await say("push it")
  await expect(card.locator(".why")).toContainText("Let git push?")
  await expect(card.locator(".why")).toContainText(url)
  await expect(card.locator(".why")).toContainText("Say two")
  await expect(card.locator(".answers button")).toHaveText(["Allow", "Deny"])
  await expect(card.locator(".session")).toHaveCount(0)
  if (process.env.LUU_SHOTS) await page.screenshot({ path: join(process.env.LUU_SHOTS, "push.png") })
  expect(git("ls-remote", "origin", "main")).not.toContain(git("rev-parse", "HEAD"))
  await allow()
  await expect(page.locator(".transcript")).toContainText("Pushed.")
  expect(git("ls-remote", "origin", "main")).toContain(git("rev-parse", "HEAD"))

  if (IMAGE) {
    await say("plant a hook")
    const tried = page.locator(".transcript .call", { hasText: "run_command" })
    // Asked, and allowed: the folder is writable to it, and `.git` is not.
    await allow()
    await expect(page.locator(".transcript")).toContainText("Tried.")
    await tried.locator(".head").click()
    await expect(tried).toContainText("Read-only file system")
    expect(existsSync(join(dir, "project/.git/hooks/post-commit"))).toBe(false)

    // And in a session with no list at all, which has no `git` tool.
    const bare = await fetch(`${BASE}/api/sessions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ runtime: "docker", image: IMAGE }),
    })
    expect(bare.ok, await bare.text()).toBe(true)
    await page.goto(`${BASE}/index.html`)
    await chooseFolder(page)
    await say("plant it here")
    await allow()
    await expect(page.locator(".transcript")).toContainText("Tried again.")
    await tried.locator(".head").click()
    await expect(tried).toContainText("Read-only file system")
    expect(readFileSync(join(dir, "project/b.txt"), "utf8")).toBe("ok\n")
    expect(existsSync(join(dir, "project/.git/hooks/post-commit"))).toBe(false)
  }
  expect(errors).toEqual([])
})
