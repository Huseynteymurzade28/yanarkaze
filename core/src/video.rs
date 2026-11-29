//! A 1-bit video for the 128x64 OLED, as `tools/badapple.py` writes it: every frame is the
//! XOR against the one before, run-length coded (the format is described in that script).

/// The video built in, when the `video` feature is on and `assets/badapple.bin` exists.
#[cfg(video_data)]
pub(crate) const DATA: Option<&[u8]> = Some(include_bytes!("../assets/badapple.bin"));
#[cfg(not(video_data))]
pub(crate) const DATA: Option<&[u8]> = None;

const MAGIC: &[u8; 4] = b"BAPL";
const HEADER: usize = 8;

pub(crate) struct Video<'a> {
    data: &'a [u8],
    pos: usize,
    pub frames: u16,
    pub fps: u8,
}

impl<'a> Video<'a> {
    /// Checks the header; `None` if it is not a video.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        if data.len() < HEADER || &data[..4] != MAGIC || data[6] == 0 {
            return None;
        }
        Some(Video { data, pos: HEADER, frames: u16::from_le_bytes([data[4], data[5]]), fps: data[6] })
    }

    /// Turns `fb`, which holds the previous frame (black before the first), into the next
    /// one. `false` if the stream ends or is damaged in the middle of the frame.
    pub fn next(&mut self, fb: &mut [u8]) -> bool {
        let mut i = 0;
        while i < fb.len() {
            let Some(&token) = self.data.get(self.pos) else { return false };
            self.pos += 1;
            let n = match token {
                0x00..=0x3F => token as usize + 1,
                0x40..=0x7F => token as usize - 0x3F,
                _ => token as usize - 0x7F,
            };
            let Some(span) = fb.get_mut(i..i + n) else { return false };
            match token {
                0x00..=0x3F => {}
                0x40..=0x7F => span.iter_mut().for_each(|b| *b ^= 0xFF),
                _ => {
                    let Some(bytes) = self.data.get(self.pos..self.pos + n) else { return false };
                    span.iter_mut().zip(bytes).for_each(|(b, x)| *b ^= x);
                    self.pos += n;
                }
            }
            i += n;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_skips_flips_and_literals() {
        // Two frames of 8 bytes: [skip 2, flip 3, literal 3] then [literal 1, skip 7].
        let data = [b'B', b'A', b'P', b'L', 2, 0, 30, 0, 0x01, 0x42, 0x82, 1, 2, 3, 0x80, 0x0F, 0x06];
        let mut v = Video::new(&data).unwrap();
        assert_eq!((v.frames, v.fps), (2, 30));
        let mut fb = [0u8; 8];
        assert!(v.next(&mut fb));
        assert_eq!(fb, [0, 0, 0xFF, 0xFF, 0xFF, 1, 2, 3]);
        assert!(v.next(&mut fb));
        assert_eq!(fb, [0x0F, 0, 0xFF, 0xFF, 0xFF, 1, 2, 3]);
        assert!(!v.next(&mut fb)); // the end
    }

    #[test]
    fn rejects_damage() {
        assert!(Video::new(b"BAPL\x01\x00").is_none());
        assert!(Video::new(b"NOPE\x01\x00\x1e\x00").is_none());
        // A run past the end of the frame, and a literal cut short.
        let mut fb = [0u8; 4];
        assert!(!Video::new(b"BAPL\x01\x00\x1e\x00\x07").unwrap().next(&mut fb));
        assert!(!Video::new(b"BAPL\x01\x00\x1e\x00\x83\x01").unwrap().next(&mut fb));
    }
}
