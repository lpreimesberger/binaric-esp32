//! What an app may be and do (§6 step 3, §8). The policy is the same for every owner.

use crate::manifest::{Manifest, MAX_CELLS, MAX_TOTAL};
use crate::{Error, Result};
use binaric_embed::{
    vm_exec, EmbedError, EmbedHost, HostArg, HostResult, HwGrants, ResourceId, SliceResolver,
    ValType, VmScratch, XipImage,
};

pub const ARENA: usize = MAX_TOTAL as usize;
pub const EFFECTS: u64 = binaric_embed::EFFECT_HW;
pub const GRANTS: HwGrants = HwGrants {
    touch: 1,
    audio: 1,
    led: 1,
    display: 1,
    ..HwGrants::NONE
};
const CAPS: [ResourceId; 4] = [
    ResourceId::Touch(0),
    ResourceId::Audio(0),
    ResourceId::Led(0),
    ResourceId::Display(0),
];
/// The firmware runs apps in a `VmScratch<160, 1024>`.
const MAX_REGS: u16 = 160;
const FUEL: u64 = 100_000;
/// Upstream's `MAX_TYPES`: no valid image nests channel types deeper than its type table holds.
const MAX_NESTING: usize = 32;

/// Where each cell sits in the arena, in manifest order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Offset and length.
    pub spans: [(u32, u32); MAX_CELLS],
    pub count: usize,
    pub root: usize,
}

/// The validated images; `images[root]` is the entry. Unused places repeat image 0.
/// About 35 KB, on the caller's stack.
pub struct App<'a> {
    images: [XipImage<'a>; MAX_CELLS],
    count: usize,
    root: usize,
    has_state: bool,
}

impl<'a> App<'a> {
    /// Checks every cell and the root's signature. The caller has checked the blob hashes.
    pub fn validate(arena: &'a [u8], layout: &Layout, m: &Manifest) -> Result<Self> {
        let count = m.count(); // 1..=MAX_CELLS
        if layout.count != count
            || layout.root >= count
            || m.entry(layout.root).core_hash != m.root()
        {
            return Err(Error::Malformed);
        }
        let mut images = [image(arena, layout, m, 0)?; MAX_CELLS];
        for (i, slot) in images.iter_mut().enumerate().take(count).skip(1) {
            *slot = image(arena, layout, m, i)?;
        }
        let has_state = check_entry(&images[layout.root])?;
        Ok(Self {
            images,
            count,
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
        let root = &self.images[self.root];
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
            &SliceResolver(&self.images[..self.count]),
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

fn image<'a>(arena: &'a [u8], layout: &Layout, m: &Manifest, i: usize) -> Result<XipImage<'a>> {
    let (at, len) = layout.spans[i];
    let bytes = arena
        .get(at as usize..)
        .and_then(|b| b.get(..len as usize))
        .ok_or(Error::Malformed)?;
    if nests_too_deep(bytes) {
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
