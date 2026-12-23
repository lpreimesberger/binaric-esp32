"""Builds crafted87.bin, in the format of convert.py. usage: craft.py OUT_DIR

Two signatures that nobody signed, for a public key whose t1 is zero. Under such a key the check is
c~ = H(mu, UseHint(h, A z)), and with z = 0 too, UseHint(h, 0) is 15 where a hint is set and 0
elsewhere. So anyone can compute c~. Both have one hint, coefficient 0 of row 0. They differ only
in the running hint counts of the rows:

  1 1 1 1 1 1 1 1   valid
  1 0 0 0 0 0 0 0   invalid, only because a count is lower than the one before it

A verifier that accepts the second one has lost that check."""
import struct
import sys
from hashlib import shake_256

key = bytes(range(32)) + bytes(2592 - 32)  # rho, t1
msg, ctx = b"decreasing hint count", b""
tr = shake_256(key).digest(64)
mu = shake_256(tr + bytes([0, len(ctx)]) + ctx + msg).digest(64)
w1 = bytes([15]) + bytes(8 * 128 - 1)  # 4 bits per coefficient
c = shake_256(mu + w1).digest(64)
z = (sum((1 << 19) << (20 * i) for i in range(256))).to_bytes(640, "little") * 7  # 2^19 - 0

with open(sys.argv[1] + "/crafted87.bin", "wb") as f:
    f.write(struct.pack("<I", 2))
    for valid, k, counts in [(1, key, [1] * 8), (0, b"", [1] + [0] * 7)]:
        f.write(bytes([valid]))
        for field in (k, msg, ctx, c + z + bytes(75) + bytes(counts)):
            f.write(struct.pack("<I", len(field)) + field)
