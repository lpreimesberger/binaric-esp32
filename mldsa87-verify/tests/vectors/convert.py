"""Rebuilds acvp87.bin and wycheproof87.bin from the published JSON; see ../../README.md.

usage: convert.py ACVP_internalProjection.json WYCHEPROOF_mldsa_87_verify_test.json OUT_DIR

Format: `count:u32le`, then per case `valid:u8` and four times `len:u32le bytes` for key, message,
context and signature. An empty key means the key of the case before. Cases whose key or signature
has the wrong length are left out: the function's types already exclude them."""
import json
import struct
import sys


def dump(path, cases):
    cases = [c for c in cases if len(c[1]) == 2 * 2592 and len(c[4]) == 2 * 4627]
    last = None
    with open(path, "wb") as f:
        f.write(struct.pack("<I", len(cases)))
        for valid, key, *rest in cases:
            f.write(bytes([valid]))
            for field in ("" if key == last else key, *rest):
                data = bytes.fromhex(field)
                f.write(struct.pack("<I", len(data)) + data)
            last = key
    print(path, len(cases), "cases,", sum(c[0] for c in cases), "valid")


acvp, wycheproof, out = sys.argv[1:]
dump(out + "/acvp87.bin", [
    (t["testPassed"], t["pk"], t["message"], t["context"], t["signature"])
    for g in json.load(open(acvp))["testGroups"]
    if (g["parameterSet"], g["signatureInterface"], g["preHash"]) == ("ML-DSA-87", "external", "pure")
    for t in g["tests"]
])
dump(out + "/wycheproof87.bin", [
    (t["result"] == "valid", g["publicKey"], t["msg"], t.get("ctx", ""), t["sig"])
    for g in json.load(open(wycheproof))["testGroups"]
    for t in g["tests"]
])
