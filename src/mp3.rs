//! MPEG audio frame sync: cuts the station's raw MP3 byte stream into whole frames.
//!
//! The web player (`/live`) forwards the upstream's MP3 bytes untouched, but every
//! browser must start on a frame boundary and receive only whole frames. [`Framer`] finds
//! the frame headers (sync word plus a valid header, confirmed by the next frame's header
//! before it locks on), and after that follows the stream frame by frame, falling back to
//! a search whenever a header is missing (garbage, a cut).

use std::time::Duration;

/// Bytes kept from a header to the end of its frame at most (Layer II, 384 kbps, 8 kHz
/// with padding is the longest possible frame: 6913 bytes).
const MAX_FRAME: usize = 7_000;

/// What a frame header says about its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Frame length in bytes, header included.
    pub len: usize,
    /// PCM samples per channel the frame decodes to.
    pub samples: u32,
    pub sample_rate: u32,
    /// Version, layer and sample rate bits: the same for every frame of a stream.
    key: u16,
}

impl Header {
    /// Parses the four bytes at the start of a frame; `None` if they are not a header.
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 4 || b[0] != 0xFF || b[1] & 0xE0 != 0xE0 {
            return None;
        }
        let version = (b[1] >> 3) & 3; // 0: MPEG 2.5, 1: reserved, 2: MPEG 2, 3: MPEG 1
        let layer = (b[1] >> 1) & 3; // 0: reserved, 1: III, 2: II, 3: I
        let bitrate_idx = usize::from(b[2] >> 4);
        let rate_idx = usize::from((b[2] >> 2) & 3);
        let padding = usize::from((b[2] >> 1) & 1);
        let emphasis = b[3] & 3;
        // Free-format (0) and "bad" (15) bitrates, reserved fields: not a usable header.
        if version == 1 || layer == 0 || bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
            return None;
        }
        if emphasis == 2 {
            return None;
        }
        let mpeg1 = version == 3;
        let kbps: u32 = match (mpeg1, layer) {
            (true, 3) => [
                0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
            ],
            (true, 2) => [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
            ],
            (true, _) => [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ],
            (false, 3) => [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
            ],
            (false, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        }[bitrate_idx];
        let sample_rate = [44_100, 48_000, 32_000][rate_idx]
            >> match version {
                3 => 0,
                2 => 1,
                _ => 2,
            };
        let bits_per_sec = kbps as usize * 1000;
        let rate = sample_rate as usize;
        let (len, samples) = match layer {
            3 => ((12 * bits_per_sec / rate + padding) * 4, 384),
            2 => (144 * bits_per_sec / rate + padding, 1152),
            _ if mpeg1 => (144 * bits_per_sec / rate + padding, 1152),
            _ => (72 * bits_per_sec / rate + padding, 576),
        };
        Some(Self {
            len,
            samples,
            sample_rate,
            key: (u16::from(b[1] & 0xFE) << 8) | u16::from(b[2] & 0x0C),
        })
    }

    fn same_stream(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// Whole frames cut from the stream: they start at a frame header and end at a frame end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frames {
    pub bytes: Vec<u8>,
    pub count: usize,
    /// Audio duration of these frames.
    pub duration: Duration,
}

