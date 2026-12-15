// @ts-check
import { defineConfig, devices } from "@playwright/test"

/**
 * The Pages tree, `_site/`, as GitHub Pages serves it: under `/luu/`, not at a
 * root. `playwright.config.js` serves `site/` at its own root, where a path
 * that climbs one level too far, or one that starts with `/`, still lands on
 * something; here it does not. `.tmp/pages/luu` is a link to `_site`, so the
 * tree is served as it was assembled and nothing is copied.
 *
 * See `RECORD/2026-12-15.the-styleguide-on-pages.completed.md`.
 */
export default defineConfig({
  testDir: ".",
  testMatch: "pages.spec.js",
  timeout: 30_000,
  // A smoke test that passes on the second attempt is a smoke test that failed.
  retries: 0,
  reporter: process.env.CI ? "github" : "list",
  use: {
    baseURL: "http://127.0.0.1:4174",
    trace: "retain-on-failure",
  },
  webServer: {
    command:
      "mkdir -p ../../.tmp/pages && ln -sfn ../../_site ../../.tmp/pages/luu && " +
      "python3 -m http.server 4174 --bind 127.0.0.1 --directory ../../.tmp/pages",
    url: "http://127.0.0.1:4174/luu/index.html",
    reuseExistingServer: !process.env.CI,
    stdout: "ignore",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
})
