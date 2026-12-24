mod common;
use common::{entry, SimFlash};
use kernel_core::cells::*;
use kernel_core::flash::*;
use kernel_core::manifest::{Entry, MAX_CELL_LEN};
use kernel_core::{Error, Hash};

/// The documented slot layout: magic, length, blob_hash at 8..40, zeros to 64, then the bytes.
const HEAD: usize = 64;

/// Bytes that differ for every `n`.
fn blob(n: u32, len: usize) -> Vec<u8> {
    let mut b: Vec<u8> = (0..len as u32).map(|i| (i * 7 + n) as u8).collect();
    let id = n.to_le_bytes();
    let k = len.min(4);
    b[..k].copy_from_slice(&id[..k]);
    b
}
fn put(f: &mut SimFlash, b: &[u8]) -> Entry {
    let e = entry(1, b);
    write(f, &e, b, |_| false).unwrap();
    e
}
/// Where a slot starts in `SimFlash::mem`.
fn at(slot: u32) -> usize {
    (CELLS_BASE - STATE_BASE + slot * SLOT) as usize
}
fn get(f: &mut SimFlash, e: &Entry) -> Option<Vec<u8>> {
    let slot = find(f, e).unwrap()?;
    let mut out = vec![0; e.len as usize];
    read(f, slot, e, &mut out).unwrap();
    Some(out)
}
fn holds(f: &mut SimFlash, b: &[u8]) -> bool {
    let got = get(f, &entry(1, b));
    assert!(got.is_none() || got.as_deref() == Some(b));
    got.is_some()
}
/// A store with every slot taken by a small cell, in slot order.
fn full() -> (SimFlash, Vec<Vec<u8>>) {
    let mut f = SimFlash::new();
    let mut hashes: Vec<Hash> = vec![];
    let blobs: Vec<_> = (0..SLOTS).map(|n| blob(n, 9)).collect();
    for b in &blobs {
        let e = entry(1, b);
        write(&mut f, &e, b, |h| hashes.contains(h)).unwrap();
        hashes.push(e.blob_hash);
    }
    f.power_on();
    (f, blobs)
}

#[test]
fn write_then_find_and_read() {
    let blobs: Vec<_> = [1, 3, 4, 255, 256, 257, 4_032, 4_033, 8_127, 8_128]
        .iter()
        .enumerate()
        .map(|(n, len)| blob(n as u32 + 1, *len))
        .collect();
    let mut f = SimFlash::new();
    let mut hashes: Vec<Hash> = vec![];
    for b in &blobs {
        let e = entry(1, b);
        assert_eq!(find(&mut f, &e), Ok(None));
        write(&mut f, &e, b, |h| hashes.contains(h)).unwrap();
        hashes.push(e.blob_hash);
    }
    for b in &blobs {
        assert!(holds(&mut f, b), "length {}", b.len());
    }
    assert!(f.largest_read <= MAX_CELL_LEN as usize);
}

#[test]
fn the_slot_layout_is_as_documented() {
    let mut f = SimFlash::new();
    let b = blob(1, 5);
    let e = put(&mut f, &b);
    let slot = at(find(&mut f, &e).unwrap().unwrap());
    let mut want = [&b"BCEL"[..], &5u32.to_le_bytes(), &e.blob_hash].concat();
    want.resize(HEAD, 0);
    want.extend(&b);
    want.extend([0xFF; 3]);
    assert_eq!(f.mem[slot..slot + want.len()], want);
}

