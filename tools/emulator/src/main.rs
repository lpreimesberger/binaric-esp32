//! Runs the kernel's core on an emulated ESP32-S3, see `run.sh`. The flash is an array in RAM.

#![no_std]
#![no_main]
#![allow(static_mut_refs)] // one thread, no interrupts

#[path = "../../../mldsa87-verify/tests/cases/mod.rs"]
mod cases;

use binaric_embed::EmbedHost;
use core::mem::MaybeUninit;
use esp_println::println;
use kernel_core::app::{App, Layout, Scratch, ARENA};
use kernel_core::cells::SLOT;
use kernel_core::flash::{Flash, CELLS_BASE, SECTOR, STATE_BASE};
use kernel_core::kernel::{AppState, Booted, Config, Kernel, Ownership};
use kernel_core::{Error, Result};

esp_bootloader_esp_idf::esp_app_desc!();

macro_rules! built {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name))
    };
}
static MANIFEST: &[u8] = built!("manifest.bin");
static CELLS: [&[u8]; 2] = [built!("cell0.bin"), built!("cell1.bin")];
const TICKS: i64 = 100;

/// Files from mldsa87-verify, and how many cases of each are valid and invalid.
macro_rules! vectors {
    ($name:literal) => {
        include_bytes!(concat!("../../../mldsa87-verify/tests/vectors/", $name))
    };
}
static VECTORS: [(&str, &[u8], [u32; 2]); 3] = [
    ("ACVP", vectors!("acvp87.bin"), [3, 12]),
    ("Wycheproof", vectors!("wycheproof87.bin"), [71, 163]),
    ("crafted", vectors!("crafted87.bin"), [1, 1]),
];

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("FAIL {}", info);
    loop {}
}

/// The state and the first two cell slots. The other slots are always empty.
const FLASH: usize = (CELLS_BASE - STATE_BASE + 2 * SLOT) as usize;
static mut FLASH_MEM: [u8; FLASH] = [0; FLASH];
/// False: the chip lost its connection. Reads give 0xFF and changes do nothing, without an error.
static mut CONNECTED: bool = true;
/// Where the kernel's own image starts, and its first byte.
const IMAGE: u32 = 0x1_0000;
const IMAGE_MAGIC: u8 = 0xe9;
struct RamFlash;
impl Flash for RamFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        buf.fill(0xff);
        if unsafe { !CONNECTED } {
            return Ok(());
        }
        if off == IMAGE {
            buf[0] = IMAGE_MAGIC;
            return Ok(());
        }
        let at = (off - STATE_BASE) as usize;
        if let Some(mem) = unsafe { FLASH_MEM.get(at..at + buf.len()) } {
            buf.copy_from_slice(mem);
        }
        Ok(())
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        if unsafe { !CONNECTED } {
            return Ok(());
        }
        let at = (off - STATE_BASE) as usize;
        let mem = unsafe { FLASH_MEM.get_mut(at..at + SECTOR as usize) };
        mem.ok_or(Error::Flash)?.fill(0xff);
        Ok(())
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        if unsafe { !CONNECTED } {
            return Ok(());
        }
        let at = (off - STATE_BASE) as usize;
        let mem = unsafe { FLASH_MEM.get_mut(at..at + bytes.len()) };
        for (m, b) in mem.ok_or(Error::Flash)?.iter_mut().zip(bytes) {
            *m &= *b;
        }
        Ok(())
    }
    /// As in the firmware: looks for the kernel's image, through the same `read`.
    fn alive(&mut self) -> Result<()> {
        let mut word = [0; 4];
        self.read(IMAGE, &mut word)?;
        if word[0] == IMAGE_MAGIC {
            Ok(())
        } else {
            Err(Error::Flash)
        }
    }
}

/// The test app uses no hardware.
struct NoHardware;
impl EmbedHost for NoHardware {
    fn stdout_write(&mut self, _: &str) {}
    fn kv_get(&mut self, _: &str) -> i64 {
        0
    }
    fn kv_put(&mut self, _: &str, _: i64) {}
    fn clock_now_ms(&mut self) -> i64 {
        0
    }
}

