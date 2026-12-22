# Standalone Web projects

Biner 0.23 supports standalone Web workspaces and the Web side of a mixed workspace. No Apple account, Xcode project or simulator is needed. The examples require the new workflow-capable binary, not an older installed release.

```sh
biner init --platform web --name Example --project ./example --execute
cd example
biner doctor --json
biner web dev start --timeout 900
```

From another terminal, in the same workspace:

```sh
biner web dev status --json
biner web dev stop
biner web logs --operation dev --tail 40
```

The server runs in the foreground until stopped, cancelled or timed out. Biner checks HTTP readiness on the configured loopback address; a port occupied before startup is not accepted as Biner's server. `dev stop` requests cleanup from the owning Biner process and does not kill other servers. Use `biner run` for the same foreground start operation.

In a standalone adopted workspace, `doctor`, `build`, `run`, `test`, `qa`, `screenshot`, `logs` and `deploy` automatically select Web. In a mixed workspace either use `biner web <operation>` or select `biner <operation> --target web`. Select `--target ios` for the native versions. Operations such as `archive`, `release` and `ship` are not Web commands. Legacy iOS workspaces still use the original CLI syntax and reports.

## Configure the project

A new workspace starts with this editable `biner.web.json`. Adoption of a project that already has package metadata or a lockfile starts at `{"schema":1}`, so Biner detects its manager and framework without imposing Astro or pnpm.

```json
{
  "schema": 1,
  "framework": "astro",
  "package_manager": "pnpm",
  "dev": { "ready_url": "http://127.0.0.1:4321/" },
  "integrations": []
}
```

- `directory` is `.` by default. To work on a Web app in a mixed project, set it to a root-relative directory such as `apps/site`.
- `framework` is descriptive. Biner also detects Astro and Next.js from package dependencies. The same command contract is available to other frameworks.
- `package_manager` can be `npm`, `pnpm`, `yarn` or `bun`. It must agree with `package.json` and lockfiles. Biner never installs dependencies. Only include lockfiles for the selected manager.
- `commands` overrides individual operations with `{ "executable": "tool", "args": ["arg1", "arg2"] }`. Use an executable on your absolute `PATH`, an external absolute path, or a reviewed, non-linked `./relative-executable` in the Web directory. Arguments are passed separately, not interpolated through a Biner shell. Package scripts and explicitly configured commands still execute project code; review them before running. They do not inherit account tokens or arbitrary shell environment variables. Keep development credentials in your normal private project tooling and keep them out of output, fixtures and Git.
- Without an override, Biner chooses the first declared package script in each row:

  | Web operation | Script names in order |
  | --- | --- |
  | `run`, `dev start` | `dev`, `start` |
  | `build` | `build` |
  | `test` | `test:unit`, `test` |
  | `qa` | `qa`, `test:e2e`, `e2e` |
  | `screenshot` | `screenshot` |

- `dev.ready_url` accepts local HTTP at `127.0.0.1`, with an explicit port of at least 1024, and a path without a query or fragment. Configure your server to bind that address and port. When a URL is not declared, Biner uses port 4321 for Astro and 3000 otherwise.
- `integrations` accepts `supabase`, `cloudflare-r2`, `dodo-payments`, `sentry` and `posthog`. Listings are declarations only. Doctor does not authenticate, provision resources or report a declared integration as verified.

### Minimal Astro / TypeScript / Playwright example

In a new Web workspace, create a private package and install the selected dependencies yourself. Check in the lockfile. Add these package scripts:

```json
{
  "private": true,
  "scripts": {
    "dev": "astro dev --host 127.0.0.1 --port 4321",
    "build": "astro build",
    "test:unit": "node --test tests/unit.test.mjs",
    "qa": "playwright test"
  }
}
```

```sh
pnpm add astro
pnpm add -D typescript @playwright/test
mkdir -p src/pages tests
```

Create `src/pages/index.astro`:

```astro
---
import { heading } from '../title.mjs';
const title: string = heading('  Example Web  ');
---
<!doctype html>
<html lang="en">
  <head><meta charset="utf-8"><title>{title}</title></head>
  <body><main><h1>{title}</h1><p>Your workspace is ready.</p></main></body>
</html>
<style>
  main { max-width: 42rem; margin: 4rem auto; padding: 0 1rem; }
</style>
```

Create `src/title.mjs` and its unit check:
 
```js
// src/title.mjs
export function heading(name) {
  return name?.trim() || 'Example Web';
}
```

```js
// tests/unit.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { heading } from '../src/title.mjs';
test('heading trims a product name and recovers from empty input', () => {
  assert.equal(heading('  Example Web  '), 'Example Web');
  assert.equal(heading('   '), 'Example Web');
});
```

Create a custom not-found page for a Worker release:

```astro
<!-- src/pages/404.astro -->
<!doctype html>
<html lang="en">
  <head><meta charset="utf-8"><title>Page not found</title></head>
  <body><main><h1>Page not found</h1><a href="/">Return home</a></main></body>
</html>
```

For a browser check, install Chrome by your usual approved process and use a local Playwright configuration:

```ts
// playwright.config.ts
import { defineConfig } from '@playwright/test';
export default defineConfig({
  testMatch: 'browser.spec.ts',
  use: { channel: 'chrome', baseURL: 'http://127.0.0.1:4321/' },
  webServer: {
    command: 'pnpm exec astro preview --host 127.0.0.1 --port 4321',
    url: 'http://127.0.0.1:4321/',
    reuseExistingServer: false
  }
});
```

