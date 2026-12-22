//! Official NIST ACVP vectors, Wycheproof vectors, and agreement with the `fips204` crate.
use fips204::ml_dsa_87::{PrivateKey, PublicKey, KG};
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};
use mldsa87_verify::{verify, PK_LEN, SIG_LEN};

struct Case<'a> {
    valid: bool,
    pk: &'a [u8; PK_LEN],
    msg: &'a [u8],
    ctx: &'a [u8],
    sig: &'a [u8; SIG_LEN],
}

/// Reads the format described in vectors/convert.py.
fn cases(mut b: &[u8]) -> Vec<Case<'_>> {
    fn take<'a>(b: &mut &'a [u8], n: usize) -> &'a [u8] {
        let (head, tail) = b.split_at(n);
        *b = tail;
        head
    }
    fn len(b: &mut &[u8]) -> usize {
        u32::from_le_bytes(take(b, 4).try_into().unwrap()) as usize
    }
    fn field<'a>(b: &mut &'a [u8]) -> &'a [u8] {
        let n = len(b);
        take(b, n)
    }
    let mut out: Vec<Case> = Vec::new();
    for _ in 0..len(&mut b) {
        let valid = take(&mut b, 1)[0] == 1;
        let pk = match field(&mut b) {
            [] => out.last().unwrap().pk,
            pk => pk.try_into().unwrap(),
        };
        let (msg, ctx) = (field(&mut b), field(&mut b));
        let sig = field(&mut b).try_into().unwrap();
        out.push(Case {
            valid,
            pk,
            msg,
            ctx,
            sig,
        });
    }
    assert!(b.is_empty());
    out
}

/// Checks every case; returns (accepted, rejected).
fn run(file: &[u8]) -> (usize, usize) {
    let (mut accepted, mut rejected) = (0, 0);
    for (i, c) in cases(file).iter().enumerate() {
        assert_eq!(verify(c.pk, c.msg, c.ctx, c.sig), c.valid, "case {i}");
        let expected = reference(c.pk, c.msg, c.ctx, c.sig);
        assert_eq!(expected, c.valid, "fips204, case {i}");
        *(if c.valid {
            &mut accepted
        } else {
            &mut rejected
        }) += 1;
    }
    (accepted, rejected)
}

fn reference(pk: &[u8; PK_LEN], msg: &[u8], ctx: &[u8], sig: &[u8; SIG_LEN]) -> bool {
    PublicKey::try_from_bytes(*pk).is_ok_and(|k| k.verify(msg, sig, ctx))
}

/// Deterministic generator (splitmix64), so a failure can be repeated.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn key(rng: &mut Rng) -> ([u8; PK_LEN], PrivateKey) {
    let (pk, sk) = KG::keygen_from_seed(&rng.bytes(32).try_into().unwrap());
    (pk.into_bytes(), sk)
}

fn sign(rng: &mut Rng, sk: &PrivateKey, msg: &[u8], ctx: &[u8]) -> [u8; SIG_LEN] {
    sk.try_sign_with_seed(&rng.bytes(32).try_into().unwrap(), msg, ctx)
        .unwrap()
}

#[test]
fn nist_acvp() {
    assert_eq!(run(include_bytes!("vectors/acvp87.bin")), (3, 12));
}

#[test]
fn wycheproof() {
    assert_eq!(run(include_bytes!("vectors/wycheproof87.bin")), (71, 163));
}

#[test]
fn accepts_what_fips204_signs() {
    let mut rng = Rng(1);
    for i in 0..100 {
        let (pk, sk) = key(&mut rng);
        let n = [0, 1, 135, 136, 137, 4096][i % 6] + rng.below(2) * rng.below(300);
        let msg = rng.bytes(n);
        let n = [0, 1, 254, 255][i % 4];
        let ctx = rng.bytes(n);
        let sig = sign(&mut rng, &sk, &msg, &ctx);
        assert!(verify(&pk, &msg, &ctx, &sig), "case {i}");
    }
}

