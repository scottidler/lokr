# shellcheck shell=bash
# Shared helpers for the lokr scenario scripts. A scenario sources this file, calls `sandbox`,
# then drives the `lokr` binary in `$LOKR_BIN_DIR` (built here when unset) step by step.
# Scenarios assert on files, hashes and exit codes. The journey scripts also pin the exact lines a
# person reads (`ok`, `failed`, `has`): they are the bar for done of a user-visible feature.

set -euo pipefail
set -E

SC_NAME=$(basename "${BASH_SOURCE[1]:-$0}" .sh)
SC_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Fixture passwords. They go to lokr on stdin only, never in argv, and `no_plaintext` greps the
# logs for every one of them.
P='scenario-pw-P-3b9f17c2'
Q='scenario-pw-Q-81d4e6a0'
R='scenario-pw-R-c7205e9d'
WRONG='scenario-pw-wrong-5a6e33f1'
SC_PASSWORDS=("$P" "$Q" "$R" "$WRONG")

W=
DAEMON_PID=
LOGIND_PID=

fail() {
    echo "FAIL [$SC_NAME] $*" >&2
    exit 1
}

step() {
    echo "--- [$SC_NAME] $*"
}

# A failed command outside an assertion: name it and the scenario line that led to it.
on_err() {
    local rc=$1 command=$2 frame where=""
    for ((frame = 1; frame < ${#BASH_SOURCE[@]}; frame++)); do
        where+=" $(basename "${BASH_SOURCE[$frame]}"):${BASH_LINENO[$((frame - 1))]}"
    done
    echo "FAIL [$SC_NAME] $command exited $rc at$where" >&2
}
trap 'on_err "$?" "$BASH_COMMAND"' ERR

# The binaries under test. `otto scenarios` builds them and exports LOKR_BIN_DIR; a script run
# alone builds them the same way, into their own target dir, so a parallel `cargo test` never
# swaps a test-seams build under a running scenario. The fake logind (LOKR_FAKE_LOGIND) is the
# `fake-logind` example, built in a cargo invocation and target dir of its own: an example builds
# with the dev-dependencies, which would turn on lokr-daemon/test-seams in the bins.
bins() {
    local repo target
    if [ -z "${LOKR_BIN_DIR:-}" ] || [ -z "${LOKR_FAKE_LOGIND:-}" ]; then
        repo=$(cd "$SC_DIR/../../../.." && pwd)
        target=$(cargo metadata --manifest-path "$repo/Cargo.toml" --format-version 1 --no-deps | jq -r .target_directory)
    fi
    if [ -z "${LOKR_BIN_DIR:-}" ]; then
        CARGO_TARGET_DIR="$target/scenarios" cargo build --locked --quiet --manifest-path "$repo/Cargo.toml" >&2
        LOKR_BIN_DIR="$target/scenarios/debug"
    fi
    if [ -z "${LOKR_FAKE_LOGIND:-}" ]; then
        CARGO_TARGET_DIR="$target/fake-logind" cargo build --locked --quiet --manifest-path "$repo/Cargo.toml" -p lokr --example fake-logind >&2
        LOKR_FAKE_LOGIND="$target/fake-logind/debug/examples/fake-logind"
    fi
    [ -x "$LOKR_BIN_DIR/lokr" ] || fail "bins: no lokr in $LOKR_BIN_DIR"
    [ -x "$LOKR_BIN_DIR/lokr-daemon" ] || fail "bins: no lokr-daemon in $LOKR_BIN_DIR"
    [ -x "$LOKR_FAKE_LOGIND" ] || fail "bins: no fake-logind at $LOKR_FAKE_LOGIND"
    export LOKR_BIN_DIR LOKR_FAKE_LOGIND
}

cleanup() {
    local rc=$?
    stop_daemon
    stop_logind
    if [ "$rc" -ne 0 ] && [ -n "$W" ] && [ -f "$XDG_DATA_HOME/lokr/logs/lokr-daemon.log" ]; then
        echo "--- [$SC_NAME] daemon log tail" >&2
        tail -n 20 "$XDG_DATA_HOME/lokr/logs/lokr-daemon.log" >&2 || true
    fi
    if [ -n "$W" ]; then
        rm -rf "$W"
    fi
    if [ "$rc" -eq 0 ]; then
        echo "PASS [$SC_NAME]"
    fi
    exit "$rc"
}

# A private world: HOME, the XDG dirs and the cwd all live under W, so nothing reaches the
# caller's files, config (`./lokr.yml` is read from the cwd) or daemon.
sandbox() {
    command -v jq >/dev/null || fail "sandbox: jq is missing"
    bins
    W=$(mktemp -d /tmp/lokr-sc.XXXXXX)
    trap cleanup EXIT
    export HOME="$W/home"
    export XDG_CONFIG_HOME="$W/config"
    export XDG_DATA_HOME="$W/data"
    export XDG_RUNTIME_DIR="$W/run"
    export RUST_LOG=debug
    mkdir -p "$HOME" "$XDG_CONFIG_HOME/lokr" "$XDG_DATA_HOME" "$W/snap"
    mkdir -m 0700 "$XDG_RUNTIME_DIR"
    local sock="$XDG_RUNTIME_DIR/lokr/daemon.sock"
    local bytes
    bytes=$(printf '%s' "$sock" | wc -c)
    [ "$bytes" -lt 108 ] || fail "sandbox: socket path $sock is $bytes bytes, the limit is 107"
    : >"$W/sources"
    start_logind
    cd "$W"
}

# The sandbox's system bus: a private bus with the fake logind on it, never the host's, so a
# screen lock while the suite runs does not reach the scenario daemon. Driven with `logind_signal`.
start_logind() {
    "$LOKR_FAKE_LOGIND" "$W/logind.address" </dev/null >>"$W/logind.out" 2>&1 &
    LOGIND_PID=$!
    wait_for "start_logind: the fake logind wrote its address" 10 logind_ready
    DBUS_SYSTEM_BUS_ADDRESS=$(cat "$W/logind.address")
    export DBUS_SYSTEM_BUS_ADDRESS
}

logind_ready() {
    kill -0 "$LOGIND_PID" 2>/dev/null || fail "start_logind: fake-logind exited: $(cat "$W/logind.out")"
    [ -s "$W/logind.address" ]
}

# `logind_signal SIG`: USR1 sleeps and wakes, USR2 locks this uid's session, HUP locks the other
# uid's session, ALRM locks a session with no object (examples/fake-logind.rs).
logind_signal() {
    [ -n "$LOGIND_PID" ] || fail "logind_signal: no fake logind is running"
    kill "-$1" "$LOGIND_PID"
}

stop_logind() {
    [ -n "$LOGIND_PID" ] || return 0
    kill -TERM "$LOGIND_PID" 2>/dev/null || true
    wait "$LOGIND_PID" 2>/dev/null || true
    LOGIND_PID=
}

# Every call has a deadline: the client has no read timeout. LK_TIMEOUT raises it for the slow tier.
lk() {
    timeout "${LK_TIMEOUT:-30}" "$LOKR_BIN_DIR/lokr" "$@"
}

# A call that must not prompt: no stdin line, and a redirect alone would still reach the tty path.
lkn() {
    lk --password-stdin "$@" </dev/null
}

# `lk_add [--replace] ARCHIVE PATH...` with the caller's stdin. Records every source path for
# `no_plaintext`.
lk_add() {
    local arg archive=
    for arg in "$@"; do
        case "$arg" in
            --*) ;;
            *)
                if [ -z "$archive" ]; then
                    archive=$arg
                else
                    realpath -s "$arg" >>"$W/sources"
                fi
                ;;
        esac
    done
    lk --password-stdin add "$@"
}

# Record paths a watcher archives, so `no_plaintext` checks they are gone too.
sources() {
    local path
    for path in "$@"; do
        realpath -s "$path" >>"$W/sources"
    done
}

# The password lines for stdin, one per argument: `lk ... <<<"$(pw "$P" "$P")"`.
pw() {
    printf '%s\n' "$@"
}

# The exit code of a command that is expected to fail, with its output kept in $W/last.{out,err}.
rc_of() {
    local rc=0
    "$@" >"$W/last.out" 2>"$W/last.err" || rc=$?
    echo "$rc"
}

# `fails LABEL CMD...`: CMD must exit 1.
fails() {
    local label=$1 rc
    shift
    rc=$(rc_of "$@")
    [ "$rc" -eq 1 ] || fail "$label: want exit 1, got $rc; stderr: $(cat "$W/last.err")"
}

# `ok LABEL CMD...`: CMD must exit 0. Its stdout and stderr land in OUT and ERR, trailing
# newlines kept, so an exact line can be compared with `eq`.
ok() {
    local label=$1 rc
    shift
    rc=0
    "$@" >"$W/last.out" 2>"$W/last.err" || rc=$?
    [ "$rc" -eq 0 ] || fail "$label: want exit 0, got $rc; stderr: $(cat "$W/last.err")"
    captured
}

# `failed LABEL CMD...`: CMD must exit 1 with one house-shaped error (`Error: `, no eyre
# `Location:` block). OUT and ERR as `ok` sets them.
failed() {
    local label=$1
    shift
    fails "$label" "$@"
    captured
    case "$ERR" in
        "Error: "*) ;;
        *) fail "$label: stderr does not start with 'Error: ': <$ERR>" ;;
    esac
    case "$ERR" in
        *"Location:"*) fail "$label: stderr carries a Location: block: <$ERR>" ;;
    esac
}

