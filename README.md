# Substate client and protocol

Substate tells coding sessions when their work overlaps. Run a session per
Git worktree. If both sessions touch the same lines, one gets a suggestion
to continue and the other to yield. This is advice. Neither editor is locked.

## Get started

On macOS (Apple Silicon) or Linux (x86-64), open a terminal in your
Git worktree. Hosted use sends limited [usage counts](INSTALL.md#product-analytics)
by default. Set `export SUBSTATE_ANALYTICS=0` before login to opt out.

```sh
curl -fsSL https://substate.dev/install | sh
export PATH="$HOME/.local/bin:$PATH"
substate login
```

Approve the matching code at [Substate](https://substate.dev/app).
Then run `substate start --session login` and `substate wait --session login`.
Keep the terminal open and repeat the wait after each alert.
Try a [second worktree](INSTALL.md#first-two-worktrees) to see an overlap.
To add another repository, run `substate login` there and confirm a match
or create a new repository in the browser. Linked worktrees share one pairing. [Review the installer](install.sh) or choose a
[release archive](https://github.com/mtsgrd/substate-client/releases/latest).
See [the installation guide](INSTALL.md) for private defaults, optional
skills, updates and removal.

## Source layout

This repository contains three Rust crates.

- [Client](crates/client/src/main.rs) provides the CLI and its local daemon.
- [Observer](crates/observation/src/lib.rs) reads Git state and watches files.
- [Protocol](crates/protocol/src/lib.rs) defines shared types. Start with
  [versioned frames](crates/protocol/src/wire.rs) and their
  [example exchanges](tests/fixtures/v1.json).

The hosted service, its coordination engine and credentials are separate.
Live use shares repository metadata including relative paths and changed
line ranges. Treat these as sensitive. The observer reads files locally.
Use a disposable home and the login fixture to explore without connecting.

## Local development

Use macOS on Apple Silicon or Linux on x86-64, Git, a Unix shell and a Rust toolchain meeting the workspace
`rust-version`. From the extracted source directory, build the
`substate-client` package and run the workspace tests. A short temporary
directory keeps the local socket under the platform path limit.

```sh
cargo build -p substate-client
TMPDIR=/tmp cargo test --workspace
export PATH="$PWD/target/debug:$PATH"
```

Try the [offline example](INSTALL.md#try-the-client-offline) with this build.
The [shared skill](crates/client/SKILL.md) describes how to coordinate from
Codex and Claude Code. Review it before giving an agent access to a worktree.

See [installation and live use](INSTALL.md) for the separate platform
archives. Keep tokens, pairing codes, real repository paths and diagnostic
files out of bug reports. Reproduce problems with synthetic data where possible.

## Licence

The Substate client, Git observer, protocol and shared skill in this
snapshot are licensed under [Apache License 2.0](LICENSE).
See `THIRD-PARTY.txt` in the release for dependency licences.
