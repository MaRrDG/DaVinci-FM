//! ICY in-band metadata (SHOUTcast / Icecast): the song title, read from the same
//! connection as the audio.
//!
//! Asked with `Icy-MetaData: 1`, a station answers `icy-metaint: N` and then sends N audio
//! bytes, one length byte L, L * 16 bytes of metadata (`StreamTitle='...';`, padded with
//! NULs; L is 0 when nothing changed), N audio bytes again, and so on. [`Demux`] takes the
//! network chunks as they come, wherever those boundaries fall, and gives back the pure
//! audio (what the decoder and the web listeners get) and the titles.

/// `icy-metaint` values outside this range are not believed (the audio would be cut up).
const METAINT_RANGE: std::ops::RangeInclusive<usize> = 512..=1_048_576;
/// The longest metadata block the length byte can announce (255 * 16).
#[cfg(test)]
const MAX_BLOCK: usize = 255 * 16;

#[derive(Debug)]
enum Phase {
    /// This many audio bytes until the next length byte.
    Audio(usize),
    /// The next byte is a length byte.
    Length,
    /// Collecting a metadata block of this many bytes.
    Meta(usize),
}

/// Splits an ICY stream into audio and metadata.
#[derive(Debug)]
pub struct Demux {
    metaint: usize,
    phase: Phase,
    block: Vec<u8>,
}

impl Demux {
    /// A demuxer for a response's `icy-metaint` header value; `None` when the header is
    /// missing or not a sensible number (the stream is then plain audio).
    pub fn from_header(value: Option<&str>) -> Option<Self> {
        let metaint = value?.trim().parse::<usize>().ok()?;
        METAINT_RANGE.contains(&metaint).then(|| Self::new(metaint))
    }

    pub fn new(metaint: usize) -> Self {
        Self {
            metaint,
            phase: Phase::Audio(metaint),
            block: Vec::new(),
        }
    }

    /// Takes one network chunk: its audio bytes are appended to `audio`, in order. Returns
    /// the raw `StreamTitle` of the last metadata block this chunk completed, if it had one.
    pub fn push(&mut self, mut chunk: &[u8], audio: &mut Vec<u8>) -> Option<String> {
        let mut title = None;
        while !chunk.is_empty() {
            match self.phase {
                Phase::Audio(left) => {
                    let n = left.min(chunk.len());
                    audio.extend_from_slice(&chunk[..n]);
                    chunk = &chunk[n..];
                    self.phase = if n == left {
                        Phase::Length
                    } else {
                        Phase::Audio(left - n)
                    };
                }
                Phase::Length => {
                    let len = usize::from(chunk[0]) * 16;
                    chunk = &chunk[1..];
                    self.phase = if len == 0 {
                        Phase::Audio(self.metaint)
                    } else {
                        self.block.clear();
                        self.block.reserve_exact(len);
                        Phase::Meta(len)
                    };
                }
                Phase::Meta(len) => {
                    let n = (len - self.block.len()).min(chunk.len());
                    self.block.extend_from_slice(&chunk[..n]);
                    chunk = &chunk[n..];
                    if self.block.len() == len {
                        if let Some(t) = stream_title(&self.block) {
                            title = Some(t);
                        }
                        self.block.clear();
                        self.phase = Phase::Audio(self.metaint);
                    }
                }
            }
        }
        title
    }
}

/// The `StreamTitle` value of a metadata block (`StreamTitle='Artist - Song';...`).
/// The title itself may contain quotes: it ends at the first `';` (or at the last quote).
pub fn stream_title(block: &[u8]) -> Option<String> {
    let text = decode(block);
    let start = text.find("StreamTitle='")? + "StreamTitle='".len();
    let rest = &text[start..];
    let end = rest.find("';").or_else(|| rest.rfind('\''))?;
    Some(rest[..end].to_owned())
}