captured() {
    OUT=$(
        cat "$W/last.out"
        printf x
    )
    OUT=${OUT%x}
    ERR=$(
        cat "$W/last.err"
        printf x
    )
    ERR=${ERR%x}
}

# `has LABEL NEEDLE HAYSTACK`: HAYSTACK contains NEEDLE.
has() {
    case "$3" in
        *"$2"*) ;;
        *) fail "has $1: <$2> is not in <$3>" ;;
    esac
}

# `lacks LABEL NEEDLE HAYSTACK`: HAYSTACK does not contain NEEDLE.
lacks() {
    case "$3" in
        *"$2"*) fail "lacks $1: <$2> is in <$3>" ;;
    esac
}

# `ends LABEL SUFFIX TEXT`: TEXT ends with SUFFIX.
ends() {
    case "$3" in
        *"$2") ;;
        *) fail "ends $1: <$3> does not end with <$2>" ;;
    esac
}

# `starts LABEL PREFIX TEXT`: TEXT starts with PREFIX.
starts() {
    case "$3" in
        "$2"*) ;;
        *) fail "starts $1: <$3> does not start with <$2>" ;;
    esac
}

# The archive's entry names in `ls` order, one per line, read with no password prompt.
names() {
    lkn ls --format json "$1" | jq -r '.entries[].name'
}

