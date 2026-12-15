// @ts-check
import { expect, test } from "@playwright/test"

/**
 * The styleguide on Pages: `/luu/styleguide/` hands over to the default
 * theme's demo at `/luu/theme/default/`, the path the app serves it at, and
 * the demo mounts there with every file it asks for found under `/luu/`. The
 * demo itself — its sections, its switches, its index — is `theme.spec.js`'s,
 * against a live server; this is only whether it survives the move to a
 * static host under a prefix. See
 * `RECORD/2026-12-15.the-styleguide-on-pages.completed.md`.
 */

/** Console errors and warnings, uncaught exceptions, and any request that
 * failed or left `/luu/`. */
function watch(page) {
  const problems = []
  page.on("console", message => {
    if (message.type() === "error" || message.type() === "warning") {
      problems.push(`${message.type()}: ${message.text()}`)
    }
  })
  page.on("pageerror", error => problems.push(`uncaught: ${error.message}`))
  page.on("requestfailed", request => problems.push(`failed: ${request.url()}`))
  page.on("response", response => {
    const { pathname } = new URL(response.url())
    if (!pathname.startsWith("/luu/")) problems.push(`outside /luu/: ${response.url()}`)
    else if (response.status() >= 400) problems.push(`${response.status()}: ${response.url()}`)
  })
  return problems
}

test("the styleguide lands on the theme's demo, and it mounts", async ({ page }) => {
  const problems = watch(page)
  await page.goto("/luu/styleguide/")
  await expect(page).toHaveURL("/luu/theme/default/")

  // Mounted: the demo is fetched at runtime, so a wrong path is an empty page.
  await expect(page.locator("#modals-title")).toContainText("Modals")
  const ids = await page.locator(".index a").evaluateAll(links => links.map(a => a.hash.slice(1)))
  expect(ids.length).toBeGreaterThan(0)
  for (const id of ids) await expect(page.locator(`section#${id}`)).toHaveCount(1)
  // The tokens were read back from the CSS, so `tokens.css` was found.
  await expect(page.locator(".swatch").first().locator(".value")).not.toBeEmpty()
  // `../../logo.svg`, the one image that climbs out of the theme's folder.
  const logo = page.locator(".top .brand img")
  await expect(logo).toBeVisible()
  expect(await logo.evaluate(img => img instanceof HTMLImageElement && img.naturalWidth > 0)).toBe(true)
  // `files.svg`, the sprite the File icons section draws from.
  await expect(page.locator("#files svg use").first()).toBeAttached()

  expect(problems, `the page reported: ${problems.join(" | ")}`).toEqual([])
})

test("the landing links the styleguide, in its header and its foot", async ({ page }) => {
  const problems = watch(page)
  // The header's link is there from 720px; below that only the foot has it.
  await page.setViewportSize({ width: 720, height: 800 })
  await page.goto("/luu/")
  await page.locator("nav.main").getByRole("link", { name: "Styleguide" }).click()
  await expect(page).toHaveURL("/luu/theme/default/")
  await expect(page.locator("#modals-title")).toContainText("Modals")

  await page.setViewportSize({ width: 375, height: 800 })
  await page.goto("/luu/")
  await expect(page.locator("nav.main").getByRole("link", { name: "Styleguide" })).toBeHidden()
  await page.locator("footer").getByRole("link", { name: "Styleguide" }).click()
  await expect(page).toHaveURL("/luu/theme/default/")

  expect(problems, `the page reported: ${problems.join(" | ")}`).toEqual([])
})

test("a section's anchor survives the redirect", async ({ page }) => {
  const problems = watch(page)
  await page.goto("/luu/styleguide/#tabs")
  await expect(page).toHaveURL("/luu/theme/default/#tabs")
  await expect(page.locator("section#tabs")).toBeInViewport()
  expect(problems, `the page reported: ${problems.join(" | ")}`).toEqual([])
})
