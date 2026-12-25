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
- `build.yml` is manual-only (`workflow_dispatch`); add no other trigger. Run: `gh workflow run build.yml --ref <branch>`.
- Before a commit: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
