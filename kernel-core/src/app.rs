//! What an app may be and do (§6 step 3, §8). The policy is the same for every owner.

use crate::manifest::{Manifest, MAX_CELLS, MAX_TOTAL};
use crate::{Error, Result};
use binaric_embed::{
    vm_exec, EmbedError, EmbedHost, EmbedResolver, HostArg, HostResult, HwGrants, ResourceId,
    ValType, VmScratch, XipImage, BIRC_MAGIC, BIRC_VERSION, FLAG_SUM_TYPES, MAX_SUMS,
    MAX_SUM_FIELDS, MAX_SUM_VARIANTS,
};

pub const ARENA: usize = MAX_TOTAL as usize;
pub const EFFECTS: u64 = binaric_embed::EFFECT_HW;
pub const GRANTS: HwGrants = HwGrants {
    touch: 1,
    audio: 1,
    led: 1,
    display: 1,
    // The host decides which devices on the bus an app reaches.
    i2c: 1,
    ..HwGrants::NONE
};
const CAPS: [ResourceId; 5] = [
    ResourceId::Touch(0),
    ResourceId::Audio(0),
    ResourceId::Led(0),
    ResourceId::Display(0),
    ResourceId::I2c(0),
];
/// What apps run in: registers for one chain of calls, and bytes for strings and buffers.
pub type Scratch = VmScratch<384, 16_384>;
/// For one cell.
const MAX_REGS: u16 = 160;
const FUEL: u64 = 100_000;
/// Upstream's `MAX_TYPES`: no valid image nests channel types deeper than its type table holds.
const MAX_NESTING: usize = 32;
/// Total weight of one image's sum types, see `sums_fit`. The heaviest Binaric sample weighs 55.
const MAX_SUM_WEIGHT: u32 = 256;

/// Where each cell sits in the arena, in manifest order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Offset and length.
    pub spans: [(u32, u32); MAX_CELLS],
    pub count: usize,
    pub root: usize,
}

/// Room for a validated cell, about 5 KB.
pub type Slot<'a> = Option<XipImage<'a>>;

/// The validated images, sorted by hash like the manifest.
struct Images<'s, 'a>(&'s [Slot<'a>]);

impl EmbedResolver for Images<'_, '_> {
    fn resolve(&self, hash: &[u8; 32]) -> Option<&XipImage<'_>> {
        let i = self
            .0
            .binary_search_by(|s| s.as_ref().map(|i| &i.core_hash).cmp(&Some(hash)))
            .ok()?;
        self.0[i].as_ref()
    }
}

pub struct App<'s, 'a> {
    images: Images<'s, 'a>,
    root: usize,
    has_state: bool,
}

/// `App::validate` without keeping anything.
pub fn check(arena: &[u8], layout: &Layout, m: &Manifest) -> Result<()> {
    walk(arena, layout, m, |_, _| Ok(())).map(|_| ())
}

/// Checks every cell and the root's signature, and hands on each image. Returns whether the app
/// has a state.
fn walk<'a>(
    arena: &'a [u8],
    layout: &Layout,
    m: &Manifest,
    mut keep: impl FnMut(usize, XipImage<'a>) -> Result<()>,
) -> Result<bool> {
    let count = m.count(); // 1..=MAX_CELLS
    if layout.count != count || layout.root >= count || m.entry(layout.root).core_hash != m.root() {
        return Err(Error::Malformed);
    }
    let mut entry = Err(Error::BadEntry);
    for i in 0..count {
        let image = image(arena, layout, m, i)?;
        if i == layout.root {
            entry = check_entry(&image);
        }
        keep(i, image)?;
    }
    entry // last, so that a bad cell is reported first
}

