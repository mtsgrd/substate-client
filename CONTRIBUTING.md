# Contributing to Substate

Bug reports and ideas are welcome as
[issues](https://github.com/substate-dev/substate-client/issues). For a bug, include
`substate --version`, your system, and the commands that show it, in a
throwaway repository where you can. Leave out tokens, login codes and private
paths.

Substate is developed in another repository, and each release is exported here
as one commit. A pull request can't be merged here directly, so open an issue
before you write a large change.

## Build and test

You need Git, macOS on Apple Silicon or Linux on x86-64, and the Rust version
named in [Cargo.toml](Cargo.toml).

```sh
cargo build -p substate-client
TMPDIR=/tmp cargo test --workspace
```

The short `TMPDIR` keeps the local socket's path under the system's limit.

To try your build without touching an installed Substate, give it a home of
its own:

```sh
export PATH="$PWD/target/debug:$PATH"
export SUBSTATE_HOME="$(mktemp -d /tmp/substate.XXXXXX)"
```

Run `substate daemon stop` when you are done.