/// Metadata bytes as text: UTF-8 when valid, otherwise Latin-1 (older encoders), NUL
/// padding dropped.
fn decode(block: &[u8]) -> String {
    let block = match block.iter().rposition(|b| *b != 0) {
        Some(last) => &block[..=last],
        None => &[],
    };
    match std::str::from_utf8(block) {
        Ok(s) => s.to_owned(),
        Err(_) => block.iter().map(|b| char::from(*b)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A metadata block as a server sends it: length byte, text, NUL padding.
    fn block(text: &str) -> Vec<u8> {
        let mut b = text.as_bytes().to_vec();
        let len = b.len().div_ceil(16);
        b.resize(len * 16, 0);
        b.insert(0, len as u8);
        b
    }

    /// `n` audio bytes counting up from `from` (wrapping), so order and gaps show.
    fn audio(from: usize, n: usize) -> Vec<u8> {
        (from..from + n).map(|i| (i % 251) as u8).collect()
    }

    /// Three intervals of audio with metadata between them: empty, a title, another title.
    fn stream(metaint: usize) -> (Vec<u8>, Vec<u8>) {
        let mut wire = Vec::new();
        let mut pure = Vec::new();
        let metas = [
            vec![0u8],
            block("StreamTitle='Nicolae Guta - Anii mei';StreamUrl='';"),
            block("StreamTitle='Raluka - Never Give Up (Radio Edit)';"),
        ];
        for (i, meta) in metas.iter().enumerate() {
            let a = audio(i * metaint, metaint);
            wire.extend_from_slice(&a);
            pure.extend_from_slice(&a);
            wire.extend_from_slice(meta);
        }
        let tail = audio(3 * metaint, metaint / 2);
        wire.extend_from_slice(&tail);
        pure.extend_from_slice(&tail);
        (wire, pure)
    }

    #[test]
    fn audio_comes_out_pure_in_any_chunking() {
        let metaint = 1000;
        let (wire, pure) = stream(metaint);
        // Chunk sizes that cut the length byte off, split blocks in the middle, and put
        // several boundaries in one chunk.
        for size in [1, 2, 3, 15, 16, 17, 999, 1000, 1001, 1033, 4096, wire.len()] {
            let mut demux = Demux::new(metaint);
            let mut out = Vec::new();
            let mut titles = Vec::new();
            for chunk in wire.chunks(size) {
                titles.extend(demux.push(chunk, &mut out));
            }
            assert_eq!(out, pure, "chunk size {size}");
            let want: &[&str] = if size >= wire.len() {
                &["Raluka - Never Give Up (Radio Edit)"]
            } else {
                &[
                    "Nicolae Guta - Anii mei",
                    "Raluka - Never Give Up (Radio Edit)",
                ]
            };
            assert_eq!(titles, want, "chunk size {size}");
        }
    }

    #[test]
    fn a_block_split_across_chunks_is_reassembled() {
        let metaint = 512;
        let mut wire = audio(0, metaint);
        wire.extend_from_slice(&block("StreamTitle='A - B';"));
        wire.extend_from_slice(&audio(metaint, 10));
        // Cut right after the length byte, then inside the text.
        let cut1 = metaint + 1;
        let cut2 = metaint + 9;
        let mut demux = Demux::new(metaint);
        let mut out = Vec::new();
        assert_eq!(demux.push(&wire[..cut1], &mut out), None);
        assert_eq!(demux.push(&wire[cut1..cut2], &mut out), None);
        assert_eq!(
            demux.push(&wire[cut2..], &mut out).as_deref(),
            Some("A - B")
        );
        let mut want = audio(0, metaint);
        want.extend_from_slice(&audio(metaint, 10));
        assert_eq!(out, want);
    }

    #[test]
    fn titles_parse_from_blocks() {
        let t = |s: &[u8]| stream_title(s);
        assert_eq!(
            t(b"StreamTitle='It''s - Me';StreamUrl='x';\0\0").as_deref(),
            Some("It''s - Me"),
            "ends at the first quote-semicolon"
        );
        assert_eq!(
            t(b"StreamTitle='O'Neil - Song'\0\0").as_deref(),
            Some("O'Neil - Song")
        );
        assert_eq!(t(b"StreamTitle='';").as_deref(), Some(""));
        assert_eq!(t(b"StreamUrl='x';"), None);
        assert_eq!(t(b"\0\0\0"), None);
        // Latin-1 from an old encoder; UTF-8 as is.
        assert_eq!(
            t(b"StreamTitle='Caf\xe9 - X';").as_deref(),
            Some("Caf\u{e9} - X")
        );
        assert_eq!(
            t("StreamTitle='Guță - Șase';".as_bytes()).as_deref(),
            Some("Guță - Șase")
        );
    }

    #[test]
    fn the_header_must_be_sensible() {
        assert!(Demux::from_header(Some("32768")).is_some());
        assert!(Demux::from_header(Some(" 16000 ")).is_some());
        for bad in [
            None,
            Some(""),
            Some("0"),
            Some("-1"),
            Some("abc"),
            Some("99999999"),
        ] {
            assert!(Demux::from_header(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn memory_stays_bounded_with_the_largest_blocks() {
        let metaint = 600;
        let big = format!("StreamTitle='{}';", "x".repeat(MAX_BLOCK - 20));
        let mut wire = Vec::new();
        for i in 0..20 {
            wire.extend_from_slice(&audio(i * metaint, metaint));
            wire.extend_from_slice(&block(&big));
        }
        let mut demux = Demux::new(metaint);
        let mut out = Vec::new();
        for chunk in wire.chunks(700) {
            demux.push(chunk, &mut out);
            assert!(demux.block.capacity() <= 2 * MAX_BLOCK);
        }
        assert_eq!(out.len(), 20 * metaint);
    }
}