impl<'s, 'a> App<'s, 'a> {
    /// Checks every cell and the root's signature. The caller has checked the blob hashes.
    /// `room` needs a place for every cell.
    pub fn validate(
        arena: &'a [u8],
        layout: &Layout,
        m: &Manifest,
        room: &'s mut [Slot<'a>],
    ) -> Result<Self> {
        let room = room.get_mut(..m.count()).ok_or(Error::Malformed)?;
        let has_state = walk(arena, layout, m, |i, image| {
            room[i] = Some(image);
            Ok(())
        })?;
        Ok(Self {
            images: Images(room),
            root: layout.root,
            has_state,
        })
    }

    /// One tick: returns (ok, err, next state). Any VM error is `Error::AppFailed`.
    pub fn tick<const R: usize, const S: usize>(
        &self,
        host: &mut dyn EmbedHost,
        scratch: &mut VmScratch<R, S>,
        tick: i64,
        state: i64,
    ) -> Result<(bool, i64, i64)> {
        let root = self.images.0[self.root].as_ref().ok_or(Error::AppFailed)?;
        let types = root.arg_slice();
        let caps = types.len() - 1 - usize::from(self.has_state);
        let mut args = [HostArg::I64(0); CAPS.len() + 2];
        for (arg, ty) in args.iter_mut().zip(types) {
            if let ValType::Cap(r) = ty {
                *arg = HostArg::Cap(*r);
            }
        }
        args[caps] = HostArg::I64(tick);
        args[caps + 1] = HostArg::I64(state); // cut off below if there is none
        let out = vm_exec(
            root,
            &args[..types.len()],
            host,
            &self.images,
            scratch,
            FUEL,
        )
        .map_err(|_| Error::AppFailed)?;
        match (out.as_slice().get(caps..), self.has_state) {
            (Some(&[HostResult::Bool(ok), HostResult::I64(err)]), false) => Ok((ok, err, 0)),
            (Some(&[HostResult::Bool(ok), HostResult::I64(err), HostResult::I64(next)]), true) => {
                Ok((ok, err, next))
            }
            _ => Err(Error::AppFailed),
        }
    }
}

/// Whether reading a type in `bytes` could recurse more than `MAX_NESTING` deep.
///
/// The VM decodes a typed channel as `08 <family> <message type>` and calls itself for the
/// message type before it checks anything else, so 32 KB of `08 0D 08 0D ...` overflows the
/// device's stack. That is the only recursion there whose depth is not already bounded by a
/// table size. Depth d needs an 08 at d offsets two apart, wherever the type is, so looking for
/// such a run finds every case without parsing. It can also refuse a harmless constant that
/// repeats an 08 in every second byte more than 32 times; such an app is only not installed.
fn nests_too_deep(bytes: &[u8]) -> bool {
    let mut runs = [0; 2]; // the current run at even and at odd offsets
    bytes.iter().enumerate().any(|(i, b)| {
        let run = &mut runs[i % 2];
        *run = if *b == 8 { *run + 1 } else { 0 };
        *run > MAX_NESTING
    })
}

/// Whether the image's sum types are cheap to walk.
///
/// A sum may name earlier sums many times over. The VM walks that as a tree, when it loads some
/// instructions and at every call, and charges no fuel for it: each level can cost 16 times the
/// one before, so sixteen levels would never finish. A sum therefore weighs 1 plus its fields,
/// with earlier sums counted in full each time. A channel type nested d deep adds d, because the
/// VM searches its type table again at each depth.
///
/// Types elsewhere in an image can only name these sums, and each list, value and instruction
/// that does is limited by a table size or by fuel. They multiply the cost, but cannot compound
/// it. A tick that is still too slow meets the watchdog, like any other hung app.
fn sums_fit(bytes: &[u8]) -> bool {
    sum_weight(bytes).is_some_and(|w| w <= MAX_SUM_WEIGHT)
}

