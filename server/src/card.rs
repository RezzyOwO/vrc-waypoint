//! The per-invite link preview image (1200x630 PNG) with the invite code drawn into it.
//!
//! No image or font crates: the static card (logo, texts, empty code panel) is an 8-bit
//! palette image stored run-length encoded, the code characters are pre-rendered alpha
//! masks (JetBrains Mono, 60x100 cells), and the PNG is written with uncompressed deflate
//! blocks, so a request costs a few milliseconds of CPU.

pub const W: usize = 1200;
pub const H: usize = 630;

const TEMPLATE: &[u8] = include_bytes!("../assets/card.rle");
const PALETTE: &[u8] = include_bytes!("../assets/card.pal");
const GLYPHS: &[u8] = include_bytes!("../assets/card.glyphs");
/// Characters in `GLYPHS`, in order; one 60x100 alpha mask each.
const CHARS: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ-";
const CELL_W: usize = 60;
const CELL_H: usize = 100;
/// Top-left of the first code character in the card.
const ORIGIN: (usize, usize) = (270, 356);
/// First palette entry of the 64-step ramp from the panel colour to the pearl text colour.
const RAMP: u8 = 190;

/// The card for an invite code like `ABCDE-FGHJK` (other characters are left blank).
pub fn render(code: &str) -> Vec<u8> {
    let mut px = Vec::with_capacity(W * H);
    for c in TEMPLATE.chunks_exact(3) {
        let n = u16::from_le_bytes([c[0], c[1]]) as usize;
        px.resize(px.len() + n, c[2]);
    }
    px.resize(W * H, 0);
    for (i, ch) in code.bytes().take(11).enumerate() {
        let Some(g) = CHARS.iter().position(|c| *c == ch.to_ascii_uppercase()) else {
            continue;
        };
        let mask = &GLYPHS[g * CELL_W * CELL_H..(g + 1) * CELL_W * CELL_H];
        let x0 = ORIGIN.0 + i * CELL_W;
        for y in 0..CELL_H {
            for x in 0..CELL_W {
                let a = mask[y * CELL_W + x] as u32;
                if a > 0 {
                    px[(ORIGIN.1 + y) * W + x0 + x] = RAMP + ((a * 63 + 127) / 255) as u8;
                }
            }
        }
    }
    png(&px)
}

fn png(px: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((W + 1) * H);
    for row in px.chunks_exact(W) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        z.push(u8::from(chunks.peek().is_none()));
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(W as u32).to_be_bytes());
    ihdr.extend_from_slice(&(H as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 3, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"PLTE", &PALETTE[..PALETTE.len() / 3 * 3]);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for c in data.chunks(5552) {
        for x in c {
            a += *x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for x in data {
        crc ^= *x as u32;
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_png() {
        let p = render("XKQMR-47TXD");
        assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
        assert!(p.len() > W * H);
        if let Ok(path) = std::env::var("CARD_OUT") {
            std::fs::write(path, &p).unwrap();
        }
    }
}
