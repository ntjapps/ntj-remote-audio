# ntj-remote-audio

Rust program that sends audio only, peer to peer on a local network, at very low bandwidth. Volunteers use it live, for hours.
Read `docs/handover.md` first. Keep it and `README.md` true.

## Rules

- **An audible dropout is the worst failure.** Never show a working link when no sound arrives.
- This repository is public. No private names, addresses, host names, local paths or secrets in files, commits or logs.
- No NDI SDK or ProPresenter code or files.
- Audio callbacks do not allocate, lock, log, touch files or panic.
- Never set `RUSTFLAGS`: it replaces `.cargo/config.toml`.
- Every `unsafe` block has a `SAFETY` comment. Text for the user is short, plain English.

## Git and builds

- `main` is the default branch, `dev` the integration branch. Branch off `dev`, squash into `dev`. `dev` goes to `main` only when the
  owner says so. Tags only when asked.
- `build.yml` on GitHub Actions is the main run. It is manual-only (`workflow_dispatch`); add no other trigger. Start it only as
  "GitHub Actions costs money" below allows, then: `gh workflow run build.yml --ref <branch>`.
- Before a commit: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## GitHub Actions costs money

- **Which CI does what (owner rule, 2026-12-30).** macOS and iOS builds: Codemagic (`codemagic.yaml`). macOS and iOS tests, and Windows tests and builds: CircleCI (`.circleci/config.yml`). Linux jobs: Blacksmith runners, never with sticky disks (billed storage). In a PUBLIC repository the main run stays on GitHub Actions with GitHub-hosted runners, Linux included, because those are free there; its Codemagic and CircleCI files are the second option. Everything is started by hand only: no push, pull request, tag or schedule trigger, and in CircleCI the `target` parameter defaults to `none`, which runs nothing.
- **Never start a GitHub Actions run unless the owner asks for that specific run** after being told the workflow, the runners, about
  how many minutes and whether they are billed (this repository is public: GitHub-hosted runners are free). This includes re-runs,
  and it applies to subagents too. Never suggest a GitHub Actions run as a fallback when something else fails: say what could not be
  built or checked.
- Here: GitHub Actions (`build.yml`, Linux and Windows) is the main run. CircleCI (`target` = `windows`, Windows Server 2025 as in
  `build.yml`) is the second option and costs CircleCI credits. There is no macOS build yet, so no `codemagic.yaml` and no macOS test
  job; add both with the macOS target.
