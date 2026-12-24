# Binaric ESP32 kernel, v1: charm and run over USB

Status: design approved in conversation 2026-12-22; this document is the written form.
Board: Freenove FNK0104 (ESP32-S3 rev 0.2, 16 MB flash), board id `fnk0104`.

## 1. Purpose

The device boots a small, rarely changed Binaric kernel. Applications are Binaric cells loaded
over USB. The device is either:

- **Unclaimed**: it runs any app that fits the hardware policy.
- **Charmed**: it stores 1 to 4 owner public keys and runs only apps whose manifest one of
  those keys signed.

Updates send only the cells the device does not already hold.

### Threat model

v1 resists **remote or logical attackers**: anyone who can only send update protocol frames and
lacks an owner key. It does **not** resist someone holding the board, or controlling the computer at
the other end of the USB cable: with DTR and RTS that computer can put the chip into download mode
without a button press, then reflash the kernel or edit the state partition. By resetting the chip again
and again it can also break off every factory reset; do that on a plain charger. So v1 is owner-controlled updates, not a hardware
root of trust. Secure Boot, flash encryption and eFuse counters are a later "seal" step. v1
burns no eFuses.

### Out of scope for v1

Wi-Fi, kernel OTA, sealing, SD card and app storage, multiple concurrent apps, confidentiality
of app code, and any change to the main Binaric repository.

## 2. Components

| Unit | Kind | Responsibility |
|---|---|---|
| `kernel-core` | `no_std`, no alloc library | Formats, ownership, cell store, update state machine. No hardware. |
| `firmware` | ESP32-S3 binary | Drivers, flash adapter, USB transport, screen prompts, run loop. |
| `charm` | PC command-line tool | Verify and compile bundles, sign, talk to the device. |

The VM (`binaric-embed`), compiler (`binaric`) and signer (`binaric-crypto-rt`) come from
`https://github.com/lpreimesberger/Binaric.git`, pinned to
`25d3456951b726158fbd62f8869f3d05c01346c1`, with its feature `wide-calls`: 16 call arguments, call
targets and nested calls instead of 8. Drivers are copied from its `firmware/esp32s3`.

## 3. Trust chain

1. `charm push` checks the `.bnr`. Bundle hygiene and object hashes are always checked. With
   `--trust <author.bpub.json>` the bundle must also carry a valid signature from that author.
2. `charm` compiles every cell in the chosen root's call closure to BIRC and signs a manifest
   with the **owner** key.
3. The device checks the owner's signature, then each cell's bytes against the manifest.

The device never sees the `.bnr`, so it does not check the author's signature. A BIRC header's
`core_hash` is only a claim; what authenticates a cell is `blob_hash` in the signed manifest,
the BLAKE3 of the exact BIRC bytes.

The only signature algorithm is ML-DSA-87 (`alg = 2`, public key 2592 B, signature 4627 B).

## 4. Formats

All integers are little-endian. Parsers reject trailing bytes, nonzero reserved fields and
unknown versions.

### 4.1 Manifest, `BMAN`

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `BMAN` |
| 4 | 1 | format = 1 |
| 5 | 1 | alg: 0 unsigned, 2 ML-DSA-87 |
| 6 | 2 | cell_count, 1..=64 |
| 8 | 8 | key_id: first 8 bytes of the signer's public key; zero if unsigned |
| 16 | 8 | target board id, ASCII, zero-padded |
| 24 | 4 | seq |
| 28 | 4 | reserved = 0 |
| 32 | 32 | root core_hash; must be one of the entries |
| 64 | 72 x n | entries: core_hash 32, blob_hash 32, len u32, reserved u32 = 0 |
| end | 0 or 4627 | signature over every preceding byte |

Entries are strictly ascending by `core_hash`. `len` is 1..=8,128, and the lengths sum to at
most 65,536. The ML-DSA context string is `binaric-manifest/1`. Maximum size is 9,299 bytes.

`key_id` only narrows the search: every owner key that matches it is tried.

