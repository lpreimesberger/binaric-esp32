# binaric-esp32

A small Binaric kernel for the ESP32-S3. It turns a "dumb" board into one that runs
[Binaric](https://github.com/lpreimesberger/Binaric) apps and takes orders only from its owners.

A board is either

- **unclaimed**: it runs any app, or
- **charmed** (claimed): it stores 1 to 4 owner public keys, and runs only apps that one of those
  keys signed (ML-DSA-87).

The kernel stays put and the apps change. An app is a set of cells named by their hashes, and an
update sends only the cells that the board does not have yet. A new app starts on trial: if it
fails or hangs, the board goes back to the one before.

Supported boards, both with an ESP32-S3 and 16 MB flash:

| Board | Name for `--board` | Apps can use |
|---|---|---|
| Freenove FNK0104 | `fnk0104`, the default | 240x320 colour screen, touch, LED, sound |
| Waveshare ESP32-S3-RLCD-4.2 | `rlcd42` | 400x276 black and white screen, temperature, humidity, clock |

Updates go over USB. Version 1 has no Wi-Fi.

## What it protects against, and what it does not

**It resists someone who can only reach the update protocol and has no owner key**, for example
through a program that passes updates on to the board. Unsigned apps, apps signed by others and replays
of old signed installs are refused before anything is written.

**It does not resist someone who holds the board, or who controls the computer it is plugged into.** Over
the USB cable, that computer can put the chip into its download mode without a button press, then install
another kernel or erase the owners. It can also keep restarting the board, so that no factory reset
finishes. So connect the board only to computers you trust, and if you doubt one, do a factory reset on
a plain charger. That does not remove a kernel that someone has replaced: install it again for that.

So this is owner-controlled updating, not yet a hardware root of trust. That needs Secure Boot and flash
encryption, which burn the chip's eFuses for good. Version 1 burns none.

Also good to know:

- A signed app is meant for a *type* of board, not for one board. Someone with a copy of a signed
  install can put it on another of your boards that has not accepted anything newer.
- The code of an app is not secret.
- Whoever holds an owner key can replace all the owners.

## Build

You need Rust, the `esp` toolchain ([espup](https://github.com/esp-rs/espup)), espflash 4.7, and the
`binaric` command to build apps.

```bash
cargo build --release -p charm                       # the PC tool: target/release/charm
source ~/export-esp.sh
(cd firmware && cargo build --release)               # the kernel
```

## Install the kernel

```bash
tools/install.sh --backup        # once: saves the factory firmware to backups/
tools/install.sh                 # first installation; erases owners and app
tools/install.sh --kernel-only   # later kernels; keeps owners and app
```

Nothing is installed without a verified backup. To get the factory firmware back:

```bash
espflash write-bin 0x0 backups/fnk0104-factory.bin
```

## The Waveshare ESP32-S3-RLCD-4.2

Releases from v0.5.0 on contain its kernel too. `install.sh` and `charm push` need the board's name.

```bash
# In a checkout; a release has it built:
(cd firmware && cargo build --release --features rlcd42 --target-dir target/rlcd42)
tools/install.sh --board rlcd42 --backup
tools/install.sh --board rlcd42
D=$(mktemp -d)
binaric project import-dir examples/rlcd42 --store "$D/.binaric"
binaric store export rlcd_hello -o "$D/hello.bnr" --store "$D/.binaric"
target/release/charm push --board rlcd42 "$D/hello.bnr"
```

The factory firmware of the board tried here left USB 10 seconds after power-on. Plug the board in and start
the backup within that time. After the backup it runs again, so do the same for the installation.

The screen shows shades as patterns of black and white dots, and everything that a tick draws appears at once.
Touch, LED and sound return errno 6. The microphones and the battery voltage are not available to apps. Claiming needs the BOOT button, which is not tested on this board yet.

The bottom 24 rows belong to the kernel. They show the start of the running app's hash, how many of its cells
the last update brought, and whether it is on trial, confirmed, or back after a rollback. An app that draws
there is painted over.

Apps reach two chips on `i2c:0`, with up to 32 bytes each way: the SHTC3 (address 112, temperature and
humidity) and the PCF85063 clock (address 81). Other addresses return errno 6.

### The show: a station that grows

```bash
cargo build --release -p charm
examples/station/demo.sh           # asks before every step
examples/station/demo.sh --loop    # runs by itself, over and over
```

Open http://127.0.0.1:8042 for the changed code beside the live screen. The app starts with the temperature. Three
patches add the humidity, a graph and the clock, and the count of readings goes on through all of them. The
fourth has one wrong number and never ends, so the board goes back to the version before.

## See the screen on the PC

```bash
target/release/charm screen shot.png             # one picture
target/release/charm screen --live               # a web page, at http://127.0.0.1:8042
target/release/charm screen --live --beside FILE # with a text file next to it, such as a diff
```

The page is only for this PC, and `charm push` works while it is open. It needs a kernel from v0.5.0 on, and so does
`charm push --keep-state`, which starts the new app with the state that the old one had. Anyone who can use the
USB port can read the screen, whether the board is claimed or not.

## The start screen

After power-on the board shows whether it is claimed, the kernel's version and git hash, and its device
id. The root at the top of the tree is empty until the board has an owner. The app starts after 2 seconds;
without one, the screen stays. After a crash the app starts again without it. A `+` after the hash means
that the kernel was built from changed files, and `no git` that it was built outside of the repository.

## Claim the board

Make two keys, and keep the second one somewhere else as a backup. The `.bkey.json` files are
secret: never commit them.

```bash
binaric bundle keygen -o ~/keys/owner                # owner.bkey.json and owner.bpub.json
binaric bundle keygen -o ~/keys/backup
target/release/charm claim --owner ~/keys/owner.bpub.json --owner ~/keys/backup.bpub.json
```

The PC and the board's screen show a fingerprint. If they are the same, press BOOT briefly within 30
seconds. If they are not, do not press it. Claiming removes the app that was running.

Note the device id that `charm` prints. You need it to change the owners later.

## Push an app

```bash
D=$(mktemp -d)
binaric project import-dir examples/counter --store "$D/.binaric"
binaric store export counter -o "$D/counter.bnr" --store "$D/.binaric"
target/release/charm push "$D/counter.bnr" --key ~/keys/owner.bkey.json
target/release/charm status
```

An unclaimed board needs no `--key`. Then import `examples/counter-v2` instead into a new directory. Its
root is called `counter` too, so the export stays the same. Pushing it sends only 3 of the 6 cells. The other examples misbehave on purpose: `trap` fails, `hang` never returns, `late-hang`
hangs after it was accepted, and `slow` computes for 1.5 seconds in every tick.

The app's root is called once per tick. Its interface is in section 8 of the
[design](docs/superpowers/specs/2026-12-22-binaric-esp32-kernel-design.md).

## Copper apps

[Copper](https://github.com/lpreimesberger/binaric-copper) is a UI toolkit written in Binaric. Its cells
run on the board unchanged. `examples/copper` is a title bar and a button that counts touches:

```bash
D=$(mktemp -d)
git clone https://github.com/lpreimesberger/binaric-copper "$D/copper"
for dir in "$D/copper/lib" "$D/copper/backend" examples/copper; do
    binaric project import-dir "$dir" --store "$D/.binaric"
done
binaric store export copper_hello -o "$D/hello.bnr" --store "$D/.binaric"
target/release/charm push "$D/hello.bnr"
```

Kernels from v0.4.0 on can also draw smooth text (`draw_text/2`, from a Binaric build that has it). Older ones
refuse an app that uses it.

An app can have 64 cells of up to 8,128 bytes each, and 65,536 bytes in all. A call can take 16 arguments.

## Change the owners

```bash
target/release/charm owners --device 0123456789ab --key ~/keys/backup.bkey.json \
    --owner ~/keys/backup.bpub.json --owner ~/keys/new.bpub.json
```

This replaces the whole set. If none of the new owners signed the running app, it is removed.

## When something goes wrong

- **`charm` does not understand the board:** v0.3.0 changed the protocol. Use the `charm` from the same
  release as the kernel.
- **All keys lost, or you want to start again:** hold BOOT for 10 seconds, until the countdown on the
  screen ends and "Erasing..." is over. This removes the owners and the app. There is no USB command for
  it. If the kernel cannot start its screen or fails its self-test, BOOT does nothing: install the
  kernel again.
- **An accepted app fails:** it starts again after a second, as often as it takes. If it *hangs* the board
  three times without 10 healthy minutes in between, the board stops running it, and waits for a new app,
  a factory reset or a power cycle.
- **The power failed during an update:** the old or the new app runs. Push again.
- **`corrupt`:** the board cannot read its state and runs nothing. If the last error is `Flash`, restart it
  first. Otherwise, factory reset.
- **The screen is dark after plugging in with BOOT held:** the chip is in its download mode. Plug it in
  again without touching BOOT.

## Measured on the board

FNK0104, 2026-12-22 and 23, over USB:

| What | Result |
|---|---|
| Kernel image (v0.4.1) | 451,984 bytes, 14.4 % of its partition |
| Start screen before the app | 2.0 s, starting 0.8 s after the kernel does; drawn in 0.16 s |
| `charm status` | mostly under 20 ms; up to 1.5 s while `slow` runs |
| Push of `counter`, trial included | 1.8 s unsigned, 2.0 s signed (all cells already there) |
| Update from `counter` to `counter-v2`, signed | 3 of 6 cells, 823 of 1,758 bytes, 2.3 s |
| Stranger's signature, no signature, replay | refused; the app keeps running |
| App that fails in its first tick | rolled back, 1.8 s for the whole push |
| App that hangs on trial | rolled back after three watchdog resets, 12 s |
| App that hangs after it was accepted | stopped after three resets, 16 s; USB and BOOT work |
| Power cut during a signed push, 3 times | the old app ran each time, and the board stayed claimed |
| Copper demo, first push | 50 cells, 25,480 bytes, 5.1 s |
| Copper demo, one redraw | 111 ms; a tick without a change takes about 1 ms or less |
| Smooth text, 13 characters at 16 px | 3 ms; the longest text allowed, at 64 px, 0.3 s |
| Copper demo with smooth text, one redraw | 120 ms |
| Kernel update from v0.2.0 | `counter` kept running |
| Owner change | 1.2 s |
| Factory reset, from the prompt to press BOOT | 12.5 s; 14.0 s while `slow` runs. The erase takes about 1.7 s of it, also on an empty board |
| BOOT held through a watchdog reset | the kernel starts, not the download mode |
| Stack never used, at the worst moment | 101,468 of 192,692 bytes |
| 10 minutes of `counter` with a `STATUS` every 5 seconds | 120 of 120 answered, the slowest in 33 ms; no resets |

On the ESP32-S3-RLCD-4.2, 2026-12-31, unsigned: the kernel image has 424,608 bytes, the first push of `rlcd_hello`
took 1.8 s, an update with 2 of its 4 cells 1.7 s, and an app that hangs was rolled back after 11 s. An app signed
for the other board is refused, and the app comes back after a restart. Claiming and signed pushes are not tested
on it.

With v0.5.0 on the same board, `charm screen` took 0.03 s, and the patches of `examples/station` 1.4 to 1.7 s each, with
the live page open.

Touch input works, tried with the Copper demo's button. Not tested on the board yet with this kernel: sound
and the LED, which no example app uses, and a signed push of an app as large as the Copper demo.

## Development

```bash
cargo test                 # formats, ownership, updates, power cuts on simulated flash, charm
tools/emulator/run.sh      # crypto and a push on an emulated ESP32-S3
```

CI runs all of this for every pull request. A push to `main` also publishes a release with both kernels, `charm`
for Linux and the install script, tagged with the version in `firmware/Cargo.toml` and `charm/Cargo.toml`.
To release again, raise both versions; otherwise nothing is published.

| Directory | What |
|---|---|
| `kernel-core` | formats, ownership, cell store and updates, without hardware |
| `firmware-logic` | the parts of the firmware that can be tested on a PC |
| `firmware` | the kernel for the board |
| `mldsa87-verify` | signature checks that need little memory |
| `charm` | the PC tool |

Licensed under MIT or Apache-2.0. See `THIRD-PARTY-NOTICES` for the code from others.