/// Incremental frame finder over arbitrary network chunks.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
    /// The stream's header, once two consecutive frames confirmed it.
    locked: Option<Header>,
    /// Bytes skipped without finding a frame, since the last whole frame (or the start).
    unsynced: usize,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes thrown away since the last whole frame. Grows without bound on a stream
    /// that is not MPEG audio at all.
    pub fn unsynced(&self) -> usize {
        self.unsynced
    }

    /// Takes the next network chunk; returns the whole frames completed by it (empty
    /// when it only completed part of one).
    pub fn push(&mut self, chunk: &[u8]) -> Frames {
        self.buf.extend_from_slice(chunk);
        let mut out = Frames::default();
        let mut micros = 0u64;
        let mut pos = 0;
        while self.buf.len() - pos >= 4 {
            let lock = self.locked;
            let here =
                Header::parse(&self.buf[pos..]).filter(|h| lock.is_none_or(|l| h.same_stream(&l)));
            let Some(h) = here else {
                // Not a header (or the stream changed format): search from here.
                if self.locked.take().is_none() {
                    pos += 1;
                    self.unsynced += 1;
                }
                continue;
            };
            // A sync word can occur inside audio data, and a frame can be cut short:
            // a frame counts only when the next frame's header follows where it ends.
            if self.buf.len() - pos < h.len + 4 {
                break; // the rest is in the next chunk
            }
            match Header::parse(&self.buf[pos + h.len..]) {
                Some(next) if next.same_stream(&h) => {
                    out.bytes.extend_from_slice(&self.buf[pos..pos + h.len]);
                    out.count += 1;
                    micros += u64::from(h.samples) * 1_000_000 / u64::from(h.sample_rate);
                    pos += h.len;
                    self.locked = Some(h);
                    self.unsynced = 0;
                }
                _ => {
                    self.locked = None;
                    pos += 1;
                    self.unsynced += 1;
                }
            }
        }
        self.buf.drain(..pos);
        // Never hold more than one frame's worth while waiting for the rest of it.
        if self.buf.len() > MAX_FRAME {
            let skip = self.buf.len() - MAX_FRAME;
            self.buf.drain(..skip);
            self.unsynced += skip;
            self.locked = None;
        }
        out.duration = Duration::from_micros(micros);
        out
    }
}

