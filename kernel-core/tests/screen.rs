//! The picture as the PC gets it.
use kernel_core::proto::screen::*;
use kernel_core::proto::MAX_PAYLOAD;
use kernel_core::Error;

fn head(pixels: Pixels) -> Head {
    Head {
        width: 400,
        height: 300,
        pixels,
        frame: 0x0102_0304,
    }
}

#[test]
fn all_parts_together_are_the_picture() {
    for (pixels, len, parts) in [(Pixels::Mono, 15_000, 15), (Pixels::Rgb565, 240_000, 235)] {
        let head = head(pixels);
        assert_eq!(head.len(), len);
        let all: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
        let mut got: Vec<u8> = vec![];
        for i in 0..parts {
            let mut out = [0xAA; MAX_PAYLOAD];
            let n = answer(&mut out, &head, i, &all);
            assert_eq!(out[0], 0);
            let (h, bytes) = Head::decode(&out[1..n]).unwrap();
            assert_eq!(h, head);
            got.extend(bytes);
        }
        assert!(got == all);
        let mut out = [0; MAX_PAYLOAD];
        assert_eq!(answer(&mut out, &head, parts, &all), 1);
        assert_eq!(out[0], Error::BadRequest as u8);
    }
}

#[test]
fn damaged_requests_and_replies_are_refused() {
    assert_eq!(part(&[2, 1]), Ok(258));
    for bad in [&[][..], &[1], &[0, 0, 0]] {
        assert_eq!(part(bad), Err(Error::BadRequest));
    }
    let mut b = head(Pixels::Mono).encode();
    assert_eq!(Head::decode(&b[..8]), Err(Error::Malformed));
    b[4] = 3;
    assert_eq!(Head::decode(&b), Err(Error::Malformed));
}