/// Up to version 0.2, slots were 32 KB, and a new kernel must still find the app.
#[test]
fn cells_from_the_old_larger_slots_are_found() {
    let mut f = SimFlash::new();
    let blobs = [blob(1, 300), blob(2, 8_128), blob(3, 20_000), blob(4, 9)];
    for (n, b) in blobs.iter().enumerate() {
        let e = entry(1, b);
        let head = [
            &b"BCEL"[..],
            &e.len.to_le_bytes(),
            &e.blob_hash,
            &[0; 24],
            b,
        ]
        .concat();
        let slot = n * 32 * 1024 + at(0);
        f.mem[slot..slot + head.len()].copy_from_slice(&head);
    }
    for b in [&blobs[0], &blobs[1], &blobs[3]] {
        assert!(holds(&mut f, b), "length {}", b.len());
    }
    // Too long for this version: not found, and not confused with something else.
    assert_eq!(find(&mut f, &entry(1, &blobs[2])), Err(Error::Malformed));
}

/// Old, longer contents must not get in the way of a new cell.
#[test]
fn slots_are_reused_after_longer_cells() {
    let mut f = SimFlash::new();
    let old = blob(1, 8_128);
    put(&mut f, &old);
    for (n, len) in [(2, 5), (3, 4_032), (4, 4_033), (5, 8_128)] {
        let b = blob(n, len);
        let e = put(&mut f, &b);
        assert_eq!(find(&mut f, &e), Ok(Some(0)));
        assert!(holds(&mut f, &b), "length {len}");
        assert!(!holds(&mut f, &old));
    }
}

#[test]
fn wrong_bytes_never_reach_flash() {
    let mut f = SimFlash::new();
    let good = blob(1, 100);
    let e = entry(1, &good);
    let mut flipped = good.clone();
    flipped[99] ^= 1;
    for bad in [&flipped[..], &good[..99], &[]] {
        assert_eq!(
            write(&mut f, &e, bad, |_| false),
            Err(Error::HashMismatch),
            "{} bytes",
            bad.len()
        );
    }
    assert_eq!(f.mutations, 0);
}

#[test]
fn inconsistent_sizes_are_errors() {
    let mut f = SimFlash::new();
    let b = blob(1, 100);
    let e = put(&mut f, &b);
    let before = f.mutations;
    let with = |len| Entry { len, ..e };
    for len in [0, MAX_CELL_LEN + 1, SLOT, u32::MAX - 63, u32::MAX] {
        let e = with(len);
        assert_eq!(find(&mut f, &e), Err(Error::Malformed), "length {len}");
        assert_eq!(read(&mut f, 0, &e, &mut [0; 100]), Err(Error::Malformed));
        assert_eq!(write(&mut f, &e, &b, |_| false), Err(Error::Malformed));
    }
    // The hash is right but the length is not: the good copy must survive.
    for len in [1, 99, 101, MAX_CELL_LEN] {
        assert_eq!(find(&mut f, &with(len)), Ok(None));
        let r = write(&mut f, &with(len), &b, |_| true);
        assert_eq!(r, Err(Error::Malformed), "length {len}");
    }
    for n in [0, 99, 101] {
        let r = read(&mut f, 0, &e, &mut vec![0; n]);
        assert_eq!(r, Err(Error::Malformed), "{n} bytes of room");
    }
    for slot in [SLOTS, u32::MAX / SLOT + 1, u32::MAX] {
        let r = read(&mut f, slot, &e, &mut [0; 100]);
        assert_eq!(r, Err(Error::Malformed), "slot {slot}");
    }
    // A cell that is too long, with an honest entry.
    let long = blob(2, MAX_CELL_LEN as usize + 1);
    let r = write(&mut f, &entry(1, &long), &long, |_| false);
    assert_eq!(r, Err(Error::Malformed));
    assert_eq!(f.mutations, before);
    assert!(holds(&mut f, &b));
}

#[test]
fn writing_a_present_cell_is_free() {
    let mut f = SimFlash::new();
    let b = blob(1, 5_000);
    let e = put(&mut f, &b);
    let before = f.mutations;
    for in_use in [false, true] {
        write(&mut f, &e, &b, |_| in_use).unwrap();
    }
    assert_eq!(f.mutations, before);
}