/// The total, or None if it is over the limit or the image is not one the VM would accept.
fn sum_weight(mut b: &[u8]) -> Option<u32> {
    let b = &mut b;
    if take::<4>(b)? != BIRC_MAGIC || take::<1>(b)? != [BIRC_VERSION] {
        return None;
    }
    let [flags] = take(b)?;
    take::<42>(b)?; // core_hash, effects, register count
    if flags & FLAG_SUM_TYPES == 0 {
        return Some(0);
    }
    let mut weights = [0; MAX_SUMS];
    let mut total = 0;
    for i in 0..count(b, MAX_SUMS)? {
        let mut weight = 1;
        for _ in 0..count(b, MAX_SUM_VARIANTS)? {
            for _ in 0..count(b, MAX_SUM_FIELDS)? {
                weight += type_weight(b, &weights[..i])?;
                if weight > MAX_SUM_WEIGHT {
                    return None; // also keeps the sums far from overflowing
                }
            }
        }
        weights[i] = weight;
        total += weight;
    }
    Some(total)
}

/// Reads one type, which may name only the `earlier` sums.
fn type_weight(b: &mut &[u8], earlier: &[u32]) -> Option<u32> {
    let (mut weight, mut depth) = (0, 0);
    loop {
        let [tag] = take(b)?;
        weight += match tag {
            0 | 1 | 2 | 4 | 7 => 1,        // i64, bool, str, bytes, buf
            3 => take::<1>(b).map(|_| 1)?, // a plain cap
            6 => take::<3>(b).map(|_| 1)?, // a numbered cap
            5 => *earlier.get(u16::from_le_bytes(take(b)?) as usize)?,
            8 if depth < MAX_NESTING as u32 => {
                take::<1>(b)?; // tx or rx; the message type follows
                depth += 1;
                weight += depth;
                continue;
            }
            _ => return None,
        };
        return Some(weight);
    }
}

fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = b.split_first_chunk()?;
    *b = rest;
    Some(*head)
}
fn count(b: &mut &[u8], max: usize) -> Option<usize> {
    let n = u16::from_le_bytes(take(b)?) as usize;
    (n <= max).then_some(n)
}

fn image<'a>(arena: &'a [u8], layout: &Layout, m: &Manifest, i: usize) -> Result<XipImage<'a>> {
    let (at, len) = layout.spans[i];
    let bytes = arena
        .get(at as usize..)
        .and_then(|b| b.get(..len as usize))
        .ok_or(Error::Malformed)?;
    if nests_too_deep(bytes) || !sums_fit(bytes) {
        return Err(Error::BadImage);
    }
    let image = XipImage::validate(bytes, EFFECTS).map_err(|e| match e {
        EmbedError::EffectPolicyDenied { .. } => Error::PolicyDenied,
        _ => Error::BadImage,
    })?;
    if image.core_hash != m.entry(i).core_hash {
        return Err(Error::HashMismatch);
    }
    image
        .check_grants(&GRANTS)
        .map_err(|_| Error::PolicyDenied)?;
    if image.num_regs > MAX_REGS {
        return Err(Error::BadImage);
    }
    Ok(image)
}

/// `(caps..., i64 tick[, i64 state]) -> (same caps in order, bool, i64[, i64 state])`.
/// Returns whether there is a state.
fn check_entry(root: &XipImage) -> Result<bool> {
    let (args, results) = (root.arg_slice(), root.result_slice());
    let is_cap = |t: &&ValType| matches!(t, ValType::Cap(_));
    let n = args.iter().take_while(is_cap).count();
    let (caps, numbers) = args.split_at(n);
    let allowed = |i: usize| {
        matches!(caps[i], ValType::Cap(r) if CAPS.contains(&r)) && !caps[..i].contains(&caps[i])
    };
    let has_state = numbers.len() == 2;
    let tail: &[ValType] = if has_state {
        &[ValType::Bool, ValType::I64, ValType::I64]
    } else {
        &[ValType::Bool, ValType::I64]
    };
    let ok = (0..n).all(allowed)
        && matches!(numbers, [ValType::I64] | [ValType::I64, ValType::I64])
        && results.strip_prefix(caps) == Some(tail);
    ok.then_some(has_state).ok_or(Error::BadEntry)
}
