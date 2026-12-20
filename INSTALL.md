# Install the Substate client

Run this command in a Git checkout to install the latest release in `~/.local/bin`.

```sh
curl -fsSL https://substate.dev/install | sh
```

[Review the installer](install.sh) before running it. It verifies the
archive checksum and checks the signing identity on macOS. Add
`~/.local/bin` to your PATH if needed.

In a terminal, the installer asks whether to start watching the checkout and
discover workflows. Answer **y** to run `substate start` and `substate discover`.
Discovery shows dependencies in committed GitHub Actions workflows and package
scripts without running them. New installations run locally without an account.
Paired clients use their configured workspace. Run `substate end` to finish.

Press Enter to install only. The installer skips the prompt outside a Git
checkout, in CI or without a terminal. To start later, run
`substate start && substate discover` in a checkout.

For hosted use, follow [the pairing steps](#pair-a-worktree-with-a-personal-workspace).
Hosted use sends limited [usage counts](#product-analytics) by default.
Set `export SUBSTATE_ANALYTICS=0` before login to opt out.
No account or skill installation is required for the offline example.

To pin a release or change the destination, set `SUBSTATE_VERSION`
(for example `0.1.0`) or `SUBSTATE_INSTALL_DIR` on the **sh** command.
To opt in to skills or start login immediately, use `sh -s -- --skills`
or `sh -s -- --login` in the pipeline. An upgrade stages the new binary
as `substate.next` and leaves your running sessions alone.
See [Upgrade or roll back](#upgrade-or-roll-back) to switch versions.

## Manual downloads

Choose a [release archive](https://github.com/mtsgrd/substate-client/releases/latest) for your machine. Run `uname -sm` in a
native terminal to check the platform. You need Git for live sessions.

| Platform | `uname -sm` | Archive suffix |
| --- | --- | --- |
| macOS on Apple Silicon | `Darwin arm64` | `-darwin-arm64.tar.gz` |
| Linux x86-64 | `Linux x86_64` | `-linux-x86_64.tar.gz` |

The archive includes the CLI, its daemon, Rust sources and an offline
example. The standalone manifests specify Apache License 2.0 (`Apache-2.0`)
for the client, coordination engine, Git observer and protocol. The shared
skill uses the same licence. See `LICENSE` for details. Third-party
dependencies retain their own licences.

The separate source archive contains no executable. See `THIRD-PARTY.txt` for dependency notices.

## Verify and install

Checksums detect damage but cannot establish who built the archive. Keep
the matching `.tar.gz.sha256` file beside it. Set `ARCHIVE` to the absolute
path of the `.tar.gz` file. Run this as your normal user. It verifies the
archive, its contents and the client version. If you already have a client,
it stages `substate.next` beside it for [upgrade](#upgrade-or-roll-back).
No existing executable is overwritten.

```sh
(
  set -eu
  checksum() {
    if command -v shasum >/dev/null; then
      shasum -a 256 "$@"
    else
      sha256sum "$@"
    fi
  }
  case "$(uname -sm)" in
    "Darwin arm64") platform=darwin-arm64 ;;
    "Linux x86_64") platform=linux-x86_64 ;;
    *) echo "Unsupported platform." >&2; exit 1 ;;
  esac
  cd "$(dirname "$ARCHIVE")"
  name=$(basename "$ARCHIVE")
  case "$name" in
    substate-client-*-"$platform".tar.gz) ;;
    *) echo "Choose the archive for $platform." >&2; exit 1 ;;
  esac
  expected=$(cat "$name.sha256")
  actual=$(checksum "$name")
  if [ "$actual" != "$expected" ]; then
    echo "Archive checksum mismatch." >&2
    exit 1
  fi
  bin="$HOME/.local/bin"
  dest="$bin/substate"
  if [ -f "$dest" ] && [ ! -L "$dest" ]; then
    dest="$dest.next"
  fi
  if [ -e "$dest" ] || [ -L "$dest" ]; then
    echo "Already exists. Check $dest before retrying." >&2
    exit 1
  fi
  mkdir -p "$bin"
  unpacked=$(mktemp -d "$bin/.substate.XXXXXX")
  trap 'rm -rf "${unpacked:?}"' EXIT
  tar -xzf "$ARCHIVE" -C "$unpacked"
  cd "$unpacked/substate"
  checksum -c SHA256SUMS
  version=$(bin/substate --version)
  if [ "$name" != "substate-client-${version#substate }-$platform.tar.gz" ]; then
    echo "The client version differs from the archive name." >&2
    exit 1
  fi
  install -m 755 bin/substate "$unpacked/cli"
  ln "$unpacked/cli" "$dest"
  echo "$version at $dest"
)
```

If the output ends in `substate.next`, your old version is still active.
Follow [Upgrade or roll back](#upgrade-or-roll-back) before continuing.

After a fresh install or upgrade, add the installation directory to your
path in each terminal. Check that the selected binary is the one you
installed and that its version matches the archive filename.

```sh
export PATH="$HOME/.local/bin:$PATH"
command -v substate
substate --version
```

To test the installation, [run the offline example](#try-the-client-offline).
It needs neither a service nor an account.

## Upgrade or roll back

For a direct installation, run `substate update` from your usual shell.
If you chose a custom directory, set `SUBSTATE_INSTALL_DIR` to that same
absolute path. Keep your existing `SUBSTATE_HOME`. Use the original package
manager for a managed installation.

- **Already up to date** leaves the executable alone.
- **Installed** switches new CLI invocations to the verified release and
  prints the rollback path. A compatible daemon keeps its current version
  and listeners until its next launch. Existing watch processes pick up
  client changes when rearmed.
- **Staged** leaves the current executable in place. If a job is running,
  retry after it finishes. If compatibility cannot be confirmed, use the
  manual steps below.

The updater checks the selected home and its repository pairings. If
you run several separate homes with one installation, use the manual
procedure. Updating does not install skills or ask you to sign in again.

### Restart with agents listening

In a paired workspace, `substate daemon restart` lets registered
`substate watch` and `substate codex watch` listeners reconnect to the
same sessions. Keyed listeners keep their keys. Check `substate daemon status`
before and after. The count of waits can briefly drop while listeners reconnect.

**For the first upgrade**, listeners started with 0.4.0 or earlier still
run the old code. Let each agent rearm with the updated CLI before restarting
the daemon. Older scripts can temporarily use `substate wait` as an alias
for the one-shot listener. Use `substate watch` for new instructions.

An explicit `daemon stop` ends listeners. Local-only sessions live in
memory and are lost on restart. Start them again in their worktrees.

### Manual switch

Clients without the update command can rerun the installer to stage a
new release, or use the archive instructions below.

For a downloaded archive, run [Verify and install](#verify-and-install) first.
Confirm that the existing `~/.local/bin/substate` is the client you intend
to replace. Leave package manager installs and symlinks to their owner.
Finish running jobs and pause agent listeners. Keep the same `SUBSTATE_HOME`
and pairing. If several homes use this binary, stop the daemon in each one
with the old client before switching.

The following keeps the old binary as `substate.previous`. If a previous
backup already exists, move it somewhere safe before repeating the upgrade.

```sh
(
  set -eu
  cd "$HOME/.local/bin"
  for file in substate substate.next; do
    test -f "$file" && test -x "$file" && test ! -L "$file" || exit 1
  done
  if [ -e substate.previous ] || [ -L substate.previous ]; then
    echo "Move the existing substate.previous first." >&2
    exit 1
  fi
  ./substate.next --version
  ./substate daemon stop
  ln substate substate.previous
  mv substate.next substate
  ./substate --version
)
```

Check the offline example before resuming live work. To roll back, stop
the new daemon, move the new binary aside and rename the rollback copy
to `substate`. Use the path the updater printed or `substate.previous` for
the manual switch. This restores the executable only. Keep the original home
intact if an older client cannot read a newer checkpoint.

With the chosen version, run `substate read --session NAME` in each
registered worktree and restart its listener. The daemon starts on demand.
No new login is needed. Updating agent skills is a separate choice.

## Optional agent skills

Installing the CLI leaves Codex and Claude Code unchanged. To give detected
tools the same worktree coordination instructions, review
`crates/client/SKILL.md` in the archive and run this command once per user.

```sh
substate skills install
```

The installer looks for existing tool configuration directories.

| Tool | How Substate detects it | Skill destination |
| --- | --- | --- |
| Codex | `CODEX_HOME` or `~/.codex` | `~/.agents/skills/substate/SKILL.md` |
| Claude Code | `CLAUDE_CONFIG_DIR` or `~/.claude` | `skills/substate/SKILL.md` under that directory |

If a tool is missing, finish its setup and run the command again. After
an upgrade, run `substate skills install` again to update unchanged copies
from known earlier releases. To remove these guides, run
`substate skills uninstall` with the same tool directory settings.
Neither command needs login or starts a session. To recognise earlier
versions the CLI uses `/usr/bin/shasum` on macOS and `/usr/bin/sha256sum`
on Linux.

Each tool is handled separately. A personal or edited `SKILL.md` stays in
place and the command reports an error. Keep it, merge changes by hand,
or move it outside the skill directory before retrying. Other files stay
in place. If an old copy is unrecognised, use the matching old binary's
`skills uninstall` before installing the new guide.

## Remove the client

1. Finish running jobs. In each registered worktree run
   `substate end --session NAME` to retire the session and its listener.
   Run `substate daemon stop` for each home that used the client.
2. To disconnect the device, [revoke its access](#manage-access-and-data).
   Removing the executable alone leaves the pairing valid.
3. If you opted into agent skills, run `substate skills uninstall` while
   the CLI is still available. Keep any personal instructions you need.
4. Check `command -v substate`. For this manual install, remove
   `~/.local/bin/substate` and any staged `substate.next` or backup
   `substate.previous` you no longer need. Keep the rest of the bin directory.
5. Local credentials, checkpoints and diagnostics remain in `~/.substate`
   or the selected `SUBSTATE_HOME`. After revocation, review that private
   directory before removing any files. Keep unrelated files and other
   homes. Removing local files leaves workspace history on the service.

## Product analytics

For hosted use, Substate sends limited usage counts to PostHog EU by default.
To turn off CLI analytics, set `export SUBSTATE_ANALYTICS=0` in the shell
that runs Substate, including any shell that starts an agent. The setting
applies to each invocation without restarting the daemon. The CLI also
honours `DO_NOT_TRACK`.

- Hosted `login`, `start` and `end` report the command, whether it
  succeeded and an ID. `read` and `watch` are not reported. A machine
  paired with a personal account asks the service once for a value derived
  one way from that account and keeps it in the private home as
  `analytics-account`, so a person's installs and browsers count as one.
  Until then the ID is a random one the CLI makes once and keeps as
  `analytics-id`. Neither names an account, machine or repository, and
  the service forwards only a digest. Delete `analytics-id` to start a
  new random one. A new login replaces `analytics-account`. Clients
  before this change sent a random ID only. Local services,
  offline commands, fixtures and diagnostic reports never send analytics.
- On substate.dev, use the **Website analytics** switch under **Questions**
  or **Personal → Setup**. Turning it off saves the preference for this
  browser and removes its ID. Do Not Track and Global Privacy
  Control also disable collection. Clearing site data removes the preference.
- Website counts cover landing and dashboard loads, sign-in clicks and
  device approvals. A random ID kept in the browser's storage for
  substate.dev links its tabs and visits, so one browser counts once.
  After a sign-in, pages loaded in that browser use the account's derived
  value instead, the same one the CLI sends, and keep it after sign-out.
  Neither names an account, and clearing site data removes it.
- On the homepage and dashboard, PostHog's browser SDK also records page
  views and clicks under the same ID and the same switch. substate.dev
  serves the script itself, and the browser sends its events straight to
  PostHog EU, which therefore receives the IP address. They carry the
  page's address, which on the dashboard includes a repository's ID, the
  referring site, the browser, and the text of what was clicked, which can
  include repository and file names. The SDK never records typed values,
  sets no cookie and keeps nothing in the browser.

The relayed counts exclude account names and IDs, repository names, paths,
command arguments, error text, codes, URLs, source, prompts and
diagnostics. There is no session replay.

## Pair a worktree with a personal workspace

Run these steps once per clone. Linked Git worktrees share a pairing. If an operator already supplied a configured home, skip pairing
and use that home in each linked worktree.

1. Run `substate login` in the worktree. The client creates `~/.substate`
   privately by default. Leave the terminal open. The code expires after
   five minutes.
2. Open [the dashboard](https://substate.dev/app), sign in with GitHub and
   check the account. In **Personal → Setup**, select **Enter code**. Type the
   `XXXX-XXXX` code from your terminal into **Matching code**.
3. Check the suggested repository. Select an existing repository only when
   this checkout should coordinate with it. Otherwise create a new one.
   A local-only repository can use a short alias such as `my-project`.
4. Select **Approve login** and wait for confirmation in the terminal.
   Approve only a request you started. Never share the code. If it expires,
   start a fresh login.

Keep the machine credential private and outside Git. Login refuses to
overwrite existing credentials. To use a different home, set
`SUBSTATE_HOME` to a new absolute directory before login and use that same
setting in each terminal.

Run commands from the relevant worktree, including `daemon status` and
`daemon stop`. The client keeps the original pairing in place and routes
additional clones to private subdirectories automatically. Login can send a
short name such as `owner/repo` derived from Git. It never sends the remote
URL, local path or repository contents. The suggestion does not grant access.
The dashboard opens on an overview when you have multiple repositories.
Sessions, statuses and overlap advice stay in their repository. Personal
workspace concurrency groups span repositories. Signing in grants no
organisation access and leaves public sharing off.

## Name a task

```sh
substate start --session login --title "Fix sign-in retries"
```

The personal dashboard shows this title with the branch. Without a title it
uses the branch when available. Choose the title yourself. The client never
imports chat titles or prompts.

The client derives a short owner/repository label locally from the tracking
remote or origin. To choose a different label, or name a local repository,
add `--repository-name my-project`. Repeat the start command in that worktree
with the same session and a new label to edit it. Omitted options keep your
choice. Use `--title ""` or `--repository-name ""` to clear it. These labels
never determine access or which edits overlap.

## Manage access and data

Signing out closes the browser session. Ending a worktree session stops
that session. To remove a paired client's access, open **Personal → Setup** in the
dashboard, find it under **Devices**, choose **Revoke** and confirm.

The service receives generated session IDs, session names, repository labels, optional task titles, tracked paths and ranges, Git metadata
including commit IDs for clean paths and for the base of edited ones, and shared state you write. Keep
secrets out of those fields. Source contents, diffs, prompts and local
diagnostics stay on your machine. Workspace history can remain on the
service until deletion.

To erase a personal workspace and invalidate all its paired clients,
choose **Delete workspace**, type `DELETE` and select **Delete permanently**.
This cannot be undone. Your local files remain. For an operator-managed
workspace, contact the operator.

## First two worktrees

In the paired worktree, start a session. The repository needs a local
`main` branch or a configured remote default.

```sh
substate start --session login
```

In another terminal, start from the same directory and create a linked
worktree. If you already have one, switch to it and run just the last command.

```sh
git worktree add -b expiry ../expiry
cd ../expiry
substate start --session expiry
```

Edit the same tracked lines independently in the two worktrees. Run
`substate read --session expiry` in the second and `substate read --session login`
in the first. The first reporter gets precedence. The other can work
elsewhere. Neither edit is locked. The daemon starts automatically, watches
between waits and sleeps after 30 idle minutes without active sessions.
Keep one listener armed between tasks. It keeps sharing worktree metadata
and holds the connection open. Run `substate end --session NAME` only to
explicitly retire the session.

Personal coordination needs no GitHub App. An exact shared commit can explain
a clean path. Substate recognises ordinary cherry-picks in the last
128 local HEAD reflog entries. It looks for a unique match by author, author
date and message among up to 256 recent commits on other local branches.
With `git cherry-pick -x`, Git records the source ID directly.
In both cases Substate verifies both commits locally. Every path, mode and before-and-after
object must match. Only commit IDs leave the checkout as evidence. Missing
history, fresh edits and independent commits with identical bytes can still warn.

## Supported tools

- **Terminal and agent shells** can run `substate watch --session login` and reissue it after each wake. Use `read` for a nonblocking check.
- **Claude Code** can run the same watch as a background Bash task in its registered checkout.
- **Codex Desktop** can run one background listener per session. See the steps below.
- **GitHub App** access is optional for branch health and check results. Signing in with GitHub alone does not grant repository access.

### Codex Desktop

From a registered worktree in Desktop, run `substate codex watch --session login`
in the background. Use Desktop's `CODEX_THREAD_ID` and a Codex CLI on
`PATH` that supports `thread/turns/list` with items excluded. The watch
uses local filesystem events in `$CODEX_HOME/sessions` (by default
`~/.codex/sessions`) and turn metadata. It never reads the transcript.
If either is unavailable, use `substate read --session login` directly.

During a turn, check with `read` before editing or committing. After the
turn, the watch queues one reminder if advice is still unread. Run
`substate codex receive --session login` on that reminder, act on the
current advice and rearm the watch even after an empty read or when idle.
If you removed the queued reminder by hand, run
`substate codex dismiss --session login` before rearming. Leave an
explicitly retired session closed.

If Desktop reports an unloaded thread, leave the watcher running. It retries
on a later completed turn if there is still advice. Check immediately with
`substate read --session login`. If the watcher exits because delivery
could not be confirmed, read directly and rearm it once. A direct read
can leave a previously queued reminder empty.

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
  substate read --session login
  substate read --session expiry
  substate fixture advance
  substate read --session expiry
)
```

## Protocol

See `crates/protocol/src/wire.rs` and `tests/fixtures/v1.json` for request and response examples. The service authenticates each request and binds its session to a machine. Receivers accept additive response fields. The client confirms its cursor only after printing. An acknowledgement cannot establish that an agent followed the advice.

## Public sharing

The personal alpha does not offer public sharing. The following applies to
separately provisioned services. Sharing starts off, even on a public
repository. Both people need access to a service configured to verify each
repository against the same public GitHub upstream. You can use different
forks and organisations.

In an active worktree, open its session in the dashboard and select **Preview
public sharing**. Check the upstream, selected repository, paths and ranges.
The branch must track the verified repository. Only tracked files already
present upstream are eligible. A path or line number can reveal unpublished
work. Preview alone shares nothing with peers.

Choose **Share anonymously** or explicitly share the verified public label
offered in the preview. Only contributors who also opted in and overlap see
a signal. The default label is “Another contributor”. They see the overlapping
location and advisory order. Branch names, commit IDs, machine details,
private history, keys and file contents stay out of peer responses.

For the CLI, start with the following commands, replacing NAME with the local
session name and TICKET with the value from your preview. Add `--identify`
to the join command only if you want to show your public label.

```sh
substate public preview --session NAME
substate public join TICKET --session NAME
substate public watch --session NAME
```

Priority lasts at most two minutes. A cooldown prevents a contributor from
reclaiming the same spot by restarting. Either person can keep editing.
If the service cannot compare the ranges, neither person has priority.
Public updates are separate from regular agent wakes.

Use `substate public status --session NAME` to check the current state.
Use `mute HANDLE` or `report HANDLE` in place of `status` for a current match.
Stop sharing with `substate public leave --session NAME`. Closing the dashboard
or stopping the watch alone does not withdraw consent. Changing branches,
losing verification or reaching expiry requires a new preview and opt-in.