#[test]
fn in_use_cells_survive() {
    let (mut f, blobs) = full();
    let kept: Vec<&Vec<u8>> = (0..256).filter(|i| i % 4 != 1).map(|i| &blobs[i]).collect();
    assert_eq!(kept.len(), 192);
    let hashes: Vec<Hash> = kept.iter().map(|b| kernel_core::hash(b)).collect();
    for n in 0..200 {
        let b = blob(1_000 + n, 1 + n as usize * 40);
        write(&mut f, &entry(1, &b), &b, |h| hashes.contains(h)).unwrap();
        assert!(holds(&mut f, &b));
    }
    for b in kept {
        assert!(holds(&mut f, b));
    }
}

#[test]
fn a_full_store_is_an_error() {
    let (mut f, blobs) = full();
    let b = blob(1_000, 9);
    let r = write(&mut f, &entry(1, &b), &b, |_| true);
    assert_eq!((r, f.mutations), (Err(Error::Flash), 0));
    // One free slot is enough, wherever it is.
    for i in [0, 127, 255] {
        let mut f = f.clone();
        let free = kernel_core::hash(&blobs[i]);
        write(&mut f, &entry(1, &b), &b, |h| *h != free).unwrap();
        assert_eq!(find(&mut f, &entry(1, &b)), Ok(Some(i as u32)));
    }
}

/// Cuts every mutation of writing `b`, at every byte that matters, then finishes the job.
fn cut_everywhere(base: &SimFlash, b: &[u8], in_use: &[Hash], others: &[Vec<u8>]) {
    let e = entry(1, b);
    let used = |h: &Hash| in_use.contains(h);
    let mut whole = base.clone();
    whole.power_on();
    write(&mut whole, &e, b, used).unwrap();
    assert!(holds(&mut whole, b));
    let lands = (0..=HEAD).chain([2_048, SECTOR as usize - 1, SECTOR as usize]);
    for (cut, land) in (0..whole.mutations).flat_map(|c| lands.clone().map(move |l| (c, l))) {
        let mut f = base.clone();
        f.power_on();
        (f.cut_at, f.land) = (Some(cut), Some(land));
        assert!(write(&mut f, &e, b, used).is_err());
        f.power_on();
        // `holds` also checks that a cell which is found reads back.
        let found = holds(&mut f, b);
        if cut + 1 < whole.mutations {
            assert!(!found, "cut {cut}, {land} bytes: present before its header");
        }
        for o in others {
            assert!(holds(&mut f, o), "cut {cut}, {land} bytes: lost another");
        }
        write(&mut f, &e, b, used).unwrap();
        assert!(holds(&mut f, b), "cut {cut}, {land} bytes: no recovery");
    }
}

#[test]
fn every_power_cut_is_absent_or_whole() {
    // The only free slot is between two cells in use, and holds a two-sector cell.
    let (mut f, mut blobs) = full();
    let hashes: Vec<Hash> = blobs.iter().map(|b| kernel_core::hash(b)).collect();
    let old = blob(500, 4_100);
    write(&mut f, &entry(1, &old), &old, |h| *h != hashes[7]).unwrap();
    let in_use: Vec<Hash> = hashes
        .into_iter()
        .filter(|h| *h != kernel_core::hash(&blobs[7]))
        .collect();
    blobs.remove(7);
    let near = [
        blobs[0].clone(),
        blobs[6].clone(),
        blobs[7].clone(),
        blobs[62].clone(),
    ];
    for len in [1, 4, 7, 4_033] {
        cut_everywhere(&f, &blob(600, len), &in_use, &near);
    }
}

/// `find` checks the content anyway, so the tests above cannot see the order.
#[test]
fn the_header_is_written_last() {
    let b = blob(1, 7);
    let e = entry(1, &b);
    // One erase, the body, its last partial word, then the header.
    for (cut, header_started) in [(1, false), (2, false), (3, true)] {
        let mut f = SimFlash::new();
        (f.cut_at, f.land) = (Some(cut), Some(4));
        assert!(write(&mut f, &e, &b, |_| false).is_err());
        let blank = f.mem[at(0)..at(0) + HEAD].iter().all(|b| *b == 0xFF);
        assert_eq!(blank, !header_started, "cut {cut}");
    }
}

