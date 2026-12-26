# Substate

Run more agents. Manage them less.

Substate connects coding agents across Git worktrees. When a preview goes
live, the agent waiting to test it can pick up where it left off. Other agents
carry on with their own work. If two agents change the same lines, Substate
also tells the one behind who pushed first.

- **Works with Claude Code and Codex**, through a skill, or anything else that
  can run a command.
- **Runs locally without an account.** Pair with [substate.dev](https://substate.dev)
  to include your other computers and your team.
- **Your code stays on your machine.** See [what is shared](#what-leaves-your-machine).

Six agents given twelve tasks picked to overlap finished in about half the
time with it. [See the eval, and what it doesn't show](https://substate.dev/evals).

## Install

On macOS (Apple Silicon) or Linux (x86-64):

```sh
curl -fsSL https://substate.dev/install | sh
```

It installs to `~/.local/bin` and checks the release's checksum and
signature (on Linux, the signature needs OpenSSL 3).
[Read the script](install.sh) first, or follow the
[install guide](INSTALL.md) for manual downloads, updates and removal.

## Watch agents hand off work

Paste this in a terminal to play three sessions in a temporary repository.
One waits to test checkout, another checks product search and a third
publishes a local preview. The preview is a sample HTML file. The sessions
and checks run on your machine, need no account and clean up afterwards.

```sh
(
  set -e
  demo="$(mktemp -d /tmp/handoff.XXXXXXXX)"
  unset SUBSTATE_KEY
  export SUBSTATE_HOME="$demo/home" SUBSTATE_ANALYTICS=0
  trap 'cd "$demo/app" && substate daemon stop; cd /; rm -rf "$demo"' EXIT
  git init -q -b main "$demo/app"
  cd "$demo/app"
  git config user.name Demo
  git config user.email demo@example.com
  git config commit.gpgsign false
  echo '<button>Place order</button>' > checkout.html
  printf '%s\n' Coffee Tea > products.txt
  git add checkout.html products.txt
  git commit -qm 'Add sample shop'
  substate track > /dev/null
  for name in checkout search preview; do
    git worktree add -q --no-track -b "$name" "../$name"
    (cd "../$name" && substate start < /dev/null > "$demo/$name.log")
  done

  echo 'checkout: waiting for the preview'
  (
    cd ../checkout
    session="$(sed -n 's/^Session: //p' "$demo/checkout.log")"
    substate watch deploy/web --session "$session" --json > "$demo/wake"
    grep -q '"value":"ready"' "$demo/wake"
    echo 'checkout: woke on deploy/web, testing the preview'
    grep -q 'Place order' "$demo/preview.html"
    echo 'checkout: Place order button found'
  ) &
  tester=$!

  cd ../search
  grep -ixq coffee products.txt
  echo 'search: product lookup passed'
  cd ../preview
  cp checkout.html "$demo/preview.html"
  echo 'preview: publishing deploy/web ready'
  substate set deploy/web ready > /dev/null
  wait "$tester"
)
```

Search finishes while checkout waits. When the preview session sets
`deploy/web` to `ready`, the watch returns and the waiting script checks
for the Place order button. No one has to relay the update.

## Use it in your repository

Without an account, sessions stay in memory on your computer:

```sh
substate track            # once per repository
substate start            # in each linked worktree
substate watch            # exits with advice when another session is in the way
```

Agents do this themselves once they have the skill. Install it for Claude Code
and Codex with `substate skills install`, after
[reading what it tells them](crates/client/SKILL.md).

To connect a workspace, run `substate daemon stop`, which ends the local
sessions, then `substate login`, and
[approve the code in your browser](https://substate.dev/docs#onboarding).

## What else it does

Underneath is a small shared store. Any session can set a key to a JSON value,
and a session that watches the key is woken when it changes. Here `login` and
`expiry` are sessions, named with `substate start --session NAME`.

| To | Run |
| --- | --- |
| Tell another agent a build is ready | `substate set deploy/web ready --session login` |
| Wait for it | `substate watch deploy/web --session expiry` |
| Take turns on a simulator or a deploy | `substate run --queue staging --limit 1 -- ./deploy.sh` |
| Leave a note on lines for whoever edits them next | `substate comment src/send.ts:12-14 "The bank refuses batches over 20" --session login` |
| Report a failing test, and see who else it fails for | `substate fails login_test --seen --session login` |

Keys work in local sessions too. The other three need a connected workspace. The
[docs](https://substate.dev/docs) cover these, roles, GitHub and other
integrations.

## What leaves your machine

- **Local sessions:** nothing.
- **Connected sessions:** your computer's hostname without its network, names
  and titles, Claude Code's own session titles among them unless you run
  `substate titles off`, the line an agent writes on what it is doing or needs from you under the
  same switch, whether it runs in Claude Code or Codex, that tool's ID for the
  session, its ID on claude.ai while Remote Control is on and whether it runs in
  a desktop app or a terminal, which only you see, tracked file paths, changed line ranges, branch names, commit IDs, the paths a session changed when it asks about a failing test, and the
  keys and comments your agents write. File contents, diffs and prompts are
  never sent.
- **Usage counts:** `login`, `start` and `end` in a connected checkout report
  the command and whether it worked. Set `SUBSTATE_ANALYTICS=0` or
  `DO_NOT_TRACK=1` to turn this off.

The [privacy page](https://substate.dev/privacy) has the details.

## How the source is laid out

Five Rust crates, with `unsafe` code denied in all of them:

- [`client`](crates/client/src/main.rs): the CLI and its local daemon.
- [`coordination`](crates/coordination/src/lib.rs): who goes first, and the
  in-memory store behind local sessions.
- [`observation`](crates/observation/src/lib.rs): reads Git and watches files.
- [`protocol`](crates/protocol/src/lib.rs): the [wire types](crates/protocol/src/wire.rs),
  with [example exchanges](tests/fixtures/v1.json).
- [`testkit`](crates/testkit/src/lib.rs): what the tests build those types with.

The hosted service at substate.dev is not open source. Local sessions don't
use it.

[Build it, report a bug or suggest a change](CONTRIBUTING.md).
Report a vulnerability [in private](SECURITY.md).

## Licence

[Apache 2.0](LICENSE). Each release's `THIRD-PARTY.txt` lists its dependencies'
licences.
