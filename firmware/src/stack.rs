//! Measures how deep the stack has been. It is painted at startup, and what is still painted has
//! never been used.

use core::ptr::addr_of;

const PAINT: u32 = 0x5AFE_57AC;
/// esp-hal keeps a guard word at the bottom, 60 bytes up, with a watchpoint on it.
const GUARD: usize = 64;
/// Room below the caller's frame for `paint` itself and for registers that the CPU saves.
const MARGIN: usize = 512;

unsafe extern "C" {
    static _stack_start: u32;
    static _stack_end: u32;
}

fn bottom() -> *mut u32 {
    addr_of!(_stack_end).cast_mut().wrapping_byte_add(GUARD)
}

/// Call early, from a function that never returns.
#[inline(never)]
pub fn paint() {
    let here = 0u32;
    let top = addr_of!(here).addr() - MARGIN;
    let mut p = bottom();
    while p.addr() < top {
        // SAFETY: `p` is word-aligned and between the end of the stack and `MARGIN` bytes below
        // this frame. That memory belongs to the stack and holds nothing yet: this function calls
        // nothing in this loop, and no interrupts are enabled.
        unsafe { p.write_volatile(PAINT) };
        p = p.wrapping_add(1);
    }
}

/// Bytes that were never used, and the size of the stack.
pub fn unused() -> (usize, usize) {
    let (start, size) = (
        bottom(),
        addr_of!(_stack_start).addr() - addr_of!(_stack_end).addr(),
    );
    let mut p = start;
    // SAFETY: as in `paint`; the loop ends at the latest where the stack is in use, because this
    // function's own frame is not all paint, and reading any part of the stack has no effect.
    while p.addr() < addr_of!(_stack_start).addr() && unsafe { p.read_volatile() } == PAINT {
        p = p.wrapping_add(1);
    }
    (p.addr() - start.addr(), size)
}

pub fn log(after: &str) {
    let (free, size) = unused();
    crate::log!("stack: {free} of {size} bytes never used, after {after}");
}
