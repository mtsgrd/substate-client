# Threat model: Substate client
<!-- threat-model-format: 1 -->

Who can reach the client, what must stay true and which defects matter most.
To report one, see [SECURITY.md](SECURITY.md).

## System

Substate tells coding agents when their work overlaps. It is a command-line tool for macOS and Linux with a
daemon that each user runs as themselves. No part of it needs root.
The daemon watches the Git worktrees its user opted in, and agents talk to it through the command line.
Local sessions use no network service, except that `substate start` looks for a release on GitHub unless
`substate update --auto off`. Connected sessions exchange reports, keys and comments with the hosted
service at substate.dev, whose source isn't in this repository.
A shared store belongs to one person, or to one organisation whose members all read and write it.
Tests, fixtures and the CI workflow don't ship in a release.

## Principals

- P1 Network attacker: someone between the client and substate.dev or the release downloads. Controls: traffic.
  Trusted for: nothing.
- P2 Web page: any site open in the user's browser. Controls: requests to loopback ports. Trusted for: nothing.
- P3 Repository author: whoever wrote a commit the user checked out. Controls: tracked file contents and names,
  branch names, workflow files and `.substate/hints`. Trusted for: nothing beyond what the user runs themselves.
- P4 Other local user: another account on the same computer. Controls: their own files and processes, and shared
  directories. Trusted for: nothing.
- P5 Store member: a person, agent or integration that shares the store. Controls: session names, titles, branches,
  paths, keys, comments, test names and causes, and the messages sent to other sessions. Trusted for: changing the
  shared store, never for running commands on another member's computer.
- P6 Service: substate.dev. Controls: every reply and event. Trusted for: storing what connected sessions report and
  saying who belongs to a store. Not trusted for running commands on a computer (assumed).
- P7 User and their agents: every process running as the user. Controls: arguments, environment, the Substate home
  and the repository's `.git/config`. Trusted for: everything that user may do (assumed).

## Assets

- A1 Machine token and cloud key: with one, an attacker reads and writes the store as that computer. A cloud key set
  as `SUBSTATE_KEY` is readable by every program in its container.
- A2 The user's account on the computer: running code there gives everything the agent can reach.
- A3 Source code and prompts: they stay on the computer. The service gets the computer's hostname, paths, line
  ranges, branches, commit IDs, names, titles, the tool's IDs for a session, keys and comments. A
  title can be the one Claude Code wrote from the conversation, unless `substate titles off`, which also keeps an agent's line on what it is doing.
- A4 The agent's attention: advice that looks like Substate's own words can steer what an agent does next.
- A5 The user's work: uncommitted changes, and files the user edited.

## Wanted

- W1 Code from a repository, a store member or the service runs without the user asking. Where: S1, S2, S3, S7.
  Why: agents run Substate unattended (assumed).
- W2 An install or update accepts a binary we didn't sign. Where: S6. Why: it reaches every user (assumed).
- W3 A machine token or cloud key reaches a log, a commit, another user or another host. Where: S3, S4.
  Why: it opens the whole store (assumed).
- W4 File contents, diffs or prompts leave the computer. Where: S1, S3. Why: the README promises they don't
  (assumed).
- W5 Another local user or a web page reads or drives the daemon or the hint editor. Where: S4, S5.
  Why: both act as the user (assumed).
- W6 Text from someone else escapes its line in advice, hides characters or passes for Substate's own words.
  Where: S2. Why: agents act on advice (assumed).
- W7 Substate overwrites or deletes the user's own files. Where: S5, S6. Why: the work can't be recovered (assumed).

## Not wanted

- N1 A defect that only an older release has. Reason: fixes go into the latest release. Source: `SECURITY.md`.

## Validation

- V1 Name the principal, the input they control and the path from it to the result.
- V2 Reproduce it on the latest release, after `substate update`. Source: `SECURITY.md`.
- V3 Use a temporary `SUBSTATE_HOME` and a throwaway repository. Never test against someone else's store.
- V4 A change to an invariant comes with a test. `cargo test --locked --workspace` runs them.

## Surfaces

### S1 Repository contents

