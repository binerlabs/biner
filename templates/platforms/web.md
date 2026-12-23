# Web · Biner Universal Workflow v1.1

Use this with the [shared sprint loop](../indiehacker.md). It applies to a standalone Web product or the independent Web side of Mixed. A native app's attached Astro marketing/support site stays under [iOS](ios.md), Step 09. Do not deploy the same site through both adapters. Never require Apple credentials, an iOS simulator, native product briefs or App Store steps for Web.

## Product and project

- For discovery, use `biner discover` where supported and continue in the same conversation. Separate dated facts, assumptions and proposed tests. STOP ends the run; TEST limits work to the agreed experiment; only owner-approved BUILD proceeds to product development. Reuse approved decisions or reviewed imports instead of redoing discovery.
- Preview `biner init --platform web --name "$NAME" --plan` in the selected folder. For Mixed use `--platform mixed` and preserve the real native project. After authorized review use `--execute` instead of `--plan` with identical inputs. Do not overwrite existing decisions, scripts or rules.
- Review `biner.web.json`, the configured directory, package scripts, lockfile, framework, scoped requirements and service bindings. Respect the detected package manager. Run `biner doctor --target web --json` when supported. Tool presence does not prove readiness. A missing service blocks only its consumers; no deployment, paid integration or dependency installation is implied.

## UI design research (Mobbin)

- Before designing the sample, identify open decisions about new or intentionally redesigned pages, components, flows and recovery states. Reuse inspected evidence on resume and research only remaining gaps during revisions or expansion. Skip Mobbin setup and searches for work covered by an approved design, routine implementation, bug fixes and QA.
- In OMP, check Mobbin MCP access and use it when connected and relevant. Follow the installed Mobbin guidance for search or redesign without duplicating its research. Search one target at a time: `search_screens` for Web app screens or components and `search_flows` for journeys, both with `platform: "web"`; `search_sections` for website sections such as a hero or pricing table, without `platform`.
- For important decisions, seek examples from at least three products. Inspect actual images, including relevant flow steps missing from previews. In the existing design notes, link viewed examples by product or site name to their `mobbin_url` and explain what to adapt. Use Mobbin for usability and independent visual references for art direction. Keep the design original and distinguish research from pinned inputs.
- Report partial coverage or unavailable images. Retry a transient failure once, never a refusal. If access is unavailable, continue independent work and pause only decisions that depend on the missing evidence. Ask before changing the research approach, paying for access or writing to external collections.

## Design and implementation

For a visual sprint, follow the shared sample and final design reviews. Include responsive layout, keyboard and focus behavior, accessibility, content and recovery paths in the affected surfaces. Work from real editable designs and original or licensed assets. A nonvisual fix needs regression evidence, not a design cycle. Use the current brief and declared Web directory. Review scripts before execution; do not pass credentials through command output.

## QA and delivery

- Use supported `biner build`, `biner test` and `biner qa` against the intended inputs. In Mixed add `--target web` to each shared command. For unsupported operations use the project's reviewed checks and report gaps. A missing check is not a pass.
- Inspect the running product in Chrome at the relevant viewport sizes and locales. Exercise the core action, errors and recovery. Capture real runtime evidence. Resolve visual defects, run the applicable real `quality` reviews and record sprint QA and review. Hold delivery if the candidate, inputs or evidence change.
- Close locally without deployment when appropriate. For a requested deployment preview the configured Cloudflare Workers action, account, environment, routes, build and exact fresh digest. Obtain explicit approval for that digest before execution. Read back the result and verify routes. Distinguish preview, production and observed availability. On an uncertain result reconcile the existing deployment before retrying. Do not use native `archive`, `release` or `ship` for Web.
