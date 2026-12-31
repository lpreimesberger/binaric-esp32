#!/usr/bin/env bash
# The show for the Waveshare ESP32-S3-RLCD-4.2: a room station that grows while it runs. Every
# step shows the change in the code, sends only the new cells, and keeps the count of readings.
# The last change has a mistake: the board goes back to the version before by itself.
#
#   examples/station/demo.sh            the show, with a pause before every step
#   examples/station/demo.sh --loop     over and over, without a key press. Ctrl-C ends it
#   examples/station/demo.sh --build    only builds the five versions, without a board
#
# Open http://127.0.0.1:8042 for the code and the live screen side by side.
#
# Needs `binaric` with draw_text/2, git, and `charm` (cargo build --release -p charm).
#   KEY=FILE     an owner's .bkey.json, for a claimed board
#   PAUSE=10     seconds that --loop shows every version for
#   AT=8042      the port of the web page
#   CHARM=FILE   default target/release/charm
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
CHARM=${CHARM:-$here/../../target/release/charm}
AT=${AT:-8042}
PAUSE=${PAUSE:-10}
STAGES=(1-temperature 2-humidity 3-graph 4-clock 5-mistake)

die() {
    echo "demo.sh: $*" >&2
    exit 1
}
case ${1-} in
'' | --loop | --build) mode=${1-} ;;
*) die "unknown argument: $1" ;;
esac
command -v binaric >/dev/null || die "no binaric in the PATH"

tmp=$(mktemp -d)
live=
cleanup() {
    [[ -z $live ]] || kill "$live" 2>/dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# Every version is the one before plus the cells in its directory.
echo "Building..."
before=
for stage in "${STAGES[@]}"; do
    mkdir "$tmp/$stage"
    [[ -z $before ]] || cp "$tmp/$before"/*.sexpr "$tmp/$stage"
    cp "$here/$stage"/*.sexpr "$tmp/$stage"
    binaric project import-dir "$tmp/$stage" --store "$tmp/$stage.store" >"$tmp/log" 2>&1 || {
        cat "$tmp/log" >&2
        die "cannot build $stage"
    }
    binaric store export station -o "$tmp/$stage.bnr" --store "$tmp/$stage.store" >/dev/null
    before=$stage
done
if [[ $mode == --build ]]; then
    mkdir -p "$here/out"
    cp "$tmp"/*.bnr "$here/out"
    echo "Saved in $here/out"
    exit
fi

[[ -x $CHARM ]] || die "no $CHARM: cargo build --release -p charm"
page=$tmp/page
: >"$page"
"$CHARM" screen --live --at "$AT" --beside "$page" >"$tmp/live" 2>&1 &
live=$!
sleep 1
kill -0 "$live" 2>/dev/null || die "no live screen: $(cat "$tmp/live")"
echo "Open http://127.0.0.1:$AT"

# The changes from version $1 to $2, without git's file headers.
changes() {
    (cd "$tmp" && git diff --no-index --no-color -U1 "$1" "$2" || true) |
        sed -E -e "s|^diff --git .*/([^/]+)$|\n; \1|" -e '/^(index|new file|---|\+\+\+|@@) ?/d' \
            -e '/^\\ No newline/d' -e '/^\+;/d'
}
# Shows $1 on the page and here.
say() {
    printf '%s\n' "$1" | tee -a "$page"
}
wait_for_it() { # seconds, for --loop
    if [[ $mode == --loop ]]; then sleep "$1"; else read -rp "[Enter] " _; fi
}
# Fails unless the board's answer has $2 in it.
push() { # version, then what charm must say
    local out
    say $'\n$ charm push '"$1.bnr"
    out=$("$CHARM" push --keep-state --board rlcd42 ${KEY:+--key "$KEY"} "$tmp/$1.bnr" 2>&1) || true
    say "$(grep -E "^(sent [0-9]+ of|confirmed)|rolled back" <<<"$out" |
        sed -E 's/^error: the app was rolled back.*/# rolled back: the version before runs again/;
            s/^(sent|confirmed)/# \1/')"
    grep -q "$2" <<<"$out" && return
    echo "demo.sh: $out" >&2
    [[ $mode == --loop ]] || exit 1
    say "# lost the board, starting again"
    return 1
}

while :; do
    before=
    for stage in "${STAGES[@]}"; do
        case $stage in
        1-*) title="A room station, running on the board" ;;
        2-*) title="Patch 1: humidity" ;;
        3-*) title="Patch 2: a graph. Breathe on the board!" ;;
        4-*) title="Patch 3: the clock chip" ;;
        5-*) title="Patch 4: one wrong number, and it never ends" ;;
        esac
        printf '# %s\n' "$title" >"$page.new"
        if [[ -n $before ]]; then
            changes "$before" "$stage" >>"$page.new"
        else
            printf '\n' >>"$page.new"
            grep -v '^;' "$tmp/$stage/st_show.sexpr" >>"$page.new"
        fi
        mv "$page.new" "$page" # at once, so that the page never shows half of it
        echo
        cat "$page"
        wait_for_it 5
        want=confirmed:
        [[ $stage != 5-* ]] || want="AppFailed"
        push "$stage" "$want" || {
            sleep 5
            break
        }
        [[ $mode != --loop ]] || sleep "$PAUSE"
        before=$stage
    done
    [[ $mode == --loop ]] || break
done
printf '\nThat was it. The page ends with the next key press.\n'
read -rp "[Enter] " _