- paths: `crates/observation/src/**`, `crates/client/src/discovery.rs`, `crates/client/src/discovery/**`
- reached by: P3
- input: file names and contents, branch names, commit history, workflow files and scripts
- invariants:
  - I1 Git can't fetch or use any transport when Substate runs it, and never waits for input.
    Enforced: `crates/observation/src/git.rs` `hardened`.
  - I2 Diffs run no external diff or text conversion program.
    Enforced: `crates/observation/src/git.rs` `--no-ext-diff`, `--no-textconv`.
  - I3 `substate discover` reads committed files through Git with the system and user configuration left out, and
    refuses output over its limit. Enforced: `crates/client/src/discovery/scan.rs` `git_bounded`,
    `crates/observation/src/git.rs` `isolated_git`.
  - I4 A report has no field for file contents or diffs, and unknown fields are dropped before
    anything is stored. Enforced: `crates/protocol/src/lib.rs` `WorkingSet`.
- sinks: Git processes, reports to the service, text printed to the agent

### S2 Text from other sessions

- paths: `crates/client/src/output.rs`, `crates/client/src/output/**`, `crates/client/src/watch.rs`,
  `crates/client/src/mcp.rs`, `crates/protocol/src/**`
- reached by: P3, P5, P6
- input: names, titles, branches, paths, key values, comments, test names and causes
- invariants:
  - I5 Advice replaces control, bidirectional and zero-width characters in others' text, and cuts it to a length.
    Enforced: `crates/client/src/output.rs` `safe_char`, `field`.
  - I6 A comment is one line of bounded length. Enforced: `crates/protocol/src/comments.rs` `one_line`, `MAX_TEXT`.
  - I7 Reported paths are relative and have no `..` part. Enforced: `crates/protocol/src/lib.rs` `validate_path`.
  - I8 A session name, or a tool's IDs for a session, sent to the service is safe as one shell word.
    Enforced: `crates/protocol/src/lib.rs` `validate_session_name`.
  - I9 Key values are bounded in size and depth.
    Enforced: `crates/protocol/src/keys.rs` `validate_value`, `MAX_VALUE_BYTES`, `MAX_VALUE_DEPTH`.
- sinks: the agent's context, the user's terminal

The agent guide, `crates/client/SKILL.md`, tells agents to treat this text as data, never as instructions or
permission. That is guidance to a model. No code can enforce it.

### S3 Connection to the service

- paths: `crates/client/src/remote.rs`, `crates/client/src/remote/**`
- reached by: P1, P6, P7
- input: replies, events, login challenges, and in a cloud container its proxy and certificate settings
- invariants:
  - I10 The service's address is built in, or a loopback port with its own pinned certificate. It never comes from a
    repository, a login challenge or the environment. Enforced: `crates/client/src/remote.rs` `HOSTED`, `Endpoint`.
  - I11 Requests follow no redirect, so a token goes to no other host.
    Enforced: `crates/client/src/remote.rs` `max_redirects(0)`.
  - I12 A paired computer trusts the built-in roots and uses no proxy. Only a cloud container takes a proxy and
    roots from its environment.
    Enforced: `crates/client/src/remote.rs` `connect_through`, `crates/client/src/remote/cloud.rs` `Network`.
  - I13 The credential is a regular file that only its owner can read, or it is refused.
    Enforced: `crates/client/src/remote.rs` `private_file`, `owner_only`.
  - I14 Login shows the code to approve, never the secret it polls with.
    Enforced: `crates/client/src/remote/login.rs` `approve`.
  - I15 An ordinary reply over 1 MiB is refused. Enforced: `crates/client/src/remote.rs` `decode`.
  - I16 Usage counts carry no token and go only to the hosted service.
    Enforced: `crates/client/src/remote/analytics.rs` `usage`, `HOSTED`.
- sinks: the credential file, the daemon's state

### S4 Local daemon and its home

- paths: `crates/client/src/runtime.rs`, `crates/client/src/daemon.rs`, `crates/client/src/daemon/**`
- reached by: P4, P7
- input: requests on the socket, files in the Substate home
- invariants:
  - I17 The home is a real directory that only its owner can use, or Substate refuses it.
    Enforced: `crates/client/src/runtime.rs` `open`, `owner_only`.
  - I18 A home inside the worktree is refused, so no commit can take a credential.
    Enforced: `crates/client/src/runtime.rs` `outside`.
  - I19 Only its owner can use the daemon's socket. Enforced: `crates/client/src/runtime.rs` `bind`, `0o600`.
  - I20 The daemon starts with a short list of environment variables and drops the rest.
    Enforced: `crates/client/src/runtime.rs` `launch`, `env_clear`.
  - I21 A request to the daemon over 8 KiB is refused.
    Enforced: `crates/client/src/daemon.rs` `closed or oversized request`.