# The first watcher in `status --format json`.
watcher() {
    lk status --format json | jq -c '.watchers[0]'
}

start_daemon() {
    "$LOKR_BIN_DIR/lokr-daemon" </dev/null >>"$W/daemon.out" 2>&1 &
    DAEMON_PID=$!
    wait_for "start_daemon: the socket answers" 10 daemon_answers
}

daemon_answers() {
    kill -0 "$DAEMON_PID" 2>/dev/null || fail "start_daemon: lokr-daemon exited: $(cat "$W/daemon.out")"
    lk status --format json >/dev/null 2>&1
}

stop_daemon() {
    [ -n "$DAEMON_PID" ] || return 0
    kill -TERM "$DAEMON_PID" 2>/dev/null || true
    local deadline=$((SECONDS + 10))
    while kill -0 "$DAEMON_PID" 2>/dev/null; do
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "--- [$SC_NAME] lokr-daemon ignored SIGTERM for 10s; SIGKILL" >&2
            kill -KILL "$DAEMON_PID" 2>/dev/null || true
            break
        fi
        sleep 0.1
    done
    wait "$DAEMON_PID" 2>/dev/null || true
    DAEMON_PID=
}

# SIGTERM, as a reboot or an upgrade stops it: the daemon must exit 0 on its own within 20s.
stop_daemon_cleanly() {
    [ -n "$DAEMON_PID" ] || fail "stop_daemon_cleanly: no daemon is running"
    local rc=0
    kill -TERM "$DAEMON_PID"
    wait_for "lokr-daemon exits on SIGTERM" 20 daemon_gone
    wait "$DAEMON_PID" || rc=$?
    DAEMON_PID=
    [ "$rc" -eq 0 ] || fail "stop_daemon_cleanly: lokr-daemon exited $rc"
}

daemon_gone() {
    ! kill -0 "$DAEMON_PID" 2>/dev/null
}

restart_daemon() {
    stop_daemon
    start_daemon
}

# `wait_for LABEL SECONDS CMD...`: poll CMD until it succeeds or the deadline passes.
wait_for() {
    local label=$1 seconds=$2
    shift 2
    local deadline=$((SECONDS + seconds))
    until "$@"; do
        [ "$SECONDS" -lt "$deadline" ] || fail "wait_for $label: not true after ${seconds}s"
        sleep 0.1
    done
}

eq() {
    [ "$2" = "$3" ] || fail "eq $1: want <$2>, got <$3>"
}

sha() {
    sha256sum <"$1" | cut -d' ' -f1
}

# Sorted `relpath kind sha256` lines for every path under DIR, empty dirs included.
hash_tree() {
    (
        cd "$1"
        find . -mindepth 1 -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' path; do
            path=${path#./}
            if [ -L "$path" ]; then
                echo "$path link -"
            elif [ -d "$path" ]; then
                echo "$path dir -"
            elif [ -f "$path" ]; then
                echo "$path file $(sha "$path")"
            else
                echo "$path other -"
            fi
        done
    )
}

# `snap NAME DIR`: hash DIR into $W/snap/NAME before any lokr call touches it.
snap() {
    hash_tree "$2" >"$W/snap/$1"
}

# The sha256 a snapshot recorded for RELPATH.
snap_sha() {
    local got
    got=$(awk -v p="$2" '$(NF-1) == "file" { name = $0; sub(/ file [0-9a-f]+$/, "", name); if (name == p) print $NF }' "$W/snap/$1")
    [ -n "$got" ] || fail "snap_sha: $2 is not a file in snapshot $1"
    echo "$got"
}

# `same_tree A B`: each side is a directory, or `snap:NAME` for a snapshot taken by `snap`.
same_tree() {
    local a b
    a=$(tree_of "$1")
    b=$(tree_of "$2")
    if [ "$a" != "$b" ]; then
        echo "--- same_tree diff ($1 vs $2)" >&2
        diff <(printf '%s\n' "$a") <(printf '%s\n' "$b") >&2 || true
        fail "same_tree $1 $2: the trees differ"
    fi
}

tree_of() {
    case "$1" in
        snap:*)
            [ -f "$W/snap/${1#snap:}" ] || fail "same_tree: no snapshot ${1#snap:}"
            cat "$W/snap/${1#snap:}"
            ;;
        *)
            [ -d "$1" ] || fail "same_tree: $1 is not a directory"
            hash_tree "$1"
            ;;
    esac
}

