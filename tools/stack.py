#!/usr/bin/env python3
"""Worst-case stack use of functions in an ESP32-S3 (Xtensa, windowed ABI) firmware image.

    source ~/export-esp.sh          # for xtensa-esp32s3-elf-objdump
    tools/stack.py firmware/target/xtensa-esp32s3-none-elf/release/NAME main
    tools/stack.py ELF verify --max 20000 --allow-indirect
    tools/stack.py ELF --realigned

FUNCTION is a symbol, or a part of exactly one demangled name. For each one this prints the
deepest chain of calls, with the frame size in bytes of every function in it.

It reads the disassembly: `entry a1, N` and moves of the stack pointer give the frame, and
`call8 f` and `l32r aX, =f; callx8 aX` give the calls. If the pointer was loaded in another
basic block, the call may go to any function whose address the caller loads.

What it cannot see is printed under the result, and has to be added by hand:
  - indirect calls through pointers it cannot follow, such as trait objects (`dyn`);
  - recursion: the cycle is counted once;
  - functions in the chip's ROM (memcpy, memset, ...), which are small;
  - interrupts, which run on the same stack;
  - calls into Rust panics. They do not return, so they are left out, and so is what the panic
    handler itself uses.

--realigned looks for a compiler bug instead. In a function with a local that needs more than
16-byte alignment, esp rustc 1.100 (LLVM 23.1.2) moves the stack pointer up but still reads
stack-passed arguments at their old offsets. This lists every function that moves its stack pointer
like that, and fails if one of them also uses the memory where its caller put arguments.

Exit status: 1 if a result is over --max, or is incomplete because of indirect calls or recursion
and --allow-indirect is not given. Check the method against a painted stack on the board."""
import argparse
import re
import subprocess
import sys

OBJDUMP = "xtensa-esp32s3-elf-objdump"
ROM = range(0x4000_0000, 0x4006_0000)
PANIC = re.compile(
    r"panic|unwrap_failed|expect_failed|slice_\w*fail|slice_error|len_mismatch|assert_failed")
CALL = {f"{kind}{n}" for kind in ("call", "callx") for n in (4, 8, 12)}
BRANCH = re.compile(r"b(?!reak)|j|loop")
SP = "sp"


def disassemble(elf):
    """{address: (name, [(address, instruction, operands)])}"""
    text = subprocess.run([OBJDUMP, "-d", "-C", "--no-show-raw-insn", elf],
                          capture_output=True, text=True, check=True).stdout
    functions, body = {}, None
    for line in text.splitlines():
        if m := re.match(r"([0-9a-f]+) <(.+)>:$", line):
            body = []
            functions[int(m[1], 16)] = (m[2], body)
        elif (m := re.match(r"\s*([0-9a-f]+):\s+(\S+)\s*(.*)$", line)) and body is not None:
            # `a8, 42030074 <symbol> (400011f4 <memcpy>)`: keep the numbers, and the literal last.
            args = [x.strip() for x in m[3].split(" <")[0].split(",")]
            if literal := re.search(r"\(([0-9a-f]+)[ )]", m[3]):
                args.append(literal[1])
            body.append((int(m[1], 16), m[2].removesuffix(".n"), args))
    return functions


def add(x, y, sign=1):
    """Adds what two registers hold: None, a number, or (SP, offset)."""
    if x is None or y is None:
        return None
    if isinstance(x, tuple):
        return None if isinstance(y, tuple) else (SP, x[1] + sign * y)
    if isinstance(y, tuple):
        return (SP, y[1] + x) if sign == 1 else None
    return x + sign * y


def analyse(body, functions):
    """(frame size, addresses called, notes)"""
    regs, loaded = {}, set()  # `loaded`: every function address in the literals it uses
    frame, extra, calls, unknown, notes = 0, 0, set(), [], []
    # Where control can arrive from elsewhere, the registers may hold something else.
    joins = {int(a[-1], 16) for _, op, a in body if BRANCH.match(op) and op != "jx"}
    joins |= {after[0] for (_, op, _), after in zip(body, body[1:]) if op in ("j", "jx", "retw")}

    def value(reg):
        return (SP, 0) if reg == "a1" else regs.get(reg)

    for at, op, args in body:
        dest = args[0]
        if at in joins:
            regs = {}
        if op == "entry":
            frame = int(args[1], 0)
        elif op == "movsp" and dest == "a1":
            v = value(args[1])
            if isinstance(v, tuple):
                extra = max(extra, -v[1])
            else:
                notes.append(f"unknown stack pointer at {at:x}")
        elif op in CALL:
            if not op.startswith("callx"):
                calls.add(int(dest, 16))
            elif isinstance(regs.get(dest), int):
                calls.add(regs[dest])
            else:
                unknown.append(at)
            # The callee's window covers a8 and up (more for call4, which compilers do not use).
            regs = {r: v for r, v in regs.items() if int(r[1:]) < 8}
        elif re.fullmatch(r"a\d+", dest) and not re.match(r"s(8|16|32)", op) and not BRANCH.match(op):
            v = None
            if op == "l32r" and len(args) == 3:
                v = int(args[2], 16)
                if v in functions or v in ROM:
                    loaded.add(v)
                v -= (v >> 31) << 32 if v >= 0xF000_0000 else 0
            elif op == "movi":
                v = int(args[1], 0)
            elif op == "mov":
                v = value(args[1])
            elif op in ("addi", "addmi"):
                v = add(value(args[1]), int(args[2], 0))
            elif op == "add":
                v = add(value(args[1]), value(args[2]))
            elif op == "sub":
                v = add(value(args[1]), value(args[2]), -1)
            elif op == "slli" and isinstance(value(args[1]), int):
                v = value(args[1]) << int(args[2], 0)
            regs[dest] = v
    if unknown:
        calls |= loaded
        if not loaded:
            notes = [f"indirect call at {at:x}" for at in unknown] + notes
    return frame + extra, calls, notes