### 4.2 Owner change, `BOWN`

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `BOWN` |
| 4 | 1 | format = 1 |
| 5 | 1 | alg = 2 |
| 6 | 1 | key_count, 1..=4 |
| 7 | 1 | reserved = 0 |
| 8 | 8 | key_id of the signer |
| 16 | 8 | device_id: the 6-byte MAC, then two zero bytes |
| 24 | 4 | seq |
| 28 | 4 | reserved = 0 |
| 32 | 2592 x n | the complete new key set, no duplicates |
| end | 4627 | signature by a **current** owner, context `binaric-owners/1` |

`device_id` stops a change meant for one device being replayed on another.

### 4.3 Claim, `BCLM`

`BCLM`, format u8 = 1, key_count u8 (1..=4), reserved u16 = 0, min_seq u32, reserved u32 = 0,
then the public keys (no duplicates). The header is 16 bytes. It has no signature: physical
presence authorizes it.

The **fingerprint** is the first 8 bytes of `BLAKE3("binaric-claim/1" || the claim bytes)`,
shown as `xxxx-xxxx-xxxx-xxxx` hex on both the PC and the screen.

### 4.4 Sequence numbers

The device keeps `seq_floor`. A signed manifest or owner change needs `seq > seq_floor`, and
raises the floor when accepted. `charm` uses `max(unix seconds, floor + 1)`, so any PC with an
owner key can push. A claim sets the floor to its `min_seq` (the PC's current time), so
manifests signed before a factory reset cannot be replayed after it, unless their number was ahead
of the clock (by up to a day without a flag, if the device asked for it). Rolling back to the
previous app never lowers the floor. `charm` refuses to sign a number more than one day ahead of
the PC's clock unless told to with `--allow-future-seq`, because the floor is only the device's
word: a hostile one could collect a signature that locks the owner's other boards out. An unclaimed device ignores sequence numbers.

Manifests bind to a board type, not to one device, so one signed push can serve a fleet. The
accepted consequence: someone holding a copy of an owner-signed manifest can install it on
another of that owner's boards whose floor is lower.

## 5. Flash

| Partition | Offset | Size | Use |
|---|---|---|---|
| `otadata` | 0xE000 | 8 KiB | bootloader slot choice |
| `ota_0` | 0x10000 | 3 MiB | the kernel |
| `ota_1` | 0x310000 | 3 MiB | reserved for later kernel updates |
| `bnr_state` | 0x610000 | 64 KiB | two 32 KiB state banks |
| `bnr_cells` | 0x620000 | 2 MiB | 256 cell slots of 8 KiB (64 of 32 KiB before v0.3.0; cells that fit are still found) |

### 5.1 State banks

A bank holds one complete snapshot: generation, owner keys, `seq_floor`, the active and previous
manifests, the trial counter and a sync flag. It has a BLAKE3 checksum. An update erases the older bank and
writes the new snapshot there, header last. The valid bank with the highest generation wins.

- Claim, owner change and factory reset write **both** banks, so an old bank cannot resurrect
  earlier ownership. The first write sets the sync flag; a boot that finds the flag set in the
  winning bank writes the second bank before doing anything else. Every write, including that
  second one, uses the next generation number; all but the first of a pair write the flag clear.
- No valid bank, and both 64-byte headers blank (all 0xFF): fresh, so unclaimed. The kernel
  immediately writes a valid unclaimed snapshot to both banks. Only a boot may conclude this. If
  the banks are blank when the state is reloaded after a failed write, the state was lost or
  cannot be read, and the device locks as unreadable (below).
- A flash chip that does not answer reads as all 0xFF and ignores writes, without an error. So a
  bank counts as blank or damaged only after three reads that agree, with proof before, between
  and after them that the chip answers: the flash adapter reads a place that is never blank, the
  magic byte 0xE9 of the kernel image at 0x10000. Without that proof the bank is unreadable. This
  also keeps an older bank from winning because the newer one was not heard.
- No valid bank, and any header not blank (including partly written): **corrupt**. Power loss in
  the short first-boot write can cause this; a factory reset clears it. The device runs nothing and accepts nothing
  except a factory reset. It must never fall back to unclaimed.
- A bank that cannot be **read** is not corruption. After three failed attempts the device is locked
  in the same way and reports the state `corrupt`, but with the error `Flash`: a restart may
  bring everything back, while a factory reset would destroy it.

### 5.2 Cell slots

A slot is a 64-byte header (magic `BCEL`, len, blob_hash, zeros) followed by the bytes. The
header is written last. A cell counts as present only if its content hashes to `blob_hash`.

A slot is free when neither the active, previous nor pending manifest references it. At most
3 x 16 = 48 slots are in use, so 64 never run out and no compaction is needed. Before a slot is
erased its header is read again, with the same proof that the chip answers (§5.1).

## 6. Update flow

1. **Offer.** The PC uploads the manifest. The device checks format, target, signer, sequence
   and signature, in that order, **before writing any flash**. A claimed device refuses unsigned
   manifests. An unclaimed one accepts signed or unsigned, without checking the signature. It
   answers with a bitmap of missing cells and keeps the manifest as pending in RAM.
2. **Fill.** The PC uploads missing cells. The device accepts only cells in that bitmap, and
   checks each hash before writing.
3. **Commit.** Between ticks, the device checks the signer and sequence **again**, against the
   current owners and floor. It stops the old app and loads the new cells into the same 64 KiB
   buffer, then checks hashes, BIRC validity, matching `core_hash`, effects, hardware grants, VM
   capacity and the root's entry signature. Then it writes the state bank: active becomes
   previous, pending becomes active, trial starts. If the active app was itself still on trial,
   the existing previous is kept, so the last confirmed app is never lost. On failure the old
   app is reloaded from flash and restarts from tick 0.
4. **Trial.** After 100 ticks without a VM error, the app is confirmed. A VM error, or a third
   boot while still on trial, restores the previous app, which then counts as confirmed, with no further previous. With no previous app
   the device idles.

Any failure before step 3's state write leaves the old app as it was. Power loss at any point
leaves either the old or the new app complete.

Execution uses the verified RAM copy, so flash cannot change underneath it. At every boot, the
active manifest's signature (if claimed) and every cell hash are checked again. If that fails, the
previous app is promoted as confirmed; if that fails too, the device idles.
A flash read error is not such a failure: after a few retries the device idles and saves nothing.
Any other failure must show twice, with proof in between that the chip answers (§5.1).

Claim, owner change and factory reset discard any pending manifest and partial upload. An owner
change also drops the active or previous app if no key in the new set verifies it; if only the
previous one survives, it is promoted as confirmed.

A confirmed app that hits a VM error is restarted from tick 0 after one second.

A start that no watchdog caused shows the start screen for 2 seconds between loading the app and its
tick 0. Requests and BOOT are served meanwhile. After a watchdog reset there is no such delay, or a
trial that hangs would take longer than `charm push` waits for it.

The kernel's screens are painted into the copy of the screen in PSRAM and sent in one go. Only the
message about a failed self-test uses the simple font and no copy, because the PSRAM may be what
failed.

## 7. Charming and reset

- **Claim** works only when unclaimed. The screen shows the fingerprint and "Press BOOT to
  accept". The claim ends after 30 seconds. While it waits, every request except `STATUS` is
  refused, so the bytes accepted are exactly those whose fingerprint is on screen. Accepting
  removes any loaded app.
- **What counts as accepting**: a short press (under 2 seconds), when it is **released**. It must
  begin at least 1 second after this prompt was completely drawn, after the button was seen
  released, and end while the claim still waits. After a claim ends without acceptance, new ones
  are refused for 3 seconds (`TooSoon`). So a press that was meant for one prompt, or that comes
  slightly late, cannot accept another.
- **Factory reset**: hold BOOT for 10 seconds while the kernel runs, with an on-screen
  countdown. It works in every state in which the kernel runs, also while a claim waits (but not after a
  failed self-test or without a display, where the kernel halts), and neither the hold nor
  letting go early accepts the claim. An app starts again from tick 0 after a claim prompt or a
  countdown, because it has to draw its screen again. It erases all cell slots first, then writes an unclaimed
  snapshot to both banks. Power loss part-way leaves the device still owned, possibly without its
  app; hold again to finish. The watchdog is fed after every erased sector. Sectors that
  are already blank are skipped without that: a reset of a blank board was measured at about 1.6 s
  in all, of the watchdog's 10 s. Then it checks that all of them are blank and, before and after that
  check, that the chip answers (§5.1); otherwise the reset fails. There is no USB command for this.
- The button is debounced for 30 ms. After a restart, or a gap of over a second between two
  samples, a hold starts again and a press needs a new release first.
- While BOOT is down, and for 30 ms after, no tick begins and no failed app restarts. An app that computes
  for over a second per tick would otherwise break off every hold and prevent the factory reset. A
  press of under 2 seconds only pauses the app; the pause is neither a good tick nor a failed one.
- **Lost keys**: the backup is a second owner key. With all keys lost, factory reset is the
  way back.

## 8. App interface

The root is called once per tick:

```text
(caps..., i64 tick[, i64 state]) -> (same caps in order, bool ok, i64 err[, i64 state])
```

- Allowed caps, each at most once: `touch:0`, `audio:0`, `led:0`, `display:0`.
- Contracts: `touch_read`, `tone_play`, `led_write`, `fill_rect`, `draw_text` and, since v0.4.0,
  `draw_text/2`: smooth text of 8 to 64 px. It is blended into a copy of the screen in PSRAM, and the box
  around it is then sent to the panel. The longest text at 64 px takes 0.3 s. The time limit below is
  checked before that and while sending, so a tick can end that much later than 2 s, which the watchdog
  (§12) leaves room for.
- Allowed effects: `HW` only. There are no GPIO grants, so an app cannot watch BOOT.
- `state` starts at 0. If present in the arguments it must be in the results.
- `ok = false` is logged, and is not a VM error.
- 100,000 fuel per tick; running out is a VM error. But fuel bounds neither instructions nor time:
  some backward jumps are free, and one tone can last 10 seconds. A loop that uses no fuel and no
  contract is ended by the watchdog (§12). And each tick also has a 2-second
  wall-clock limit. Past it, hardware contracts stop waiting and return `EIO`, and the tick counts
  as a VM error. Waits inside contracts keep sampling BOOT.
- Ticks start at least 10 ms apart, so a trial lasts at least one second.
- The policy is compiled in and applies in both unclaimed and charmed states.

The existing `sketch_tick`, `ode_tick`, `disco_tick`, `piano_tick` and `keys_tick` fit this
interface unchanged.

`charm` guarantees the manifest holds the whole call closure. The kernel does not re-derive it:
a missing callee is a VM error, handled as in section 6.

## 9. USB protocol

Frames share the USB serial port with log text:

```text
B1 4E | type u8 | id u8 | len u16 (<= 1040) | payload | check (first 4 bytes of BLAKE3 of type..payload)
```

The PC sends one request at a time and waits for the reply with the same `id`. Bytes outside a
valid frame are log text on the PC and ignored on the device.

| Type | Request | Reply |
|---|---|---|
| 1 `STATUS` | empty | status block, below |
| 2 `BEGIN` | kind u8, total u32, BLAKE3 32 | result |
| 3 `DATA` | offset u32, up to 1024 bytes, in order | result |
| 4 `END` | empty | result, plus the missing bitmap u64 for a manifest (u16 in protocol version 1) |
| 5 `COMMIT` | empty | result |

Upload kinds: 1 manifest, 2 cell, 3 claim, 4 owner change. A reply has type `0x80 | request`
and starts with a result code u8 (0 is success). `END` for a claim returns `AwaitingPresence`,
and the PC polls `STATUS`. Right after
another claim ended it returns `TooSoon` instead (§7). Uploads idle for 5 seconds are dropped. `COMMIT` without a pending
manifest, or with cells missing, is refused. `BEGIN` refuses a size over the limit for its kind.

The status block carries: protocol version (2), board id, device_id, state (unclaimed, claimed or
corrupt), claim progress (none, waiting, accepted or timed out), owner count and key ids,
`seq_floor`, active root (or zeros), app state (idle, trial or confirmed), and the last error.

## 10. The `charm` tool

```text
charm status  [--port P]
charm claim   --owner a.bpub.json [--owner b.bpub.json]... [--port P]
charm push    app.bnr [--root NAME] [--key owner.bkey.json] [--trust author.bpub.json]...
              [--board fnk0104] [--allow-future-seq] [--port P]
charm owners  --device MAC --key current.bkey.json --owner a.bpub.json...
              [--allow-future-seq] [--port P]
charm reset   [--port P]
```

- `push` without `--key` works only on an unclaimed device.
- `push` prints each cell as `sent` or `kept`, and the byte totals.
- What the device says about itself is not trusted. `push` signs for `--board` (default `fnk0104`)
  and `owners` for `--device` (the 12 hex digits `status` prints), and both refuse if the device
  reports another. `owners` prints the device id and the key ids of the new set.
- `claim` ends by printing the device id and asks the user to note it: `owners --device` needs the
  id from a moment when the connection was trusted.
- Everything printed, log text and errors included, passes one filter that escapes control,
  bidirectional and other non-printable characters except newline and tab.
- If the device could not read its state (§5.1), `charm` advises a restart, not a factory reset.
- `reset` prints the button instructions and waits until the device reports unclaimed.
- Key files are the existing `binaric bundle keygen` format. Secret keys never go to the device.
- Exit code is nonzero on any refusal, with the device's reason.

## 11. Differential updates: what to expect

A caller refers to its callees by hash. Changing one cell therefore changes that cell and every
caller up to the root. An update sends exactly that path. Shared cells off the path are kept.

## 12. Failure handling

- The hardware watchdog resets a hung kernel; the trial counter then applies. It waits 10 s, but
  only 2.6 s during a tick: an app that only computes never reaches a contract, where the 2-second
  limit is checked. A tick that the limit ends leaves time for the slowest driver call. For an
  app that was already confirmed, RTC memory counts resets caused by a watchdog or panic (a panic
  halts until the watchdog fires). Trial apps are not counted, and have a count of zero. Only
  power-on, a new app, a claim, a factory reset, a rollback or 10 minutes of continuous healthy
  running zero the count; confirmation and other restarts do not, or an app that hangs again and
  again could prevent a factory reset. The third crash leaves the device idle, with USB and BOOT
  working, until a new commit, a factory reset or a power cycle.
- Flash errors are reported and leave the previous state bank intact.
- A missing codec, LED or touch controller is logged; that contract returns `EIO`.
- `tools/install.sh` does the first install: it saves flash from 0 to 0x820000 (everything the
  layout touches) with `--backup`, and refuses to write without that. It writes the partition table
  and kernel, and erases `otadata`, `bnr_state` and `bnr_cells`. `tools/install.sh --kernel-only` updates the kernel and preserves the state.

RAM: one 64 KiB cell buffer, one 15 KiB upload buffer, one 32 KiB state-bank buffer, the state and
pending manifest, a 16 KiB app arena, and 32 KiB of audio ring. The parsed images of up to 64 cells
take about 314 KB and are in PSRAM, as is a 150 KB copy of the screen; nothing secret and nothing that must survive is there. A board
whose PSRAM does not answer shows the failed self-test and stops. The build must leave at least
128 KiB for the stack. The cell buffer goes in the S3's reclaimed bootloader RAM (65,552 bytes, so
16 to spare): in main RAM it would leave the stack less than that. As built, 178,016 bytes are left
for the stack, and 132,692 of them were never used after a push, load and commit of a 50-cell app.
The kernel enables no interrupts.

## 13. Done means

**On the PC**, `kernel-core` tests against simulated NOR flash cover: every byte of a manifest
tampered; wrong key, wrong board and replay; a power cut at every erase and program step of
claim, push, owner change and reset; a chip that stops answering at every flash operation of
those and of a boot; corrupt state never becoming unclaimed; trial rollback; and
slot reuse over 200 updates; and a manifest or cell upload left pending across a claim, an owner
change and a reset.

**On the board**:
1. Unclaimed, it runs an unsigned app.
2. It is claimed with a button press, and the fingerprints match.
3. A signed app runs, and survives a power cycle.
4. Changing one cell sends only the changed path.
5. A stranger's push, an unsigned push and a replay are refused, and the app keeps running.
6. An app that traps at startup rolls back.
7. Factory reset returns it to unclaimed.