```ts
// tests/browser.spec.ts
import { expect, test } from '@playwright/test';
test('home page renders', async ({ page }) => {
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Example Web' })).toBeVisible();
});
```

```sh
biner build --target web
biner test --target web
biner qa --target web --json
```

QA runs the unit script if declared and then the browser script. A failed unit check stops before browser QA. To capture the running page, start the dev server in a separate terminal and run:

```sh
biner screenshot --target web --output docs/design/evidence/home.png
```

With no screenshot override or package script, Biner invokes an installed project Playwright CLI with Chrome. A custom screenshot command must accept `{url}` and `{output}` as separate argument entries (Biner substitutes a loopback URL and an isolated output path). A package screenshot script receives those same arguments in that order. The reported artifact must be a valid bounded PNG and Biner never overwrites the requested output. Reserve `docs/design/evidence/` for QA reports and captures; these are not treated as Web build inputs.

## Static Cloudflare Workers delivery

This adapter uploads **static assets** only. It does not deploy SSR, arbitrary Worker JavaScript, bindings, Pages, or other hosts. Biner uses the same verified `cf` runtime and scoped Cloudflare read-back as the existing attached-site delivery path. A deployment declares the artifact directory and explicit account, zone, Worker, domain, and compatibility date. Preview and production may be configured separately; if both are configured, they need different Workers and custom domains. Preview is a separate Worker, not an ephemeral alias or a percentage of production traffic.

Add a `deployment` object to `biner.web.json` and replace the illustrative account and zone identifiers with the approved target. The `production` object uses the same fields; omitting it keeps that deployment unavailable.

```json
{
  "adapter": "cloudflare-workers",
  "output": "dist",
  "runtime_directory": "tooling/cloudflare",
  "verify_routes": ["/"],
  "preview": {
    "account_id": "11111111111111111111111111111111",
    "zone_id": "22222222222222222222222222222222",
    "zone": "example.test",
    "worker": "example-preview",
    "domain": "preview.example.test",
    "compatibility_date": "2026-01-01"
  }
}
```

The runtime directory is relative to the Web directory, defaulting to the Web directory itself. Restore the reviewed pinned runtime before requesting authenticated planning. Put these direct exact dependencies in the runtime package, using a separate package and lockfile from the app when appropriate:
 
```json
{
  "private": true,
  "dependencies": {
    "cf": "1.1.0",
    "@cloudflare/config": "1.1.1",
    "@cloudflare/build-output-utils": "1.0.2",
    "zod": "4.6.6"
  },
  "overrides": { "@cloudflare/config": { "zod": "4.6.6" } }
}
```

For this npm runtime package, create and review the lockfile with `npm install --ignore-scripts` and restore with `npm ci --ignore-scripts`. These are explicit setup actions; Biner never installs anything. Biner checks the exact installed package contents against registry pins and copies only the allowed runtime plus validated output into private staging. The credentialed command never runs app build hooks and does not inherit an untrusted app config. Static output needs `index.html`, `404.html`, and HTML for any additional checked routes. This adapter requires the expected trusted Node/npm tooling and a scoped `CLOUDFLARE_API_TOKEN`; use your credential manager, never put a token in `biner.web.json` or a command argument.

```sh
biner web build
biner web qa
biner deploy --target web --environment preview --plan --json
biner deploy --target web --environment preview --plan --auth --json
# After reviewing the exact target, state and digest:
biner deploy --target web --environment preview --execute --approve SHA256 --json
biner deploy --target web --environment preview --read-back --json
```

Without `--auth`, the plan is local (`state: "local_plan"`) and issues no approval digest or account calls. Authenticated planning reads the exact remote account, zone and previous Worker state and returns an `approval_digest` only when the local build and QA are fresh. Replace `SHA256` with that digest. Execution must revalidate the same build, QA and target, then run a dry run before persisting the upload intent. A changed source, artifact, configuration, sprint or remote state requires fresh checks and a new plan. When a sprint is active, execution also requires a Web sprint in the release phase with the applicable workflow approvals.

The state `uploaded_pending_https` confirms the Worker version but not public availability. `live_verified` requires the expected Cloudflare deployment and matching HTTPS page and 404 content. If a write was attempted but the result is unresolved, use `--read-back` against the unchanged target; Biner never blindly retries an upload. If the provider still cannot confirm the exact version, keep the action held and reconcile with the owner before attempting another deployment. Never treat a successful local QA or a plan as published.

## Evidence, holds and recovery

Web reports contain `schema`, `operation`, `platform` on local checks, and `failed` on completed checks with a failing outcome. Build, test, QA and screenshot results include a local `log` path, an `exit_code` where available and `log_truncated`; raw child output is never inserted into JSON. `logs --tail N` shows bounded private log text in plain mode on explicit request. Avoid sending project diagnostics or private captures to external tools. Exit `1` means a check failed; exit `3` means a prerequisite or safety gate blocked the requested action. Inspect the report rather than inferring publication from the exit status.

By default, Web QA is project-local and does not advance any sprint. To record the command result in a sprint, save its report under `docs/design/evidence/`, use its actual exit status, and advance only after verifying the result. A failed run stays in QA. Review the fix that failed, rebuild if inputs changed, run QA again, and submit the new evidence. Holding or closing the sprint does not invoke deployment:

```sh
biner sprint hold 001-web
biner sprint resume 001-web
biner sprint complete 001-web --outcome 'Closed without deployment'
biner sprint new 002-web --goal 'Next increment' --task 'Verify the next change'
```
