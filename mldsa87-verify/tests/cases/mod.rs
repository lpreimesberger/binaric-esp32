//! Reads the files in `vectors/`; the format is in vectors/convert.py. `no_std`, because
//! tools/emulator checks the same files on the emulated device.
use mldsa87_verify::{PK_LEN, SIG_LEN};

pub struct Case<'a> {
    pub valid: bool,
    pub pk: &'a [u8; PK_LEN],
    pub msg: &'a [u8],
    pub ctx: &'a [u8],
    pub sig: &'a [u8; SIG_LEN],
}

pub struct Cases<'a> {
    rest: &'a [u8],
    left: usize,
    pk: Option<&'a [u8; PK_LEN]>,
}

pub fn cases(rest: &[u8]) -> Cases<'_> {
    let mut c = Cases {
        rest,
        left: 0,
        pk: None,
    };
    c.left = c.len();
    c
}

impl<'a> Cases<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        head
    }
    fn len(&mut self) -> usize {
        u32::from_le_bytes(self.take(4).try_into().unwrap()) as usize
    }
    fn field(&mut self) -> &'a [u8] {
        let n = self.len();
        self.take(n)
    }
}

impl<'a> Iterator for Cases<'a> {
    type Item = Case<'a>;
    fn next(&mut self) -> Option<Case<'a>> {
        if self.left == 0 {
            assert!(self.rest.is_empty());
            return None;
        }
        self.left -= 1;
        let valid = self.take(1)[0] == 1;
        // No key: the one of the case before.
        let pk = self.field();
        if !pk.is_empty() {
            self.pk = Some(pk.try_into().unwrap());
        }
        Some(Case {
            valid,
            pk: self.pk.unwrap(),
            msg: self.field(),
            ctx: self.field(),
            sig: self.field().try_into().unwrap(),
        })
    }
}
