# Biner

**From Xcode to App Store Connect, one reviewable plan.**

Biner is a Rust CLI for native iOS teams on macOS. It connects simulator builds, visual QA, and App Store delivery so you can trace the archive you upload back to the screens you reviewed.

```sh
biner ship --project ./Orchard --plan --json
```

For a configured app, this previews the delivery stages without building, uploading, or submitting anything.

## What makes it useful

- **Catch setup issues early.** `biner doctor` checks your Mac and project without opening Xcode or booting a simulator.
- **See what changed.** `biner qa` compares simulator screenshots pixel by pixel against approved designs and can bind QA evidence to a specific archive.
- **Pick up where you stopped.** `biner ship` saves checkpoints so you can pause for visual review and resume the same run. Uploading a build and submitting it for review require distinct approvals.

## Try it locally

From the repository root on macOS, with stable Rust and Cargo (edition 2024):

```sh
cd biner-cli
cargo build --locked --release
./target/release/biner doctor
```

[Installation & command reference](biner-cli/README.md) · [Plans & approvals](biner-cli/README.md#plans-and-approvals) · [Workflow guide](biner-cli/docs/workflow-integration.md)
