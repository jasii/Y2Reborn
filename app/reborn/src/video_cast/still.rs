//! A silent five-minute AVC still for TVs that refuse /photo.
//! Baseline I_PCM needs no encoder library. One IDR carries the pixels and
//! subsequent P slices skip every block, so the Y2 renders the image once.
pub(super) const SECONDS: u32 = 300;
const MATRIX: [u32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30];

#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    used: u8,
}
impl Bits {
    fn bits(&mut self, n: u32, count: u32) {
        for i in (0..count).rev() {
            if self.used == 0 {
                self.data.push(0);
            }
            if let Some(b) = self.data.last_mut() {
                *b |= (((n >> i) & 1) as u8) << (7 - self.used);
            }
            self.used = (self.used + 1) % 8;
        }
    }
    fn ue(&mut self, n: u32) {
        let width = 32 - (n + 1).leading_zeros();
        self.bits(0, width - 1);
        self.bits(n + 1, width);
    }
    fn finish(mut self) -> Vec<u8> {
        self.bits(1, 1);
        self.data
    }
}

fn parameters(w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    let mut s = Bits::default();
    s.bits(0x6742c028, 32); // constrained baseline, level 4
    for n in [0, 0, 2, 1] {
        s.ue(n);
    } // frame_num 4 bits, POC type 2, one reference
    s.bits(0, 1);
    s.ue(w / 16 - 1);
    s.ue(h / 16 - 1);
    s.bits(0b1100, 4); // progressive, direct inference, no cropping or VUI
    let mut p = Bits::default();
    p.bits(0x68, 8);
    p.bits(0b1100, 4);
    for _ in 0..3 {
        p.ue(0);
    }
    p.bits(0, 3);
    p.bits(0b111100, 6); // zero QP offsets, deblocking control present
    (s.finish(), p.finish())
}

fn slice(data: Vec<u8>, frame: u32, blocks: u32) -> Bits {
    let mut b = Bits { data, used: 0 };
    let idr = frame == 0;
    b.bits(if idr { 0x65 } else { 0x41 }, 8);
    b.ue(0);
    b.ue(if idr { 2 } else { 0 });
    b.ue(0);
    b.bits(frame % 16, 4);
    if idr {
        b.ue(0);
        b.bits(0, 2);
    } else {
        b.bits(0, 3);
    }
    b.ue(0);
    b.ue(1); // default QP, disable deblocking
    if !idr {
        b.ue(blocks);
    }
    b
}

fn pixels(out: Vec<u8>, w: u32, h: u32, width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut b = slice(out, 0, 0);
    let mut block = [0u8; 384];
    for by in (0..height).step_by(16) {
        for bx in (0..width).step_by(16) {
            b.ue(25); // I_PCM, zero pad to byte boundary
            b.used = 0;
            for y in 0..16 {
                for x in 0..16 {
                    let i = (((by + y).min(h - 1) * w + (bx + x).min(w - 1)) * 4) as usize;
                    let [r, g, blue] = [rgba[i], rgba[i + 1], rgba[i + 2]].map(i32::from);
                    // Limited-range BT.709. Neither pixels nor the aligned block
                    // prefix contain a start code, so no emulation bytes are needed.
                    block[(y * 16 + x) as usize] =
                        (16 + ((47 * r + 157 * g + 16 * blue + 128) >> 8)) as u8;
                    if (x | y) & 1 == 0 {
                        let j = ((y / 2) * 8 + x / 2) as usize;
                        block[256 + j] = (128 + ((-26 * r - 87 * g + 113 * blue + 128) >> 8)) as u8;
                        block[320 + j] = (128 + ((112 * r - 102 * g - 10 * blue + 128) >> 8)) as u8;
                    }
                }
            }
            b.data.extend_from_slice(&block);
        }
    }
    b.finish()
}

fn words(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|n| n.to_be_bytes()));
}
fn atom(out: &mut Vec<u8>, name: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    words(out, &[0]);
    out.extend(name);
    body(out);
    let size = (out.len() - at) as u32;
    out[at..at + 4].copy_from_slice(&size.to_be_bytes());
}