class Image:
    def __init__(self, elf):
        self.functions = disassemble(elf)
        self.reset()

    def reset(self):
        self.info, self.memo, self.notes = {}, {}, {}
        self.cycles, self.rom = set(), set()

    def find(self, name):
        exact = [a for a, (n, _) in self.functions.items() if n == name]
        found = exact or [a for a, (n, _) in self.functions.items() if name in n]
        if len(found) != 1:
            names = "".join(f"\n  {self.functions[a][0]}" for a in found[:20])
            sys.exit(f"{name}: {len(found)} functions match{names}")
        return found[0]

    def deepest(self, f, path=()):
        """(bytes, chain of addresses) from `f` down."""
        if f in path:
            self.cycles.add(" -> ".join(self.functions[g][0] for g in (*path[path.index(f):], f)))
            return 0, ()
        if f not in self.functions:
            self.rom.add(f)
            return 0, ()
        name, body = self.functions[f]
        if PANIC.search(name):
            return 0, ()
        if f not in self.memo:
            frame, calls, notes = analyse(body, self.functions)
            self.info[f] = frame
            if notes:
                self.notes[f] = notes
            below = max((self.deepest(c, (*path, f)) for c in sorted(calls)), default=(0, ()))
            self.memo[f] = frame + below[0], (f, *below[1])
        return self.memo[f]


def realigned(functions):
    """[(name, addresses of its uses of stack arguments)] for each function that moves its a1."""
    found = []
    for name, body in functions.values():
        if not body or body[0][1] != "entry":
            continue  # assembly, or constants shown as code
        frame = int(body[0][2][1], 0)
        moves = any(op in ("add", "addi", "addmi", "sub", "and", "mov") and a[0] == "a1" for _, op, a in body)
        if moves:
            # Loads, stores and address calculations at or past the end of the frame.
            uses = [f"{at:x}" for at, op, a in body
                    if len(a) == 3 and a[1] == "a1" and re.match(r"[ls]\d|addm?i", op)
                    and int(a[2], 0) >= frame]
            found.append((name, uses))
    return found


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("elf")
    p.add_argument("function", nargs="*")
    p.add_argument("--realigned", action="store_true", help="look for the compiler bug above")
    p.add_argument("--max", type=int, metavar="BYTES", help="fail if a function needs more")
    p.add_argument("--allow-indirect", action="store_true",
                   help="do not fail when the result is incomplete")
    args = p.parse_args()
    sys.setrecursionlimit(10_000)
    failed = False
    image = Image(args.elf)
    if args.realigned:
        for name, uses in realigned(image.functions):
            print(f"{'BROKEN' if uses else 'realigned'}  {name[:100]}  {' '.join(uses)}")
            failed |= bool(uses)
        print(f"{len(image.functions)} functions checked")
    elif not args.function:
        p.error("name a function, or use --realigned")
    for name in args.function:
        image.reset()
        total, chain = image.deepest(image.find(name))
        print(f"{total:7}  {name}")
        for f in chain:
            print(f"  {image.info[f]:7}  {image.functions[f][0][:100]}")
        for f, notes in image.notes.items():
            print(f"  not counted: {len(notes)} in {image.functions[f][0][:80]}: {', '.join(notes[:4])}")
        for cycle in sorted(image.cycles):
            print(f"  recursion, counted once: {cycle[:300]}")
        if image.rom:
            print(f"  ROM functions, not counted: {', '.join(f'{a:x}' for a in sorted(image.rom))}")
        incomplete = (image.notes or image.cycles) and not args.allow_indirect
        failed |= bool(incomplete) or (args.max is not None and total > args.max)
    sys.exit(failed)


if __name__ == "__main__":
    main()
