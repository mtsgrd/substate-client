# Substate client and protocol

Substate tells coding sessions when their work overlaps. Run a session per
Git worktree. If both sessions touch the same lines, one gets a suggestion
to continue and the other to yield. This is advice. Neither editor is locked.

## Get started locally

On macOS (Apple Silicon) or Linux (x86-64), open a terminal in your
Git worktree. Hosted use sends limited [usage counts](INSTALL.md#product-analytics)
by default. Set `export SUBSTATE_ANALYTICS=0` before login to opt out.

```sh
curl -fsSL https://substate.dev/install | sh
```

Answer **y** to start a session and discover workflows. Press Enter to
install only. To start later, add `~/.local/bin` to your PATH if needed
and run `substate start && substate discover` in a Git checkout.

Without a pairing, session state stays in memory on your machine.
Run `substate start` in another linked worktree to detect overlapping
edits. Discovery reads committed GitHub Actions workflows and
root package scripts without executing them. Review the suggested keys
before running `substate discover --check` to read results from your
workspace. Add `--watch --json` to follow changes from an agent or tool.

## Connect a hosted workspace

Run `substate daemon stop` before switching from local mode. This clears
local sessions and in-memory state. Then run `substate login`.

Approve the matching code at [Substate](https://substate.dev/app).
Then run `substate start --session login` and `substate watch --session login`.
Keep the terminal open and repeat the watch after each alert.
Try a [second worktree](INSTALL.md#first-two-worktrees) to see an overlap.
To add another repository, run `substate login` there and confirm a match
or create a new repository in the browser. Linked worktrees share one pairing. [Review the installer](install.sh) or choose a
[release archive](https://github.com/mtsgrd/substate-client/releases/latest).
See [the installation guide](INSTALL.md) for private defaults, optional
skills, updates and removal.

## Source layout

This repository contains four Rust crates.

- [Client](crates/client/src/main.rs) provides the CLI and its local daemon.
- [Coordination](crates/coordination/src/lib.rs) supplies the in-memory
  service and overlap rules for the local daemon.
- [Observer](crates/observation/src/lib.rs) reads Git state and watches files.
- [Protocol](crates/protocol/src/lib.rs) defines shared types. Start with
  [versioned frames](crates/protocol/src/wire.rs) and their
  [example exchanges](tests/fixtures/v1.json).

The hosted server and its credentials are separate.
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

The [shared skill](crates/client/SKILL.md) describes how to coordinate from
Codex and Claude Code. Review it before giving an agent access to a worktree.

See [installation and live use](INSTALL.md) for the separate platform
archives. Keep tokens, pairing codes, real repository paths and diagnostic
files out of bug reports. Reproduce problems with synthetic data where possible.

## Try the client offline

Run the fixture in a subshell so your live configuration stays unchanged.
The first read should advise continuing and the second should report that
another session has precedence. The last read should advise resuming.

```sh
(
  set -e
  SUBSTATE_HOME=$(mktemp -d /tmp/substate.XXXXXX)
  export SUBSTATE_HOME SUBSTATE_FIXTURE=login
  trap 'substate daemon stop' EXIT
  substate start --session login
  substate start --session billing
  substate start --session expiry
  for i in 1 2 3; do substate fixture advance; done
  substate watch --now --session login
  substate watch --now --session expiry
  substate fixture advance
  substate watch --now --session expiry
)
```

## Licence

The standalone manifests specify [Apache License 2.0](LICENSE) for the
client, coordination engine, Git observer and protocol. The shared skill
uses the same licence.
See `THIRD-PARTY.txt` in the release for dependency licences.
