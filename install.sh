#!/bin/sh
# curl -fsSL https://substate.dev/install | sh
# Optional: sh -s -- --skills --login
# SUBSTATE_INSTALL_DIR defaults to ~/.local/bin. Set SUBSTATE_VERSION to pin a release.
set -eu

fail() { printf 'Substate install failed. %s\n' "$*" >&2; exit 1; }
fetch() {
    curl -q --proto '=https' --proto-redir '=https' --fail --silent --show-error \
        --location --retry 2 --connect-timeout 15 --output "$2" "$1"
}
checksum() {
    if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1"
    else sha256sum "$1"; fi
}

confirm_start() {
    echo 'Sessions run locally unless the CLI is paired with a workspace.'
    printf 'Start watching this checkout and discover workflows? [y/N] '
    if ! read -r answer; then printf '\n'; return 1; fi
    case "$answer" in [Yy]|[Yy][Ee][Ss]) return 0 ;; *) return 1 ;; esac
}

offer_start() {
    if [ "$(git rev-parse --is-inside-work-tree 2>/dev/null)" != true ]; then
        if ! command -v git >/dev/null 2>&1; then
            echo 'Install Git first. No Substate session was started.'
        else
            echo 'No Git checkout found here. No Substate session was started.'
        fi
        echo 'To continue, replace the example path with your Git checkout.'
        echo '  cd /path/to/your/repo'
    # In curl | sh, stdin carries the script. Read the answer from the terminal.
    elif [ -t 1 ] && [ -z "${CI:-}" ] && confirm_start 2>/dev/null </dev/tty; then
        "$1" start </dev/null
        "$1" discover </dev/null
        return
    else
        echo 'To start later, run'
    fi
    echo '  substate start && substate discover'
}

main() {
    skills=no
    login=no
    version_only=no
    for option in "$@"; do
        case "$option" in
            --skills) skills=yes ;;
            --login) login=yes ;;
            --print-version) version_only=yes ;;
            --help) echo 'Usage: sh install.sh [--skills] [--login]'; return ;;
            *) fail "Unknown option $option" ;;
        esac
    done
    case "$(uname -sm)" in
        'Darwin arm64') platform=darwin-arm64 ;;
        'Linux x86_64') platform=linux-x86_64 ;;
        *) fail 'Use macOS on Apple Silicon or Linux on x86-64.' ;;
    esac
    dir=${SUBSTATE_INSTALL_DIR:-"$HOME/.local/bin"}
    case "$dir" in /*) ;; *) fail 'Choose an absolute SUBSTATE_INSTALL_DIR.' ;; esac
    dest=$dir/substate
    if [ -L "$dest" ] || { [ -e "$dest" ] && [ ! -f "$dest" ]; }; then
        fail "Refusing to replace $dest. Update it with its package manager."
    fi
    mkdir -p "$dir"
    tmp=$(mktemp -d "$dir/.substate.XXXXXXXX")
    trap 'rm -rf "${tmp:?}"' EXIT
    trap 'exit 1' HUP INT TERM
    releases=https://github.com/mtsgrd/substate-client/releases
    version=${SUBSTATE_VERSION:-}
    if [ -z "$version" ]; then
        fetch "$releases/latest/download/VERSION" "$tmp/version"
        version=$(cat "$tmp/version")
    fi
    case "$version" in ''|*[!0-9.]*) fail 'Invalid release version.' ;; esac
    printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail 'Use a version such as 0.1.0.'
    if [ "$version_only" = yes ]; then
        printf '%s\n' "$version"
        return
    fi
    name=substate-client-$version-$platform.tar.gz
    url=$releases/download/v$version/$name
    fetch "$url.sha256" "$tmp/expected"
    fetch "$url" "$tmp/$name"
    actual=$(cd "$tmp" && checksum "$name")
    [ "$actual" = "$(cat "$tmp/expected")" ] || fail 'Archive checksum mismatch.'
    tar -xzf "$tmp/$name" -C "$tmp" substate/bin/substate
    file=$tmp/substate/bin/substate
    [ -f "$file" ] && [ ! -L "$file" ] || fail 'Missing executable.'
    chmod 755 "$file"
    if [ "$platform" = darwin-arm64 ]; then
        /usr/bin/codesign --verify --strict -R='anchor apple generic and identifier "dev.substate.cli" and certificate leaf[subject.OU] = "7754LSCV7X"' "$file"
    fi
    [ "$("$file" --version)" = "substate $version" ] || fail 'Client version mismatch.'
    if [ -f "$dest" ]; then
        if ! cmp -s "$file" "$dest"; then
            # Preserve the running binary and active listeners until the user switches.
            if [ -e "$dest.next" ] || [ -L "$dest.next" ]; then fail "Check $dest.next before retrying."; fi
            ln "$file" "$dest.next"
            printf 'Staged Substate %s at %s.next. Your current client is still active.\n' "$version" "$dest"
            echo 'Follow https://github.com/mtsgrd/substate-client/blob/main/INSTALL.md#upgrade-or-roll-back before using new options.'
            return
        fi
    else
        ln "$file" "$dest"
    fi
    printf 'Substate %s is installed at %s\n' "$version" "$dest"
    case ":${PATH:-}:" in
        *:"$dir":*) ;;
        *)
            if [ "$dir" = "${HOME:-}/.local/bin" ]; then
                echo 'For future commands, add Substate to your PATH with'
                echo '  export PATH="$HOME/.local/bin:$PATH"'
            else
                printf 'Add %s to PATH before running substate.\n' "$dir"
            fi ;;
    esac
    if [ "$skills" = yes ]; then "$dest" skills install; fi
    if [ "$login" = yes ]; then "$dest" login
    elif [ "$skills" = no ]; then offer_start "$dest"
    else echo 'In a Git worktree, run substate login to connect your account.'; fi
}

main "$@"