fn description(out: &mut Vec<u8>, w: u32, h: u32) {
    words(out, &[0, 1]);
    atom(out, b"avc1", |o| {
        words(o, &[0, 1, 0, 0, 0, 0, w << 16 | h, 72 << 16, 72 << 16, 0]);
        o.extend([0, 1]);
        o.extend([0; 32]);
        o.extend([0, 24, 255, 255]);
        let (s, p) = parameters(w, h);
        atom(o, b"avcC", |o| {
            o.extend([1, s[1], s[2], s[3], 255, 225, 0, s.len() as u8]);
            o.extend(s);
            o.extend([1, 0, p.len() as u8]);
            o.extend(p);
        });
        atom(o, b"colr", |o| o.extend(b"nclx\0\x01\0\x01\0\x01\0"));
    });
}

fn movie(out: &mut Vec<u8>, w: u32, h: u32, sizes: &[u32], offset: u32) {
    atom(out, b"mvhd", |o| {
        words(o, &[0, 0, 0, 1, SECONDS, 65536, 1 << 24, 0, 0]);
        words(o, &MATRIX);
        words(o, &[0, 0, 0, 0, 0, 0, 2]);
    });
    atom(out, b"trak", |o| {
        atom(o, b"tkhd", |o| {
            words(o, &[7, 0, 0, 1, 0, SECONDS, 0, 0, 0, 0]);
            words(o, &MATRIX);
            words(o, &[w << 16, h << 16]);
        });
        atom(o, b"mdia", |o| {
            atom(o, b"mdhd", |o| words(o, &[0, 0, 0, 1, SECONDS, 0x55c40000]));
            atom(o, b"hdlr", |o| {
                words(o, &[0, 0]);
                o.extend(b"vide");
                o.extend([0; 13]);
            });
            atom(o, b"minf", |o| {
                atom(o, b"vmhd", |o| words(o, &[1, 0, 0]));
                atom(o, b"dinf", |o| {
                    atom(o, b"dref", |o| {
                        words(o, &[0, 1]);
                        atom(o, b"url ", |o| words(o, &[1]));
                    })
                });
                atom(o, b"stbl", |o| {
                    atom(o, b"stsd", |o| description(o, w, h));
                    atom(o, b"stts", |o| words(o, &[0, 1, SECONDS, 1]));
                    atom(o, b"stss", |o| words(o, &[0, 1, 1]));
                    atom(o, b"stsc", |o| words(o, &[0, 1, 1, SECONDS, 1]));
                    atom(o, b"stsz", |o| {
                        words(o, &[0, 0, SECONDS]);
                        words(o, sizes);
                    });
                    atom(o, b"stco", |o| words(o, &[0, 1, offset]));
                });
            });
        });
    });
}

pub(super) fn encode(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || w > 1280 || h > 720 || rgba.len() != (w * h * 4) as usize {
        return Err("Invalid photo dimensions".into());
    }
    let (width, height) = (w.next_multiple_of(16), h.next_multiple_of(16));
    // Each aligned I_PCM block needs 384 samples and two header bytes.
    // Write slices straight into the MP4 allocation, including the IDR.
    let blocks = width * height / 256;
    let mut out = Vec::with_capacity(blocks as usize * 386 + 8192);
    atom(&mut out, b"ftyp", |o| {
        o.extend(b"isom\0\0\x02\0isomiso2avc1mp41")
    });
    let mut sizes = Vec::with_capacity(SECONDS as usize);
    let offset = out.len() as u32 + 8;
    atom(&mut out, b"mdat", |o| {
        for frame in 0..SECONDS {
            let at = o.len();
            words(o, &[0]);
            let data = std::mem::take(o);
            *o = if frame == 0 {
                pixels(data, w, h, width, height, rgba)
            } else {
                slice(data, frame, blocks).finish()
            };
            let size = (o.len() - at) as u32;
            sizes.push(size);
            o[at..at + 4].copy_from_slice(&(size - 4).to_be_bytes());
        }
    });
    atom(&mut out, b"moov", |o| {
        movie(o, width, height, &sizes, offset)
    });
    Ok(out)
}
