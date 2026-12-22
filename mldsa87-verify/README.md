# mldsa87-verify

`verify(pk, msg, ctx, sig) -> bool` for ML-DSA-87 (FIPS 204, pure mode), in about 15 KB of stack
and no other memory. The `fips204` crate needs about 183 KB for the same check on the ESP32-S3.
All the `unsafe` code of the kernel's signature path is the one call in `src/lib.rs`.

## The vendored C

`csrc/` is [mldsa-native](https://github.com/pq-code-package/mldsa-native), unmodified:

| | |
|---|---|
| Release | v2.1.0, 26 November 2026 |
| Commit | `c9999d77599a9f0f0281ad745ad59a83f177b22c` (upstream signs neither tag nor commit) |
| Git tree of `mldsa/` | `f332284ede1a3cd8da6cfdbda2e07f06cee136ba` |
| License | Apache-2.0 OR ISC OR MIT, see `csrc/LICENSE` |
| Left out | the unused assembly: `mldsa_native_asm.S`, `src/native/`, `src/fips202/native/` |

All settings are in `build.rs`: verification only, portable C, and `MLD_CONFIG_REDUCE_RAM`, which
computes the matrix one entry at a time instead of storing its 57 KB. Upstream's CI checks this
configuration with CBMC for memory safety and undefined behaviour. That does not prove that it
computes ML-DSA; the vectors below test that.

`SHA256SUMS` lists every vendored file and test vector, and `cargo test` checks them.

- `./vendor.sh --check` fetches the release again and compares it with `csrc/`.
- To update: change `tag` and `commit` in `vendor.sh`, run `./vendor.sh --update`, read the diff
  and upstream's release notes, run the tests, and measure the stack with `tools/stack.py`.

## Building

It needs a C compiler for the target. `CC_<target>` overrides the choice.

| Target | Compiler |
|---|---|
| host | the system's |
| `xtensa-esp32s3-none-elf` | `xtensa-esp32s3-elf-gcc`, on the PATH after `source ~/export-esp.sh` |
| `riscv32*-unknown-none-elf` | `riscv64-unknown-elf-gcc` or `riscv32-unknown-elf-gcc`; no C library needed |

## Test vectors

`tests/vectors/convert.py` made the first two files from the published JSON.

- `acvp87.bin`: NIST's 15 sample cases for ML-DSA-87 `sigVer`, external interface, pure, from
  [ACVP-Server](https://github.com/usnistgov/ACVP-Server) commit
  `3adf0837732eab0f801b387692b2db2166687208`,
  `gen-val/json-files/ML-DSA-sigVer-FIPS204/internalProjection.json`. NIST's terms are in
  `tests/vectors/LICENSE-NIST.txt`. Converted to a binary format, 22 December 2026.
- `wycheproof87.bin`: 234 cases from [Wycheproof](https://github.com/C2SP/wycheproof) commit
  `20b256949ea8f21a11375619b1825027ca0668bd`, `testvectors_v1/mldsa_87_verify_test.json`,
  Apache-2.0 (text in `csrc/LICENSE`). Converted likewise, without the 7 cases whose key or
  signature has the wrong length, which the types of `verify` exclude.
- `crafted87.bin`: 2 cases from `tests/vectors/craft.py`, which explains them. The invalid one is
  wrong only in that its hint counts decrease; no published vector tests that check by itself.