#[test]
fn rejects_an_overlong_context() {
    let mut rng = Rng(2);
    let (pk, sk) = key(&mut rng);
    let sig = sign(&mut rng, &sk, b"m", &[7; 255]);
    assert!(verify(&pk, b"m", &[7; 255], &sig));
    assert!(!verify(&pk, b"m", &[7; 256], &sig));
    assert!(!verify(&pk, b"m", &[7; 511], &sig));
    // 256 + 255 and 256 + 0 would pass if the length were cut to one byte.
    let empty = sign(&mut rng, &sk, b"m", b"");
    assert!(!verify(&pk, b"m", &[0; 256], &empty));
}

/// Moving bytes between context and message must not keep a signature valid.
#[test]
fn context_and_message_are_separate() {
    let mut rng = Rng(3);
    let (pk, sk) = key(&mut rng);
    let sig = sign(&mut rng, &sk, b"cd", b"ab");
    assert!(verify(&pk, b"cd", b"ab", &sig));
    assert!(!verify(&pk, b"bcd", b"a", &sig));
    assert!(!verify(&pk, b"d", b"abc", &sig));
    assert!(!verify(&pk, b"abcd", b"", &sig));
}

/// Every single-byte change of a signature, public key, message and context is refused.
#[test]
fn rejects_every_changed_byte() {
    let mut rng = Rng(4);
    let (pk, sk) = key(&mut rng);
    let (msg, ctx) = (rng.bytes(64), rng.bytes(16));
    let sig = sign(&mut rng, &sk, &msg, &ctx);
    let bit = |rng: &mut Rng| 1u8 << rng.below(8);
    for i in 0..SIG_LEN {
        let mut s = sig;
        s[i] ^= bit(&mut rng);
        assert!(!verify(&pk, &msg, &ctx, &s), "signature byte {i}");
    }
    for i in 0..PK_LEN {
        let mut p = pk;
        p[i] ^= bit(&mut rng);
        assert!(!verify(&p, &msg, &ctx, &sig), "key byte {i}");
    }
    for i in 0..msg.len() {
        let mut m = msg.clone();
        m[i] ^= bit(&mut rng);
        assert!(!verify(&pk, &m, &ctx, &sig), "message byte {i}");
    }
    for i in 0..ctx.len() {
        let mut c = ctx.clone();
        c[i] ^= bit(&mut rng);
        assert!(!verify(&pk, &msg, &c, &sig), "context byte {i}");
    }
}

/// Hostile input: garbage, and signatures with damaged hints. The verdict must be the reference's.
#[test]
fn agrees_with_fips204_on_hostile_input() {
    const HINT: usize = SIG_LEN - 83; // 75 positions, then 8 running counts
    let mut rng = Rng(5);
    let (pk, sk) = key(&mut rng);
    let good = sign(&mut rng, &sk, b"m", b"c");
    for i in 0..4000 {
        let mut p = pk;
        let mut s = good;
        match i % 8 {
            0 => s = rng.bytes(SIG_LEN).try_into().unwrap(),
            1 => p = rng.bytes(PK_LEN).try_into().unwrap(),
            2 => s = [[0, 0xff][rng.below(2)]; SIG_LEN],
            3 => s[HINT..].copy_from_slice(&rng.bytes(83)),
            4 => s[SIG_LEN - 8 + rng.below(8)] = rng.next() as u8,
            5 => {
                let at = HINT + rng.below(74);
                s.swap(at, at + 1);
            }
            6 => {
                let at = HINT + rng.below(74);
                s[at + 1] = s[at];
            }
            // 20-bit coefficients of z at and around the ends of their range
            _ => {
                let at = 64 + rng.below(7 * 640 - 3);
                s[at..at + 3].fill([0, 0xff][rng.below(2)]);
            }
        }
        assert_eq!(
            verify(&p, b"m", b"c", &s),
            reference(&p, b"m", b"c", &s),
            "case {i}"
        );
    }
}