const fn kernel() -> Kernel<RamFlash> {
    Kernel::new(
        RamFlash,
        Config {
            target: *b"emulator",
            device_id: [0; 8],
        },
    )
}
static mut KERNEL: Kernel<RamFlash> = kernel();
static mut SCRATCH: MaybeUninit<Scratch> = MaybeUninit::uninit();
#[esp_hal::ram(reclaimed)]
static mut ARENA_MEM: MaybeUninit<[u8; ARENA]> = MaybeUninit::uninit();

/// Not inlined, so that its images are not on the stack during `commit` and `load`.
#[inline(never)]
fn run(k: &Kernel<RamFlash>, arena: &[u8; ARENA], layout: &Layout) {
    let mut room = [const { None }; 4];
    let app = App::validate(arena, layout, &k.running().unwrap(), &mut room).unwrap();
    let scratch = unsafe { SCRATCH.write(Scratch::new()) };
    let mut state = 0;
    for tick in 0..TICKS {
        let (ok, err, next) = app.tick(&mut NoHardware, scratch, tick, state).unwrap();
        assert_eq!((ok, err), (true, 0));
        state = next;
    }
    assert_eq!(state, 3 * TICKS);
}

fn check_vectors() {
    for (name, file, expected) in VECTORS {
        let mut seen = [0; 2];
        for (i, c) in cases::cases(file).enumerate() {
            let valid = mldsa87_verify::verify(c.pk, c.msg, c.ctx, c.sig);
            assert_eq!(valid, c.valid, "{name} case {i}");
            seen[usize::from(!valid)] += 1;
        }
        assert_eq!(seen, expected, "{name}");
        println!(
            "vectors passed: {}, {} valid, {} not",
            name, seen[0], seen[1]
        );
    }
}

/// Only the flash survives.
fn restart(k: &mut Kernel<RamFlash>, arena: &mut [u8; ARENA]) {
    static FRESH: Kernel<RamFlash> = kernel();
    unsafe { core::ptr::copy_nonoverlapping(&FRESH, k, 1) };
    arena.fill(0);
}

#[esp_hal::main]
fn main() -> ! {
    // No `esp_hal::init`: it waits for hardware that the emulator lacks.
    kernel_core::self_test::self_test().unwrap();
    println!("self-test passed");
    check_vectors();

    let k = unsafe { &mut KERNEL };
    let arena = unsafe {
        FLASH_MEM.fill(0xff);
        ARENA_MEM.write([0; ARENA])
    };
    let crashes = &mut 0;
    assert_eq!(k.boot(false, crashes), Ok(Booted::Normal));
    assert_eq!(k.load(arena, crashes), None);
    assert_eq!(k.offer(MANIFEST), Ok(0b11));
    for cell in CELLS {
        k.put_cell(cell).unwrap();
    }
    let layout = k.commit(arena, crashes).unwrap();
    run(k, arena, &layout);
    k.confirm().unwrap();
    println!("push passed");

    // A restart with a silent chip, which must not look like a new device.
    restart(k, arena);
    assert_eq!(RamFlash.alive(), Ok(()));
    unsafe { CONNECTED = false };
    assert_eq!(RamFlash.alive(), Err(Error::Flash));
    assert_eq!(k.boot(false, crashes), Err(Error::Flash));
    assert_eq!(k.ownership(), Ownership::Corrupt);
    assert_eq!(k.load(arena, crashes), None);
    unsafe { CONNECTED = true };
    println!("silent chip passed");

    restart(k, arena);
    assert_eq!(k.boot(false, crashes), Ok(Booted::Normal));
    let layout = k.load(arena, crashes).unwrap();
    assert_eq!(k.app_state(), AppState::Confirmed);
    run(k, arena, &layout);
    println!("PASS");
    loop {}
}