#[test]
fn every_power_cut_during_a_repair_is_absent_or_whole() {
    let (mut f, blobs) = full();
    let hashes: Vec<Hash> = blobs.iter().map(|b| kernel_core::hash(b)).collect();
    f.mem[at(7) + HEAD] ^= 1;
    // Once its header is erased, the slot no longer says what it held, so it counts as free.
    let near = [blobs[6].clone(), blobs[8].clone()];
    cut_everywhere(&f, &blobs[7], &hashes, &near);
}

#[test]
fn damaged_content_is_absent_and_repairable() {
    for len in [9, 700] {
        let b = blob(1, len);
        for i in [0, len / 2, len - 1] {
            let mut f = SimFlash::new();
            let e = put(&mut f, &b);
            f.mem[at(0) + HEAD + i] ^= 1;
            assert_eq!(find(&mut f, &e), Ok(None), "byte {i}");
            let r = read(&mut f, 0, &e, &mut vec![0; len]);
            assert_eq!(r, Err(Error::HashMismatch), "byte {i}");
            // Still marked in use: only its own damaged slot may be rewritten.
            write(&mut f, &e, &b, |h| *h == e.blob_hash).unwrap();
            assert_eq!(find(&mut f, &e), Ok(Some(0)));
            assert!(holds(&mut f, &b));
        }
    }
}

#[test]
fn a_repair_uses_the_damaged_slot_even_when_others_are_free() {
    let (mut f, blobs) = full();
    f.mem[at(40) + HEAD] ^= 1;
    let e = entry(1, &blobs[40]);
    write(&mut f, &e, &blobs[40], |_| false).unwrap();
    assert_eq!(find(&mut f, &e), Ok(Some(40)));
    assert!(blobs.iter().all(|b| holds(&mut f, b)));
}

#[test]
fn a_damaged_header_is_absent_and_repairable() {
    let b = blob(1, 9);
    let mut good = SimFlash::new();
    let e = put(&mut good, &b);
    for i in 0..HEAD {
        for bits in [1, 0xFF] {
            let mut f = good.clone();
            f.mem[at(0) + i] ^= bits;
            assert_eq!(find(&mut f, &e), Ok(None), "byte {i}");
            write(&mut f, &e, &b, |_| false).unwrap();
            assert!(holds(&mut f, &b), "byte {i}");
        }
    }
    // A length no arithmetic survives.
    good.mem[at(0) + 4..at(0) + 8].fill(0xFF);
    assert_eq!(find(&mut good, &e), Ok(None));
}

#[test]
fn a_damaged_copy_does_not_hide_a_good_one() {
    let mut good = SimFlash::new();
    let b = blob(1, 300);
    let e = put(&mut good, &b);
    let n = HEAD + b.len();
    good.mem.copy_within(at(0)..at(0) + n, at(5));
    for (bad, want) in [(0, 5), (5, 0)] {
        let mut f = good.clone();
        f.power_on();
        f.mem[at(bad) + HEAD + 299] ^= 1;
        assert_eq!(find(&mut f, &e), Ok(Some(want)));
        write(&mut f, &e, &b, |_| false).unwrap();
        assert_eq!(f.mutations, 0);
    }
}

#[test]
fn a_lookup_reads_only_headers_until_the_hash_matches() {
    let (mut f, blobs) = full();
    f.bytes_read = 0;
    f.largest_read = 0;
    assert_eq!(find(&mut f, &entry(1, &blob(1_000, 9))), Ok(None));
    assert_eq!(f.bytes_read, SLOTS as usize * HEAD);
    let big = blob(1_001, 8_128);
    put(&mut f, &big);
    f.largest_read = 0;
    find(&mut f, &entry(1, &big)).unwrap().unwrap();
    find(&mut f, &entry(1, &blobs[255])).unwrap().unwrap();
    assert!(f.largest_read <= 256);
}