# `ls_tree DIR [PREFIX]`: the `name kind size` lines `ls` would show for DIR's tree added under
# PREFIX (a dir's own name, as `add DIR` stores it). A dir has size `-`.
ls_tree() {
    local dir=$1 prefix=${2:-}
    (
        cd "$dir"
        if [ -n "$prefix" ]; then
            echo "$prefix dir -"
        fi
        find . -mindepth 1 -print0 | while IFS= read -r -d '' path; do
            path=${path#./}
            local name=$path
            if [ -n "$prefix" ]; then
                name="$prefix/$path"
            fi
            if [ -d "$path" ]; then
                echo "$name dir -"
            else
                echo "$name file $(stat -c %s "$path")"
            fi
        done
    ) | LC_ALL=C sort
}

# The archive's listing as sorted `name kind size` lines, read with no password prompt.
ls_lines() {
    local json
    json=$(lkn ls --format json "$1")
    [ "$(jq -r '.more // 0' <<<"$json")" = 0 ] || fail "ls_lines $1: the listing was cut"
    jq -r '.entries[] | "\(.name) \(.kind) \(.size // "-")"' <<<"$json" | LC_ALL=C sort
}

# `assert_ls ARCHIVE EXPECTED`: EXPECTED is `name kind size` lines in any order.
assert_ls() {
    local got want
    got=$(ls_lines "$1")
    want=$(printf '%s\n' "$2" | sed '/^$/d' | LC_ALL=C sort)
    if [ "$got" != "$want" ]; then
        echo "--- assert_ls diff (want vs got)" >&2
        diff <(printf '%s\n' "$want") <(printf '%s\n' "$got") >&2 || true
        fail "assert_ls $1: the listing differs"
    fi
}

# No plaintext left behind: empty checkout and staging dirs, no lokr temp or delete-staging
# file anywhere in the sandbox, every added source gone, and no fixture password in the logs.
no_plaintext() {
    local dir left
    for dir in "$XDG_RUNTIME_DIR/lokr/checkouts" "$XDG_RUNTIME_DIR/lokr/merge"; do
        if [ -d "$dir" ]; then
            left=$(find "$dir" -type f | head -n 5)
            [ -z "$left" ] || fail "no_plaintext: files left in $dir: $left"
        fi
    done
    left=$(find "$W" \( -name '*.lokr-tmp-*' -o -name '*.lokr-del-*' \) | head -n 5)
    [ -z "$left" ] || fail "no_plaintext: lokr temp files left: $left"
    local source
    while IFS= read -r source; do
        [ ! -e "$source" ] || fail "no_plaintext: added source $source still exists"
    done <"$W/sources"
    local logs=("$XDG_DATA_HOME"/lokr/logs/*)
    if [ -e "${logs[0]}" ]; then
        local password
        for password in "${SC_PASSWORDS[@]}"; do
            if grep -rqF -- "$password" "${logs[@]}"; then
                fail "no_plaintext: a fixture password is in the logs"
            fi
        done
    fi
}

# `gen FILE SEED SIZE`: SIZE bytes from a fixed seed, so every run writes the same fixtures.
gen() {
    local key
    key=$(printf '%s' "$2" | sha256sum | cut -c1-32)
    mkdir -p "$(dirname "$1")"
    head -c "$3" /dev/zero | openssl enc -aes-128-ctr -nosalt -K "$key" -iv 00000000000000000000000000000000 >"$1"
}

# The checkout dirs that hold anything.
checkout_dirs() {
    if [ -d "$XDG_RUNTIME_DIR/lokr/checkouts" ]; then
        find "$XDG_RUNTIME_DIR/lokr/checkouts" -mindepth 1 -maxdepth 1 -type d
    fi
}

gone() {
    [ ! -e "$1" ]
}

no_checkouts() {
    [ -z "$(checkout_dirs)" ] && [ "$(lk status --format json | jq '.checkouts | length')" = 0 ]
}
