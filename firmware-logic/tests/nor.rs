use firmware_logic::nor::{Nor, NorFlash, BOUNCE, IMAGE, IMAGE_MAGIC};
use kernel_core::flash::{Flash, CELLS_BASE, CELLS_END, SECTOR, STATE_BASE};
use kernel_core::kernel::{Booted, Config, Kernel, Ownership};
use kernel_core::owners::encode_claim;
use kernel_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct Chip {
    mem: Vec<u8>,
    /// Offset and length of every erase and write.
    changes: Vec<(u32, u32)>,
    reads: Vec<(u32, u32)>,
    /// Reads succeed without giving any data.
    mute: bool,
    fail: bool,
}

/// Checks what the real driver demands.
#[derive(Clone)]
struct Fake(Rc<RefCell<Chip>>);
impl Fake {
    fn new() -> Self {
        let mut mem = vec![0xFF; CELLS_END as usize + 64];
        mem[IMAGE as usize] = IMAGE_MAGIC;
        Self(Rc::new(RefCell::new(Chip {
            mem,
            ..Chip::default()
        })))
    }
}
fn aligned(off: u32, buf: &[u8]) {
    assert_eq!(off % 4, 0);
    assert_eq!(buf.len() % 4, 0);
    assert_eq!(buf.as_ptr() as usize % 4, 0);
    assert!(buf.len() <= BOUNCE);
}
impl Nor for Fake {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        aligned(off, buf);
        assert!(buf.iter().all(|b| *b == 0), "not cleared");
        let mut c = self.0.borrow_mut();
        c.reads.push((off, buf.len() as u32));
        if c.fail {
            return Err(Error::Flash);
        }
        if !c.mute {
            buf.copy_from_slice(&c.mem[off as usize..][..buf.len()]);
        }
        Ok(())
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        aligned(off, bytes);
        let mut c = self.0.borrow_mut();
        c.changes.push((off, bytes.len() as u32));
        for (m, b) in c.mem[off as usize..].iter_mut().zip(bytes) {
            *m &= *b;
        }
        Ok(())
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        assert_eq!(off % SECTOR, 0);
        let mut c = self.0.borrow_mut();
        c.changes.push((off, SECTOR));
        c.mem[off as usize..][..SECTOR as usize].fill(0xFF);
        if c.fail {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
}

#[test]
fn nothing_outside_the_two_partitions_is_touched() {
    let chip = Fake::new();
    let mut f = NorFlash::new(chip.clone(), || {});
    let mut buf = [0; 8];
    for off in [
        0,
        0x8000,
        IMAGE,
        STATE_BASE - 4,
        STATE_BASE - 1,
        CELLS_END - 4,
        CELLS_END,
        u32::MAX - 3,
        u32::MAX,
    ] {
        assert_eq!(f.read(off, &mut buf), Err(Error::Flash), "{off:x}");
        assert_eq!(f.write(off, &buf), Err(Error::Flash), "{off:x}");
    }
    for off in [
        0,
        IMAGE,
        STATE_BASE - SECTOR,
        STATE_BASE + 4,
        CELLS_END - 4,
        CELLS_END,
        0xFFFF_F000,
        u32::MAX,
    ] {
        assert_eq!(f.erase_sector(off), Err(Error::Flash), "{off:x}");
    }
    let mut all = vec![0; (CELLS_END - STATE_BASE) as usize + 1];
    assert_eq!(f.read(STATE_BASE, &mut all), Err(Error::Flash));
    assert!(chip.0.borrow().reads.is_empty() && chip.0.borrow().changes.is_empty());

    all.pop();
    f.read(STATE_BASE, &mut all).unwrap();
    f.read(CELLS_END, &mut []).unwrap();
    f.erase_sector(STATE_BASE).unwrap();
    f.erase_sector(CELLS_END - SECTOR).unwrap();
    f.write(CELLS_END - 8, &buf).unwrap();
}

#[test]
fn any_alignment_reads_the_right_bytes() {
    let chip = Fake::new();
    for (i, b) in chip.0.borrow_mut().mem[STATE_BASE as usize..][..2048]
        .iter_mut()
        .enumerate()
    {
        *b = (i * 7 + i / 256) as u8;
    }
    let mut f = NorFlash::new(chip.clone(), || {});
    for off in 0..6 {
        for len in [
            0, 1, 2, 3, 4, 5, 64, 251, 252, 253, 255, 256, 257, 511, 513, 1000,
        ] {
            for shift in 0..4 {
                let mut buf = vec![0xAA; len + shift + 1];
                f.read(STATE_BASE + off, &mut buf[shift..shift + len])
                    .unwrap();
                let from = (STATE_BASE + off) as usize;
                assert_eq!(
                    buf[shift..shift + len],
                    chip.0.borrow().mem[from..from + len]
                );
                assert!(buf[..shift].iter().all(|b| *b == 0xAA) && buf[shift + len] == 0xAA);
            }
        }
    }
}

#[test]
fn writes_take_unaligned_buffers_but_not_offsets() {
    let chip = Fake::new();
    let mut f = NorFlash::new(chip.clone(), || {});
    let data: Vec<u8> = (0..1021).map(|i| i as u8).collect();
    for shift in 0..4 {
        f.erase_sector(CELLS_BASE).unwrap();
        f.write(CELLS_BASE + 4, &data[shift..shift + 1016]).unwrap();
        let mut back = vec![0; 1016];
        f.read(CELLS_BASE + 4, &mut back).unwrap();
        assert_eq!(back, data[shift..shift + 1016]);
    }
    assert_eq!(f.write(CELLS_BASE + 1, &data[..4]), Err(Error::Flash));
    assert_eq!(f.write(CELLS_BASE, &data[..5]), Err(Error::Flash));
}

#[test]
fn a_driver_that_gives_nothing_reads_as_zero() {
    let chip = Fake::new();
    let mut f = NorFlash::new(chip.clone(), || {});
    let mut buf = [0xE9; 300];
    chip.0.borrow_mut().mute = true;
    f.read(STATE_BASE, &mut buf).unwrap();
    assert_eq!(buf, [0; 300]);
    chip.0.borrow_mut().fail = true;
    buf.fill(0xE9);
    assert_eq!(f.read(STATE_BASE, &mut buf), Err(Error::Flash));
    assert_eq!(buf, [0; 300]);
}

#[test]
fn alive_asks_the_chip_every_time() {
    let chip = Fake::new();
    let mut f = NorFlash::new(chip.clone(), || {});
    f.alive().unwrap();
    f.alive().unwrap();
    assert_eq!(chip.0.borrow().reads, [(IMAGE, 4); 2]);
    chip.0.borrow_mut().mute = true;
    assert_eq!(f.alive(), Err(Error::Flash));
    chip.0.borrow_mut().mute = false;
    f.alive().unwrap();
    chip.0.borrow_mut().mem[IMAGE as usize] = 0xFF; // what a lost connection gives
    assert_eq!(f.alive(), Err(Error::Flash));
    chip.0.borrow_mut().mem[IMAGE as usize] = IMAGE_MAGIC;
    chip.0.borrow_mut().fail = true;
    assert_eq!(f.alive(), Err(Error::Flash));
}

#[test]
fn the_pulse_comes_after_every_erase_and_alive() {
    let (chip, pulses) = (Fake::new(), Cell::new(0));
    let mut f = NorFlash::new(chip.clone(), || pulses.set(pulses.get() + 1));
    f.erase_sector(STATE_BASE).unwrap();
    f.alive().unwrap();
    assert_eq!(pulses.get(), 2);
    chip.0.borrow_mut().fail = true;
    f.erase_sector(STATE_BASE).unwrap_err();
    f.alive().unwrap_err();
    assert_eq!(pulses.get(), 4);
}

/// The kernel's whole flash traffic obeys the driver's rules, and a reset feeds the watchdog.
#[test]
fn a_kernel_runs_on_it() {
    let (chip, pulses) = (Fake::new(), Rc::new(Cell::new(0)));
    let config = || Config {
        target: *b"fnk0104\0",
        device_id: [1; 8],
    };
    let start = || {
        let p = pulses.clone();
        let flash = NorFlash::new(chip.clone(), move || p.set(p.get() + 1));
        let mut k = Box::new(Kernel::new(flash, config()));
        assert_eq!(k.boot(false, &mut 0), Ok(Booted::Normal));
        k
    };
    let mut k = start();
    assert_eq!(k.ownership(), Ownership::Unclaimed);
    let mut claim = vec![0; kernel_core::owners::MAX_CLAIM];
    let n = encode_claim(&mut claim, 5, &[[7; kernel_core::sig::PK_LEN]]).unwrap();
    k.accept_claim(&claim[..n], &mut 0).unwrap();
    let mut k = start();
    assert_eq!(k.ownership(), Ownership::Claimed);

    chip.0.borrow_mut().mem[CELLS_BASE as usize..CELLS_END as usize].fill(0);
    pulses.set(0);
    k.factory_reset(&mut 0).unwrap();
    assert!(pulses.get() >= (CELLS_END - CELLS_BASE) / SECTOR);
    assert_eq!(start().ownership(), Ownership::Unclaimed);
    for (off, len) in &chip.0.borrow().changes {
        assert!(*off >= STATE_BASE && off + len <= CELLS_END);
    }
}