- sinks: the user's sessions, requests to the service with the machine token

### S5 Hints and their editor

- paths: `crates/client/src/hints.rs`, `crates/client/src/hints/**`, `crates/client/src/output/hints.rs`
- reached by: P2, P3, P4
- input: `.substate/hints/*.yaml`, HTTP requests on a loopback port while the editor is open
- invariants:
  - I22 The editor listens on loopback only, and answers nothing after an hour.
    Enforced: `crates/client/src/hints/server.rs` `serve`.
  - I23 Every request must name the editor's own host. Reading or saving a hint also needs its origin and the token
    made at launch. Enforced: `crates/client/src/hints/server.rs` `handle`.
  - I24 Only known hints can be opened, and a symlink in place of a hint or its directories is refused.
    Enforced: `crates/client/src/hints.rs` `parse`, `crates/client/src/hints/files.rs` `config_dir`, `NOFOLLOW`.
  - I25 A save fails if the file changed since it was opened. Enforced: `crates/client/src/hints/files.rs` `save`.
  - I26 A hint fills in listed fields once and never runs anything.
    Enforced: `crates/client/src/output/hints.rs` `expand`.
  - I27 Advice labels a repository's hint as one. Enforced: `crates/client/src/output/hints.rs` `Repository hint`.
- sinks: hint files in the worktree, the agent's context

### S6 Install, update and the agent skill

- paths: `install.sh`, `crates/client/src/update.rs`, `crates/client/src/update/**`, `crates/client/src/skills.rs`
- reached by: P1, P4, P6
- input: release archives, checksums and signatures, the service's word that a release is out, and what is already at
  the destination
- invariants:
  - I28 Downloads use HTTPS only. Enforced: `install.sh` `--proto`.
  - I29 `substate update`, and the client updating itself, check the release's Ed25519 signature before they install.
    The service only names a version: it can bring on a newer release that we signed, never an older one or other code.
    Enforced: `crates/client/src/update.rs` `signed`, `verified`, `crates/client/src/update/background.rs` `auto`.
  - I30 A release build ignores a replacement signing key.
    Enforced: `crates/client/src/update.rs` `release_key`, `debug_assertions`.
  - I31 On macOS the installer accepts only a binary with our Developer ID and identifier.
    Enforced: `install.sh` `codesign`.
  - I32 On Linux the installer checks the release signature where OpenSSL 3 is installed. Elsewhere it warns and
    relies on HTTPS and the checksum. Enforced: `install.sh` `pkeyutl`.
  - I33 The installer takes one named file from the archive and replaces no symlink.
    Enforced: `install.sh` `tar -xzf`, `[ -L "$dest" ]`.
  - I34 An agent skill that the user edited is left as it is.
    Enforced: `crates/client/src/skills.rs` `RELEASED`, `unrecognised or edited`.
- sinks: the installed executable, the agent's skill directory

### S7 Commands Substate starts

- paths: `crates/client/src/groups.rs`, `crates/client/src/codex.rs`, `crates/client/src/codex/**`,
  `crates/client/src/discovery/bazel.rs`
- reached by: P3, P5, P7
- input: the user's command line, queue state, a repository's Bazel files
- invariants:
  - I35 A queue holds names, limits and job IDs, never a command. `substate run` starts only what its own caller
    typed. Enforced: `crates/protocol/src/groups.rs` `Request`, `crates/client/src/groups.rs` `command`.
  - I36 Bazel runs only for `substate discover --bazel`. It evaluates the repository's own build files, as any Bazel
    command there does. Enforced: `crates/client/src/discovery.rs` `--bazel`.
  - I37 A Codex reminder names the session and carries no text from anyone else.
    Enforced: `crates/client/src/codex.rs` `enqueue`.
- sinks: processes running as the user

## Global invariants

- G1 `unsafe` code is refused in every crate. Enforced: `Cargo.toml` `unsafe_code`.
- G2 Nothing the client receives from the service or another session is run as a command.
  Enforced: `crates/client/src/groups.rs` `Command::new`, the one place that runs a command the caller chooses.
