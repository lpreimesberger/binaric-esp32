#!/bin/sh
# Runs the crypto self-test, all ML-DSA-87 test vectors, and a push, restart and load on an emulated
# ESP32-S3, without a board.
# Finds what tests on the PC cannot: code that the Xtensa compiler builds wrongly.
# Needs the esp Rust toolchain, espflash, and Espressif's QEMU (idf_tools.py install qemu-xtensa).
set -eu
cd "$(dirname "$0")"
[ ! -f ~/export-esp.sh ] || . ~/export-esp.sh
# A distribution's QEMU does not know the ESP32-S3.
qemu=
for q in ~/.espressif/tools/qemu-xtensa/*/qemu/bin/qemu-system-xtensa qemu-system-xtensa; do
    if "$q" -machine help 2>/dev/null | grep -q '^esp32s3 '; then qemu=$q; fi
done
[ -n "$qemu" ] || { echo "no qemu-system-xtensa with an esp32s3 machine" >&2; exit 1; }

cargo build --release --locked
elf=${CARGO_TARGET_DIR:-target}/xtensa-esp32s3-none-elf/release/emulator-test
python3 -B ../stack.py "$elf" --realigned

tmp=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null; rm -rf "$tmp"' EXIT
espflash save-image --chip esp32s3 --merge --flash-size 4mb "$elf" "$tmp/image" >/dev/null
: >"$tmp/log"
# The boot code never feeds the emulated watchdog.
"$qemu" -nographic -machine esp32s3 -monitor none -serial "file:$tmp/log" \
    -drive "file=$tmp/image,if=mtd,format=raw" \
    -global driver=timer.esp32s3.timg,property=wdt_disable,value=true </dev/null 2>"$tmp/qemu" &
pid=$!
seconds=0
until grep -aqE '^(PASS|FAIL)' "$tmp/log"; do
    if [ "$seconds" -ge 60 ] || ! kill -0 "$pid" 2>/dev/null; then
        tail -n 20 "$tmp/qemu" "$tmp/log"
        echo "the emulator stopped, or gave no result in 60 seconds" >&2
        exit 1
    fi
    sleep 1
    seconds=$((seconds + 1))
done
sleep 1 # for the rest of the line
sed -n '/^self-test/p; /^vectors/p; /^push/p; /^silent/p; /^PASS/p; /^FAIL/,$p' "$tmp/log"
grep -aq '^PASS' "$tmp/log"
