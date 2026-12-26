# Install the Substate client

Run this in a Git checkout. It installs the latest release in `~/.local/bin`.

```sh
curl -fsSL https://substate.dev/install | sh
```

[Review the installer](install.sh) first. It checks the archive's checksum
and signature (the signing identity on macOS, OpenSSL 3 on Linux, which it
warns about if missing). Add `~/.local/bin` to your `PATH` if needed.

In a terminal, the installer offers to start a session and discover your
workflows. Press Enter to install only. Add `-s -- --skills` or
`-s -- --login` after `sh` to install the agent skill or sign in straight
away. Set `SUBSTATE_VERSION` or `SUBSTATE_INSTALL_DIR` on `sh` to pin a
release or change the directory. Then
[pair your worktree](https://substate.dev/docs#onboarding-pair-a-worktree-with-a-personal-workspace).

## Agent skills

The skill tells Codex and Claude Code when to read, set and watch. Install
it once per user, and again after an upgrade:

```sh
substate skills install
```

It finds each tool by `CODEX_HOME` or `~/.codex` and by `CLAUDE_CONFIG_DIR`
or `~/.claude`, and writes `skills/substate-before-coding/SKILL.md` there (Codex:
`~/.agents/skills/substate-before-coding/SKILL.md`). It replaces the skill's
former name, `substate`. A skill you edited stays in place and the command
reports it. `substate skills uninstall` removes the skill.

Agents often skip a skill nothing points them to. To have every session use
Substate, add this line to your own instructions, `~/.claude/CLAUDE.md` for
Claude Code or `~/.codex/AGENTS.md` for Codex:

```text
Several agents work at once in my Git repositories, coordinated with Substate. Follow the substate-before-coding skill before you start coding in one.
```

`substate track` offers it once, where neither file mentions Substate.

## Upgrade or roll back

Substate updates itself, unless Homebrew or Nix installed it. The service
tells paired computers when a release is out, and `substate start` looks for
one on GitHub at most three times a day, on local-only installs too. It
installs only a newer release that carries our signature, once no
`substate run` job is running, and keeps the version before as
`substate.previous`. Then it restarts the paired daemons, whose listeners
reconnect, and brings an installed skill up to date unless you edited it. A
local-only daemon runs on, since its sessions live in its memory.

`substate update --auto off` stops that on this computer, `--auto on` starts
it again and `--auto` alone says which it is.

To update by hand, run `substate update` with the same `SUBSTATE_HOME` you installed with. It
replaces the copy you ran, wherever it is installed, with the verified
release and prints the path to roll back to, or stages the release as
`substate.next` if a job is running. Set `SUBSTATE_INSTALL_DIR` to update a
copy in another folder. A Homebrew or Nix copy is updated by that tool.

Then run `substate daemon restart`. Paired listeners reconnect to the same
sessions. A paired listener whose daemon crashes starts it again, once;
after `substate daemon stop` it exits and prints the command to listen again. Local-only sessions live in memory and must be started again.
`substate wait` is no longer accepted: use `substate watch`.

Version numbers restarted at 0.1.0 on 23 December 2026. A client installed
before then can have a higher number, such as 0.8.0, and `substate update`
tells it that it is up to date. Replace it once: run `substate daemon stop`,
move the `substate` executable aside, run the installer again, then start
your listeners again. The service no longer serves clients that have
`substate wait` instead of `substate watch`.

To roll back, run `substate update --auto off` so that the release doesn't
come back, stop the daemon and put `substate.previous`, or the path the
update printed, back as `substate`.

## Manual downloads

Choose a [release archive](https://github.com/substate-dev/substate-client/releases/latest)
for your machine. Check with `uname -sm`.

| Platform | `uname -sm` | Archive suffix |
| --- | --- | --- |
| macOS on Apple Silicon | `Darwin arm64` | `-darwin-arm64.tar.gz` |
| Linux x86-64 | `Linux x86_64` | `-linux-x86_64.tar.gz` |

The archive holds the CLI, its daemon and the Rust sources, under
Apache-2.0. `THIRD-PARTY.txt` lists dependency licences. Keep the
`.tar.gz.sha256` file beside the archive, check it, then install the CLI:

```sh
shasum -a 256 -c substate-client-*.tar.gz.sha256
tar -xzf substate-client-*.tar.gz
install -m 755 substate/bin/substate ~/.local/bin/substate
```

On Linux, use `sha256sum -c` for the first line.

## Remove the client

1. In each worktree, run `substate end --session NAME`, then
   `substate daemon stop`.
2. [Revoke the device](https://substate.dev/docs#onboarding-disconnect-a-computer)
   on the dashboard. Deleting the executable leaves its pairing valid.
3. Run `substate skills uninstall` if you installed the skill.
4. Delete `~/.local/bin/substate` and any `substate.next` or
   `substate.previous`. Your credentials and checkpoints stay in
   `~/.substate` until you remove them.

## Product analytics

Hosted `login`, `start` and `end` report the command name and whether it
succeeded, with an ID that names no account, machine or repository. Local
sessions report nothing. To turn it off, set `export SUBSTATE_ANALYTICS=0` in
the shell that runs Substate or your agent; `DO_NOT_TRACK` works too.
The service itself counts a new account and the first time it reaches each
step of setup, under the same ID. That setting doesn't turn those off.
The [privacy page](https://substate.dev/privacy) covers the website.