#[test]
fn flash_errors_are_reported_not_taken_for_absence() {
    let mut f = SimFlash::new();
    let b = blob(1, 9);
    let e = put(&mut f, &b);
    f.dead = true;
    assert_eq!(find(&mut f, &e), Err(Error::Flash));
    assert_eq!(read(&mut f, 0, &e, &mut [0; 9]), Err(Error::Flash));
    assert_eq!(write(&mut f, &e, &b, |_| false), Err(Error::Flash));
    assert_eq!(erase_all(&mut f), Err(Error::Flash));
}

fn all_blank(f: &SimFlash) -> bool {
    f.mem[at(0)..at(SLOTS)].iter().all(|b| *b == 0xFF)
}

#[test]
fn erase_all_clears_every_slot_and_nothing_else() {
    let mut f = SimFlash::new();
    f.mem.fill(0);
    erase_all(&mut f).unwrap();
    assert!(all_blank(&f));
    assert!(f.mem[..at(0)].iter().all(|b| *b == 0));
    assert!(f.largest_read <= 256);
    let before = f.mutations;
    erase_all(&mut f).unwrap();
    assert_eq!(f.mutations, before, "a blank store needs no erases");
}

/// An interrupted erase leaves contents behind a blank header.
#[test]
fn erase_all_looks_past_the_header() {
    for i in [0, 63, 64, 255, 256, 4_095, 4_096, SLOT as usize - 1] {
        for slot in [0, 63] {
            let mut f = SimFlash::new();
            f.mem[at(slot) + i] = 0xFE;
            erase_all(&mut f).unwrap();
            assert!(all_blank(&f), "slot {slot}, byte {i}");
            assert!((1..=8).contains(&f.mutations));
        }
    }
}

#[test]
fn an_interrupted_erase_all_makes_progress() {
    let mut f = SimFlash::new();
    f.mem[at(0)..].fill(0);
    let mut rounds = 0;
    loop {
        f.power_on();
        f.cut_at = Some(20); // power never lasts longer than this
        if erase_all(&mut f).is_ok() {
            break;
        }
        rounds += 1;
        assert!(rounds <= SLOTS, "no progress");
    }
    assert!(all_blank(&f));
}

/// A worn chip can report success for a write that did nothing.
#[test]
fn a_write_that_did_not_land_is_an_error() {
    let b = blob(1, 5_001); // two sectors, and a last word that is written on its own
    let e = entry(1, &b);
    let mut clean = SimFlash::new();
    put(&mut clean, &b);
    assert_eq!(clean.mutations, 5); // 2 erases, the words, the last word, the header
    for n in 0..clean.mutations {
        let mut f = SimFlash::new();
        f.drop_at = Some(n);
        // The slot was blank already, so a lost erase does no harm.
        let want = if n < 2 { Ok(()) } else { Err(Error::Flash) };
        assert_eq!(write(&mut f, &e, &b, |_| false), want, "mutation {n}");
        assert_eq!(holds(&mut f, &b), want.is_ok(), "mutation {n}");
        write(&mut f, &e, &b, |_| false).unwrap();
        assert!(holds(&mut f, &b), "retry after mutation {n}");
    }
}

#[test]
fn an_erase_that_did_not_happen_is_an_error() {
    let mut full = SimFlash::new();
    put(&mut full, &blob(1, 8_000)); // two sectors
    for n in 0..2 {
        let mut f = full.clone();
        f.power_on();
        f.drop_at = Some(n);
        assert_eq!(erase_all(&mut f), Err(Error::Flash), "erase {n}");
        erase_all(&mut f).unwrap();
        assert!(f.mem.iter().all(|b| *b == 0xFF), "repeat after erase {n}");
    }
}