/// A test MPEG-1 Layer III frame (128 kbps, 44.1 kHz): a valid header, then `fill` bytes.
/// `padded` frames are 418 bytes long, others 417.
#[cfg(test)]
pub fn test_frame(padded: bool, fill: u8) -> Vec<u8> {
    let mut f = vec![0xFF, 0xFB, 0x90 | if padded { 2 } else { 0 }, 0x64];
    f.resize(if padded { 418 } else { 417 }, fill);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_parse_lengths_and_durations() {
        // The station's format: MPEG-1 Layer III, 128 kbps, 44.1 kHz.
        let h = Header::parse(&[0xFF, 0xFB, 0x90, 0x64]).unwrap();
        assert_eq!((h.len, h.samples, h.sample_rate), (417, 1152, 44_100));
        assert_eq!(Header::parse(&[0xFF, 0xFB, 0x92, 0x64]).unwrap().len, 418);
        // MPEG-1 Layer III, 320 kbps, 48 kHz.
        assert_eq!(Header::parse(&[0xFF, 0xFB, 0xE4, 0x00]).unwrap().len, 960);
        // MPEG-2 Layer III, 64 kbps, 22.05 kHz: 576 samples.
        let h = Header::parse(&[0xFF, 0xF3, 0x80, 0x00]).unwrap();
        assert_eq!((h.len, h.samples, h.sample_rate), (208, 576, 22_050));
        // MPEG-1 Layer II, 192 kbps, 48 kHz.
        assert_eq!(Header::parse(&[0xFF, 0xFD, 0xA4, 0x00]).unwrap().len, 576);
        // Layer I, 32 kbps, 32 kHz.
        let h = Header::parse(&[0xFF, 0xFF, 0x18, 0x00]).unwrap();
        assert_eq!((h.len, h.samples), (48, 384));
        // Not headers: no sync, reserved version/layer, free and bad bitrate, bad rate,
        // reserved emphasis, too short.
        for bad in [
            [0xFE, 0xFB, 0x90, 0x00],
            [0xFF, 0xEB, 0x90, 0x00],
            [0xFF, 0xF9, 0x90, 0x00],
            [0xFF, 0xFB, 0x00, 0x00],
            [0xFF, 0xFB, 0xF0, 0x00],
            [0xFF, 0xFB, 0x9C, 0x00],
            [0xFF, 0xFB, 0x90, 0x02],
        ] {
            assert_eq!(Header::parse(&bad), None, "{bad:02X?}");
        }
        assert_eq!(Header::parse(&[0xFF, 0xFB, 0x90]), None);
    }

    /// Ten frames, alternating padding, each filled with its own index.
    fn stream() -> (Vec<u8>, Vec<Vec<u8>>) {
        let frames: Vec<Vec<u8>> = (0..10).map(|i| test_frame(i % 3 == 0, i as u8)).collect();
        (frames.concat(), frames)
    }

    #[test]
    fn starts_on_a_frame_boundary_after_garbage_and_odd_chunks() {
        let (audio, frames) = stream();
        // Garbage in front, with a false sync word in it (a valid header whose "next
        // frame" is not there) and half a frame from before we connected.
        let mut input = vec![0x00, 0xFF, 0xFB, 0x90, 0x64, 0x11, 0x22];
        input.extend_from_slice(&frames[0][200..]);
        input.extend_from_slice(&audio);
        // A frame is only let out once the next header is there: add the 11th's.
        input.extend_from_slice(&test_frame(false, 10)[..4]);
        for chunk_size in [1, 3, 100, 417, 1000, 4096] {
            let mut framer = Framer::new();
            let mut got = Vec::new();
            let mut count = 0;
            let mut duration = Duration::ZERO;
            for chunk in input.chunks(chunk_size) {
                let out = framer.push(chunk);
                // Every output starts on a header and holds whole frames only.
                if !out.bytes.is_empty() {
                    assert!(Header::parse(&out.bytes).is_some(), "chunk {chunk_size}");
                }
                count += out.count;
                duration += out.duration;
                got.extend_from_slice(&out.bytes);
            }
            assert_eq!(got, audio, "chunk size {chunk_size}");
            assert_eq!(count, 10);
            assert_eq!(duration, Duration::from_micros(10 * 26_122));
            assert_eq!(framer.unsynced(), 0, "chunk size {chunk_size}");
        }
    }

    #[test]
    fn skipped_bytes_are_counted_until_a_frame_comes_out() {
        let mut framer = Framer::new();
        assert!(framer.push(&[0x12; 300]).bytes.is_empty());
        assert_eq!(
            framer.unsynced(),
            297,
            "the last 3 bytes may start a header"
        );
        let mut two = test_frame(false, 1);
        two.extend_from_slice(&test_frame(false, 2));
        assert_eq!(framer.push(&two).count, 1);
        assert_eq!(framer.unsynced(), 0);
    }

    #[test]
    fn resynchronises_after_a_cut() {
        let (audio, frames) = stream();
        let mut input = audio[..frames[0].len() * 2 + 100].to_vec(); // 2.x frames
        input.extend_from_slice(&[0xAA; 50]); // the network cut a frame short
        input.extend_from_slice(&audio);
        input.extend_from_slice(&test_frame(false, 10)[..4]);
        let mut framer = Framer::new();
        let mut got = Vec::new();
        for chunk in input.chunks(333) {
            got.extend_from_slice(&framer.push(chunk).bytes);
        }
        // The two whole frames, then the whole second copy; never the damaged frame.
        let mut want = audio[..frames[0].len() + frames[1].len()].to_vec();
        want.extend_from_slice(&audio);
        assert_eq!(got, want);
    }

    #[test]
    fn a_stream_that_is_not_mp3_is_noticed() {
        let mut framer = Framer::new();
        let noise: Vec<u8> = (0..100_000u32).map(|i| (i * 7 + 3) as u8 & 0x7F).collect();
        for chunk in noise.chunks(4096) {
            assert!(framer.push(chunk).bytes.is_empty());
        }
        assert!(framer.unsynced() > 99_000);
        assert!(framer.buf.len() <= MAX_FRAME);
    }
}
