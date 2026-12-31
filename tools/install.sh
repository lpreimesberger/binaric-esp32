#!/usr/bin/env bash
# Installs the kernel over USB on a Freenove FNK0104, or with --board rlcd42 on a Waveshare
# ESP32-S3-RLCD-4.2.
#
#   tools/install.sh                 first installation. Erases the owners and the app.
#   tools/install.sh --kernel-only   a new kernel. The device keeps its owners and its app.
#   tools/install.sh --backup        only saves the factory firmware. Do this first, once.
#
# --port PORT: default /dev/ttyACM0. Build the kernel before: (cd firmware && cargo build --release)
# For the rlcd42: cargo build --release --features rlcd42 --target-dir target/rlcd42
#
# Nothing is written without a verified backup of the factory firmware. To restore that:
#   espflash write-bin 0x0 backups/BOARD-factory.bin
#
# If the connection breaks off at the start: the watchdog of a running kernel goes on in the
# chip's download mode until espflash stops it. Try again, or hold BOOT while plugging in.
set -euo pipefail
cd "$(dirname "$0")/.."

TABLE=firmware/partitions.csv

die() {
    echo "install.sh: $*" >&2
    exit 1
}

mode=full port=/dev/ttyACM0 board=fnk0104
while (($#)); do
    case $1 in
    --kernel-only | --backup)
        [[ $mode == full ]] || die "--kernel-only and --backup: only one of them, once"
        mode=${1#--}
        ;;
    --port)
        port=${2-}
        [[ -n $port ]] || die "--port needs a value"
        shift
        ;;
    --board)
        board=${2-}
        [[ -n $board ]] || die "--board needs a value"
        shift
        ;;
    *) die "unknown argument: $1" ;;
    esac
    shift
done

case $board in
fnk0104)
    BACKUP_SIZE=$((0x820000)) # everything that an installation can write
    FACTORY_END=$((0x400000)) # the factory partitions end here
    TARGET=firmware/target
    ;;
rlcd42)
    BACKUP_SIZE=$((0x1000000)) # all of the flash: the factory firmware uses it up to the end
    FACTORY_END=$BACKUP_SIZE
    TARGET=firmware/target/rlcd42
    ;;
*) die "unknown board: $board (fnk0104 or rlcd42)" ;;
esac
BACKUP=backups/$board-factory.bin
KERNEL=$TARGET/xtensa-esp32s3-none-elf/release/kernel

esp() { # subcommand, then its arguments
    local command=$1
    shift
    timeout 1200 espflash "$command" --chip esp32s3 --port "$port" --non-interactive \
        --skip-update-check "$@"
}

size() { stat -c %s -- "$1"; }

if [[ $mode == backup ]]; then
    [[ ! -e $BACKUP && ! -e $BACKUP.sha256 ]] || die "$BACKUP or its .sha256 exists already"
    mkdir -p backups
    esp read-flash 0x0 "$BACKUP_SIZE" "$BACKUP.part"
    [[ $(size "$BACKUP.part") == "$BACKUP_SIZE" ]] || die "the backup is incomplete"
    mv -- "$BACKUP.part" "$BACKUP"
    sha256sum -- "$BACKUP" >"$BACKUP.sha256"
    echo "Saved $BACKUP"
    exit
fi

[[ -f $BACKUP ]] || die "no backup at $BACKUP; run tools/install.sh --backup first"
[[ $(size "$BACKUP") == "$BACKUP_SIZE" ]] || die "$BACKUP does not have $BACKUP_SIZE bytes"
[[ -f $BACKUP.sha256 ]] || die "no $BACKUP.sha256"
# Compared here, because `sha256sum -c` would accept a list that names some other file.
read -r want _ <"$BACKUP.sha256" || true
read -r have _ < <(sha256sum -- "$BACKUP")
[[ -n $have && $have == "$want" ]] || die "$BACKUP does not match its .sha256"
used=$(tail -c "+$((FACTORY_END + 1))" -- "$BACKUP" | tr -d '\377' | wc -c)
((used == 0)) || die "the factory firmware uses flash above 0x400000, which this would erase"
[[ -f $KERNEL ]] || die "no kernel: (cd firmware && cargo build --release)"
[[ -f $TABLE ]] || die "no $TABLE"
# Both boards look the same over USB, but not the kernels.
grep -aqF "for the board $board" "$KERNEL" || die "$KERNEL is not for the $board"

# The kernel first: writing makes espflash stop a watchdog that a running kernel left on, but
# erasing does not, and the long erase could be cut off. `no-reset-no-stub` leaves the chip in
# espflash's own program, so that the kernel does not start between two commands and turn its
# watchdog on again; the next command resets the chip into download mode. Plain `no-reset` does a
# soft reset, which may start the kernel.
# The table offset: espflash puts the table right before the first partition otherwise, and the
# bootloader looks for it at 0x8000.
esp flash --after no-reset-no-stub --flash-size 16mb --partition-table "$TABLE" \
    --partition-table-offset 0x8000 --target-app-partition ota_0 "$KERNEL"
if [[ $mode == full ]]; then
    esp erase-region --after no-reset-no-stub 0x610000 0x10000  # bnr_state: owners, which app
    esp erase-region --after no-reset-no-stub 0x620000 0x200000 # bnr_cells
fi
esp erase-region --after hard-reset 0xe000 0x2000 # otadata: start ota_0
echo "Installed."
