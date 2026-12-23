# Biner

Biner is an agent-first Rust CLI for iOS and Web development on macOS. The agent discusses choices with the owner. Biner reports workspace state, runs explicit commands and records evidence.

```sh
biner capabilities --json
biner next --project ./Orchard --json
```

Check the installed commands first. `next` recommends a step without starting it. For [sprint work](biner-cli/docs/workspace.md), check the returned root, blockers and `implementation_authorized` before editing. Delivery requires its own plan and approvals:

```sh
biner ship --project ./Orchard --plan --json
```

For a configured app, this previews the delivery stages without building, uploading, or submitting anything.

## Commands

| Task | `biner` commands | What you can do |
| --- | --- | --- |
| Workspace | `next` `workspace` `sprint` `task` `rules` | Inspect progress, resolve scope and record verified work. |
| Product and design | `discover` `prompts` `import` `refs` `design` `quality` | Review research, select references and check design evidence. |
| Project setup | `doctor` `init` `scaffold` | Check your Mac, initialize a project, or generate a SwiftUI foundation. |
| Configuration | `config` `version` `setup` | Validate settings, align app versions, and connect services. |
| Development | `build` `run` `watch` | Build for the simulator, launch the app, and relaunch on changes. |
| Simulator | `sim` `ui` `screenshot` | Change device settings, tap through flows, and capture screens. |
| Testing | `test` `qa` | Run unit and UI tests, compare screenshots pixel by pixel, and bind QA evidence to an archive. |
| Diagnostics | `logs` `diagnose` `profile` | Stream app logs, explain a failed run, and compare timings. |
| Storefront | `localization` `assets` `metadata` | Check language coverage, package screenshots, and update store listings. |
| Website | `deploy` | Build and deploy an Astro site to Cloudflare. |
| Distribution | `archive` `release` | Verify a signed archive, export an IPA, or deliver a build to App Store Connect. |
| End-to-end delivery | `ship` | Plan delivery, pause for visual review, and resume the same run. App Review submission requires separate approval. |
| Monitoring | `status` `metrics` `portfolio` | Check delivery status, inspect app metrics, and compare apps. |
| App Store research | `aso` | Research keywords and plan which ones to track. |
| Discovery | `capabilities` `guide` | Inspect the installed CLI and find the relevant project workflow step. |
| Maintenance | `git` `clean` `update` | Land a reviewed branch, prune old build logs, or update Biner. |

Run `biner <command> --help` for options and subcommands.

## Try it locally

From the repository root on macOS, with stable Rust and Cargo (edition 2024):

```sh
cd biner-cli
cargo build --locked --release
./target/release/biner doctor
```

[Installation & command reference](biner-cli/README.md) · [Plans & approvals](biner-cli/README.md#plans-and-approvals) · [Workflow guide](biner-cli/docs/workflow-integration.md)

## License

The Biner CLI and its documentation in `biner-cli/` are available under the [MIT License](LICENSE). That license does not cover studio templates in `templates/` or other material outside `biner-cli/`. Third-party dependencies retain their own licenses.
