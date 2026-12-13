//! The real hub source: HTTP MP3 stream -> PCM -> 48 kHz stereo -> 20 ms Opus frames.
//!
//! Everything here runs once for the whole bot, however many guilds are listening.

use std::io::Read;
use std::sync::Arc;

use rubato::{FftFixedInOut, Resampler};
use serenity::async_trait;
use songbird::driver::opus::{Application, Bitrate, Channels, Encoder as OpusEncoder, SoftClip};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSourceStream, ReadOnlySource};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::hub::{Frame, Sink, Source, FRAME_SAMPLES, SAMPLE_RATE};
use crate::icy::Demux;
use crate::station::Station;
use crate::title;

/// Interleaved stereo samples in one 20 ms frame.
const FRAME_LEN: usize = FRAME_SAMPLES * 2;
/// Largest Opus packet for one 20 ms frame.
const MAX_OPUS_PACKET: usize = 1275;

pub const DEFAULT_OPUS_BITRATE: u32 = 96_000;
pub const MIN_OPUS_BITRATE: u32 = 16_000;
pub const MAX_OPUS_BITRATE: u32 = 256_000;
pub const DEFAULT_OPUS_COMPLEXITY: u8 = 10;

/// Opus encoder settings (`DFM_OPUS_BITRATE`, `DFM_OPUS_COMPLEXITY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusSettings {
    /// Bits per second.
    pub bitrate: u32,
    /// 0 (cheapest) to 10 (best).
    pub complexity: u8,
}

impl Default for OpusSettings {
    fn default() -> Self {
        Self {
            bitrate: DEFAULT_OPUS_BITRATE,
            complexity: DEFAULT_OPUS_COMPLEXITY,
        }
    }
}

/// Converts decoded audio of any rate, mono or stereo, to 48 kHz stereo.
///
/// 44.1 kHz is resampled with rubato's synchronous FFT resampler (the same family
/// songbird uses for its own inputs): the ratio is the exact fraction 160/147, so there
/// is no drift and no pitch change.
pub struct Converter {
    rate: u32,
    resampler: Option<FftFixedInOut<f32>>,
    pending: [Vec<f32>; 2],
    scratch: [Vec<f32>; 2],
}

impl Converter {
    pub fn new(rate: u32) -> Result<Self, String> {
        let resampler = if rate == SAMPLE_RATE {
            None
        } else {
            // About 20 ms per block; rubato rounds it to a whole number of ratio periods
            // (882 -> 960 frames for 44.1 kHz).
            let block = (rate as usize / 50).max(1);
            Some(
                FftFixedInOut::<f32>::new(rate as usize, SAMPLE_RATE as usize, block, 2)
                    .map_err(|e| format!("resampler for {rate} Hz: {e}"))?,
            )
        };
        let out = resampler.as_ref().map_or(0, Resampler::output_frames_max);
        Ok(Self {
            rate,
            resampler,
            pending: [Vec::new(), Vec::new()],
            scratch: [vec![0.0; out], vec![0.0; out]],
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Appends the converted audio for `samples` (interleaved, `channels` wide) to `out`
    /// as interleaved stereo.
    pub fn push(&mut self, samples: &[f32], channels: usize, out: &mut Vec<f32>) {
        let channels = channels.max(1);
        let Some(resampler) = self.resampler.as_mut() else {
            for f in samples.chunks_exact(channels) {
                out.push(f[0]);
                out.push(f[channels.min(2) - 1]);
            }
            return;
        };
        for f in samples.chunks_exact(channels) {
            self.pending[0].push(f[0]);
            self.pending[1].push(f[channels.min(2) - 1]);
        }
        let mut pos = 0;
        loop {
            let need = resampler.input_frames_next();
            if self.pending[0].len() - pos < need {
                break;
            }
            let input = [
                &self.pending[0][pos..pos + need],
                &self.pending[1][pos..pos + need],
            ];
            match resampler.process_into_buffer(&input, &mut self.scratch, None) {
                Ok((_, produced)) => {
                    for i in 0..produced {
                        out.push(self.scratch[0][i]);
                        out.push(self.scratch[1][i]);
                    }
                }
                Err(e) => warn!(error = %e, "resampler failed, dropping a block"),
            }
            pos += need;
        }
        self.pending[0].drain(..pos);
        self.pending[1].drain(..pos);
    }
}

/// Decodes an MP3 byte stream, calling `on_pcm` with 48 kHz interleaved stereo.
/// Returns when the stream ends, fails, or `on_pcm` returns `false`.
pub fn decode_mp3(
    reader: impl Read + Send + Sync + 'static,
    mut on_pcm: impl FnMut(&[f32]) -> bool,
) -> Result<(), String> {
    let stream = MediaSourceStream::new(Box::new(ReadOnlySource::new(reader)), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3").mime_type("audio/mpeg");
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("not an MP3 stream: {e}"))?
        .format;
    let track = format.default_track().ok_or("no audio track")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("no decoder: {e}"))?;

    let mut converter: Option<Converter> = None;
    let mut samples: Option<SampleBuffer<f32>> = None;
    let mut pcm = Vec::with_capacity(FRAME_LEN * 4);
    let mut bad_packets = 0u32;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err("stream ended".to_owned())
            }
            Err(e) => return Err(format!("read: {e}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // A damaged frame: skip it, unless nothing decodes any more.
            Err(SymphError::DecodeError(e)) => {
                bad_packets += 1;
                if bad_packets > 50 {
                    return Err(format!("decode: {e}"));
                }
                continue;
            }
            Err(e) => return Err(format!("decode: {e}")),
        };
        bad_packets = 0;
        let spec = *decoded.spec();
        let channels = spec.channels.count();
        if converter.as_ref().map(Converter::rate) != Some(spec.rate) {
            info!(rate = spec.rate, channels, "upstream audio format");
            converter = Some(Converter::new(spec.rate)?);
        }
        let buf = match samples.as_mut() {
            Some(b) if b.capacity() >= decoded.capacity() * channels => b,
            _ => samples.insert(SampleBuffer::new(decoded.capacity() as u64, spec)),
        };
        buf.copy_interleaved_ref(decoded);
        pcm.clear();
        if let Some(c) = converter.as_mut() {
            c.push(buf.samples(), channels, &mut pcm);
        }
        if !pcm.is_empty() && !on_pcm(&pcm) {
            return Ok(());
        }
    }
}

/// Cuts 48 kHz stereo PCM into 20 ms frames and encodes each once with Opus.
pub struct Encoder {
    opus: OpusEncoder,
    clip: SoftClip,
    pending: Vec<f32>,
    packet: Box<[u8; MAX_OPUS_PACKET]>,
}

impl Encoder {
    pub fn new(settings: OpusSettings) -> Result<Self, String> {
        let mut opus = OpusEncoder::new(SAMPLE_RATE, Channels::Stereo, Application::Audio)
            .map_err(|e| format!("opus encoder: {e}"))?;
        opus.set_bitrate(Bitrate::Bits(settings.bitrate as i32))
            .map_err(|e| format!("opus bitrate: {e}"))?;
        opus.set_complexity(i32::from(settings.complexity))
            .map_err(|e| format!("opus complexity: {e}"))?;
        Ok(Self {
            opus,
            clip: SoftClip::new(Channels::Stereo),
            pending: Vec::with_capacity(FRAME_LEN * 4),
            packet: Box::new([0; MAX_OPUS_PACKET]),
        })
    }

    /// Feeds interleaved stereo PCM of any length; `emit` gets every finished frame.
    /// Returns `false` once `emit` did (stop).
    pub fn push(&mut self, pcm: &[f32], mut emit: impl FnMut(Frame) -> bool) -> bool {
        self.pending.extend_from_slice(pcm);
        let mut pos = 0;
        let mut go_on = true;
        while go_on && self.pending.len() - pos >= FRAME_LEN {
            let frame = &mut self.pending[pos..pos + FRAME_LEN];
            pos += FRAME_LEN;
            // MP3 decoding and resampling can overshoot full scale a little.
            self.clip.apply(frame);
            match self.opus.encode_float(frame, &mut self.packet[..]) {
                Ok(len) => go_on = emit(Arc::from(&self.packet[..len])),
                Err(e) => warn!(error = %e, "opus encode failed, dropping a frame"),
            }
        }
        self.pending.drain(..pos);
        go_on
    }
}

/// `Read` over network chunks handed in through a channel (blocking; decode thread only).
struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    pos: usize,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.chunk.len() {
            match self.rx.blocking_recv() {
                Some(chunk) => {
                    self.chunk = chunk;
                    self.pos = 0;
                }
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// One station's HTTP stream (its URL and mirrors from `stations.txt`).
pub struct HttpMp3 {
    client: reqwest::Client,
    opus: OpusSettings,
    station: &'static Station,
}

impl HttpMp3 {
    pub fn new(client: reqwest::Client, opus: OpusSettings, station: &'static Station) -> Self {
        Self {
            client,
            opus,
            station,
        }
    }
}

/// Bytes without a single MP3 frame after which the stream is not MP3 (any more).
const MAX_UNSYNCED: usize = 256 * 1024;

/// The decode + Opus encode thread of one connection, fed through a channel.
struct Decoding {
    tx: mpsc::Sender<Vec<u8>>,
    task: tokio::task::JoinHandle<(Result<(), String>, Sink)>,
}

impl Decoding {
    /// Decoding is blocking CPU work: it gets its own thread. Closing the channel (or
    /// dropping the connection's future, hub going idle) ends the thread.
    fn start(mut sink: Sink, opus: OpusSettings) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        let task = tokio::task::spawn_blocking(move || {
            let result = Encoder::new(opus).and_then(|mut encoder| {
                let reader = ChannelReader {
                    rx,
                    chunk: Vec::new(),
                    pos: 0,
                };
                decode_mp3(reader, |pcm| encoder.push(pcm, |frame| sink.send(frame)))
            });
            (result, sink)
        });
        Self { tx, task }
    }

    /// Closes the channel and waits for the thread: its result, and the sink back.
    async fn finish(self) -> Result<(Result<(), String>, Sink), String> {
        drop(self.tx);
        self.task.await.map_err(|e| format!("decode task: {e}"))
    }
}

#[async_trait]
impl Source for HttpMp3 {
    async fn run(&self, mirror: usize, mut sink: Sink) -> Result<(), String> {
        let url = self.station.url(mirror);
        // The song title comes in-band on this same connection (ICY metadata): no other
        // request is ever made to the station.
        let mut response = self
            .client
            .get(url)
            .header("Icy-MetaData", "1")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("connect: {e}"))?;
        let mut icy = Demux::from_header(
            response
                .headers()
                .get("icy-metaint")
                .and_then(|v| v.to_str().ok()),
        );
        debug!(station = %self.station.id, url, metadata = icy.is_some(), "upstream connected");

        // Every chunk goes to the web listeners as whole MP3 frames (the tap), and to the
        // decoder while a guild listens. With web listeners only, the decoder thread is
        // stopped; it starts again, on fresh state, when a guild comes back. Both get the
        // audio only: the metadata blocks are cut out first.
        let mut tap = sink.take_tap();
        let mut idle_sink = Some(sink);
        let mut decoding: Option<Decoding> = None;
        let mut audio: Vec<u8> = Vec::new();
        let mut last_raw: Option<String> = None;
        let network = loop {
            let bytes = match response.chunk().await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break Err("stream ended".to_owned()),
                Err(e) => break Err(format!("read: {e}")),
            };
            let chunk: &[u8] = match icy.as_mut() {
                Some(demux) => {
                    audio.clear();
                    if let Some(raw) = demux.push(&bytes, &mut audio) {
                        if last_raw.as_deref() != Some(raw.as_str()) {
                            let clean = title::clean(&raw, self.station);
                            debug!(station = %self.station.id, raw = %raw, shown = ?clean, "stream title");
                            tap.set_title(clean);
                            last_raw = Some(raw);
                        }
                    }
                    &audio
                }
                None => &bytes,
            };
            if chunk.is_empty() {
                continue;
            }
            let Some(decode) = tap.push(chunk) else {
                break Ok(()); // a newer connection took over, or the hub stopped
            };
            if tap.unsynced() > MAX_UNSYNCED {
                break Err("no MP3 frames in the stream".to_owned());
            }
            if decode {
                let d = match decoding.as_mut() {
                    Some(d) => d,
                    None => match idle_sink.take() {
                        Some(sink) => {
                            debug!(station = %self.station.id, "hub: decoder started");
                            decoding.insert(Decoding::start(sink, self.opus))
                        }
                        None => break Ok(()),
                    },
                };
                if d.tx.send(chunk.to_vec()).await.is_err() {
                    break Ok(()); // the decoder stopped; its result says why
                }
            } else if let Some(d) = decoding.take() {
                // Its "stream ended" is ours: nothing to report.
                let (_, sink) = d.finish().await?;
                idle_sink = Some(sink);
                debug!(station = %self.station.id, "hub: only web listeners, decoder paused");
            }
        };
        let decoded = match decoding {
            Some(d) => d.finish().await?.0,
            None => Ok(()),
        };
        match (network, decoded) {
            (Err(e), _) | (Ok(()), Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    fn mirrors(&self) -> usize {
        self.station.urls.len()
    }

    fn describe(&self, mirror: usize) -> String {
        format!("{} {}", self.station.id, self.station.url(mirror))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use songbird::driver::opus::Decoder as OpusDecoder;
    use std::f32::consts::TAU;

    /// `secs` of a stereo sine at `rate`, interleaved (right channel at half amplitude).
    fn sine(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n)
            .flat_map(|i| {
                let s = (TAU * freq * i as f32 / rate as f32).sin() * 0.5;
                [s, s * 0.5]
            })
            .collect()
    }

    /// Frequency of the left channel, from its rising zero crossings.
    fn frequency(stereo: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = stereo.chunks_exact(2).map(|f| f[0]).collect();
        let crossings: Vec<f32> = left
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
            .map(|(i, w)| i as f32 + w[0] / (w[0] - w[1]))
            .collect();
        let span = crossings[crossings.len() - 1] - crossings[0];
        (crossings.len() - 1) as f32 * rate as f32 / span
    }

    fn peak(samples: impl Iterator<Item = f32>) -> f32 {
        samples.fold(0.0, |m, s| m.max(s.abs()))
    }

    #[test]
    fn resampling_keeps_pitch_speed_and_level() {
        let input = sine(1000.0, 44_100, 4.0);
        let mut conv = Converter::new(44_100).unwrap();
        let mut out = Vec::new();
        // Fed in MP3-frame sized pieces, like the decoder does.
        for piece in input.chunks(1152 * 2) {
            conv.push(piece, 2, &mut out);
        }
        // Speed: 160/147 output frames per input frame (less what is still buffered).
        let frames = out.len() / 2;
        let expected = 4 * 48_000;
        assert!(
            frames <= expected && frames + 2000 > expected,
            "{frames} frames out"
        );
        assert_eq!(frames % 960, 0, "whole 20 ms blocks");
        // Pitch: still 1 kHz once played at 48 kHz (skip the filter's start-up).
        let steady = &out[9600..];
        let f = frequency(steady, 48_000);
        assert!((f - 1000.0).abs() < 0.5, "pitch moved to {f} Hz");
        // Level: unchanged on both channels, no overshoot.
        let left = peak(steady.chunks_exact(2).map(|f| f[0]));
        let right = peak(steady.chunks_exact(2).map(|f| f[1]));
        assert!((left - 0.5).abs() < 0.01, "left peak {left}");
        assert!((right - 0.25).abs() < 0.01, "right peak {right}");
    }

    #[test]
    fn converter_passes_48k_through_and_duplicates_mono() {
        let mut conv = Converter::new(48_000).unwrap();
        let mut out = Vec::new();
        conv.push(&[0.1, 0.2, 0.3, 0.4], 2, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
        out.clear();
        conv.push(&[0.5, -0.5], 1, &mut out);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5]);

        let mut conv = Converter::new(22_050).unwrap();
        let mono: Vec<f32> = sine(440.0, 22_050, 1.0)
            .chunks_exact(2)
            .map(|f| f[0])
            .collect();
        out.clear();
        conv.push(&mono, 1, &mut out);
        let f = frequency(&out[4800..], 48_000);
        assert!((f - 440.0).abs() < 1.0, "pitch moved to {f} Hz");
    }

    #[test]
    fn encoder_makes_20ms_opus_frames_that_decode_to_the_same_tone() {
        let mut encoder = Encoder::new(OpusSettings::default()).unwrap();
        let pcm = sine(1000.0, 48_000, 2.0);
        let mut frames: Vec<Frame> = Vec::new();
        // Awkward piece sizes: frames must still come out whole.
        for piece in pcm.chunks(1000) {
            assert!(encoder.push(piece, |f| {
                frames.push(f);
                true
            }));
        }
        assert_eq!(frames.len(), 100, "2 s = 100 frames");

        let mut decoder = OpusDecoder::new(48_000, Channels::Stereo).unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; FRAME_LEN];
        let mut bytes = 0;
        for frame in &frames {
            bytes += frame.len();
            // What songbird checks before passing a frame through untouched.
            let samples = songbird::driver::opus::packet::get_nb_samples(frame, 48_000).unwrap();
            assert_eq!(samples, FRAME_SAMPLES);
            let n = decoder.decode_float(&frame[..], &mut buf, false).unwrap();
            assert_eq!(n, FRAME_SAMPLES);
            out.extend_from_slice(&buf);
        }
        let f = frequency(&out[9600..], 48_000);
        assert!((f - 1000.0).abs() < 1.0, "pitch moved to {f} Hz");
        let level = peak(out[9600..].chunks_exact(2).map(|f| f[0]));
        assert!((level - 0.5).abs() < 0.05, "level {level}");
        // A pure tone needs far less than the 96 kbps budget; it must never exceed it much.
        let kbps = bytes as f32 * 8.0 / 2.0 / 1000.0;
        assert!(kbps < 110.0, "{kbps} kbps");
    }

    #[test]
    fn encoder_stops_when_told_and_never_clips() {
        let mut encoder = Encoder::new(OpusSettings::default()).unwrap();
        // Twice full scale: must be limited, not wrapped or hard-clipped into a square.
        let loud: Vec<f32> = sine(440.0, 48_000, 1.0).iter().map(|s| s * 4.0).collect();
        let mut frames = Vec::new();
        encoder.push(&loud, |f| {
            frames.push(f);
            true
        });
        let mut decoder = OpusDecoder::new(48_000, Channels::Stereo).unwrap();
        let mut buf = vec![0.0f32; FRAME_LEN];
        for frame in &frames {
            decoder.decode_float(&frame[..], &mut buf, false).unwrap();
            assert!(peak(buf.iter().copied()) < 1.2);
        }

        let mut calls = 0;
        let go_on = encoder.push(&sine(440.0, 48_000, 1.0), |_| {
            calls += 1;
            false
        });
        assert!(!go_on);
        assert_eq!(calls, 1, "stops at the first refusal");
    }

    /// Hits the real station: a hub opened by a web listener alone streams MP3 without
    /// decoding; a guild joining later starts the decoder mid-connection and gets Opus
    /// audio, while the web listener keeps receiving.
    /// Run with `cargo test -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn live_decoder_starts_when_a_guild_joins_a_web_only_hub() {
        use crate::hub::{Hub, Pull};
        use futures_core::Stream;
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};
        use std::time::Duration;

        fn take(web: &mut crate::hub::WebListener) -> usize {
            let mut cx = Context::from_waker(Waker::noop());
            let mut n = 0;
            while let Poll::Ready(Some(Ok(b))) = Pin::new(&mut *web).poll_next(&mut cx) {
                n += b.len();
            }
            n
        }

        let client = crate::player::http_client().unwrap();
        let station = &crate::station::all()[0];
        let source = Arc::new(HttpMp3::new(client, OpusSettings::default(), station));
        let (hub, _events) = Hub::new(source, Duration::from_secs(2));
        let mut web = hub.listen(10).unwrap();
        // Read like a browser does: a listener that stops reading is dropped.
        let mut before = 0;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            before += take(&mut web);
        }
        assert!(before > 100_000, "web got {before} bytes in 10 s");

        let mut guild = hub.subscribe();
        let mut audio = 0;
        let mut during = 0;
        for _ in 0..400 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if let Pull::Audio(frame) = guild.pull() {
                assert!(!frame.is_empty());
                audio += 1;
            }
            during += take(&mut web);
        }
        println!("web: {before} B in the first 10 s, {during} B in the next 8 s; guild: {audio} Opus frames in 8 s");
        assert!(audio > 200, "guild heard {audio} frames in 8 s");
        assert!(during > 100_000, "web kept streaming: {during} B");
    }

    /// Hits the first station's mirrors: the hub source must deliver valid 20 ms Opus
    /// frames carrying 48 kHz stereo audio, at one second of audio per second of wall time
    /// once the server's connect burst is over.
    /// Run with `cargo test -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn live_hub_source_decodes_every_mirror_at_real_time() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        const LISTEN: Duration = Duration::from_secs(16);
        const SETTLE: Duration = Duration::from_secs(5);

        let client = crate::player::http_client().unwrap();
        let station = &crate::station::all()[0];
        for (idx, url) in station.urls.iter().enumerate() {
            let source = HttpMp3::new(client.clone(), OpusSettings::default(), station);
            let got: Arc<Mutex<Vec<(Instant, Frame)>>> = Arc::default();
            let sink = {
                let got = got.clone();
                Sink::new(move |frame| {
                    got.lock().unwrap().push((Instant::now(), frame));
                    true
                })
            };
            let started = Instant::now();
            let ended = tokio::time::timeout(LISTEN, source.run(idx, sink)).await;
            assert!(ended.is_err(), "{url}: stream ended early: {ended:?}");
            let end = Instant::now();
            let got = std::mem::take(&mut *got.lock().unwrap());
            assert!(!got.is_empty(), "{url}: no audio");

            // Rate after the burst: frames which arrived in the last part of the run.
            let from = started + SETTLE;
            let late = got.iter().filter(|(at, _)| *at >= from).count();
            let rate = (late * FRAME_SAMPLES) as f64 / (end - from).as_secs_f64();
            let total_secs = (got.len() * FRAME_SAMPLES) as f64 / 48_000.0;
            let burst = total_secs - (end - got[0].0).as_secs_f64();

            // Every frame is a 20 ms stereo Opus frame; decode them all and check the PCM.
            let mut decoder = OpusDecoder::new(48_000, Channels::Stereo).unwrap();
            let mut buf = vec![0.0f32; FRAME_LEN];
            let (mut energy, mut top, mut bytes) = (0.0f64, 0.0f32, 0usize);
            for (_, frame) in &got {
                bytes += frame.len();
                let samples =
                    songbird::driver::opus::packet::get_nb_samples(frame, 48_000).unwrap();
                assert_eq!(samples, FRAME_SAMPLES, "{url}: not a 20 ms frame");
                let n = decoder.decode_float(&frame[..], &mut buf, false).unwrap();
                assert_eq!(n, FRAME_SAMPLES);
                assert!(buf.iter().all(|s| s.is_finite()));
                top = top.max(peak(buf.iter().copied()));
                energy += buf.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
            }
            let rms = (energy / (got.len() * FRAME_LEN) as f64).sqrt();
            println!(
                "{url}: {} frames ({total_secs:.1} s of audio) in {:.1} s, connect burst {burst:.1} s, \
                 then {rate:.0} frames/s of 48 kHz stereo; {:.0} kbps Opus, rms {rms:.3}, peak {top:.2}",
                got.len(),
                (end - started).as_secs_f64(),
                bytes as f64 * 8.0 / total_secs / 1000.0,
            );
            assert!(
                (46_000.0..50_000.0).contains(&rate),
                "{url}: {rate:.0} frames/s, expected about 48000"
            );
            assert!(rms > 0.005, "{url}: silence (rms {rms})");
            assert!(top < 1.3, "{url}: clipping (peak {top})");
        }
    }

    /// Live check of every station in `stations.txt`: one short connection each (first
    /// URL, `Icy-MetaData: 1`), about 5 s read, the metadata cut out. The audio must be
    /// whole MP3 frames that decode; the raw and cleaned titles are printed. With
    /// `LIVE_DUMP_DIR` set, each station's audio is written there as `<id>.mp3` (for
    /// ffprobe). Run with `cargo test live_every_station_once -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn live_every_station_once() {
        use crate::mp3::Framer;
        use std::time::{Duration, Instant};

        let client = crate::player::http_client().unwrap();
        let dump = std::env::var_os("LIVE_DUMP_DIR").map(std::path::PathBuf::from);
        let mut failed = Vec::new();
        for station in crate::station::all() {
            let url = station.url(0);
            let started = Instant::now();
            let result: Result<String, String> = async {
                let mut r = client
                    .get(url)
                    .header("Icy-MetaData", "1")
                    .send()
                    .await
                    .and_then(reqwest::Response::error_for_status)
                    .map_err(|e| format!("connect: {e}"))?;
                let header = |k: &str| {
                    r.headers()
                        .get(k)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-")
                        .to_owned()
                };
                let (ctype, metaint) = (header("content-type"), header("icy-metaint"));
                let mut demux = Demux::from_header(Some(&metaint));
                let mut audio = Vec::new();
                let mut wire = 0usize;
                let mut titles: Vec<String> = Vec::new();
                while started.elapsed() < Duration::from_secs(5) {
                    let chunk = tokio::time::timeout(Duration::from_secs(10), r.chunk())
                        .await
                        .map_err(|_| "read timed out".to_owned())?
                        .map_err(|e| format!("read: {e}"))?
                        .ok_or("stream ended")?;
                    wire += chunk.len();
                    match demux.as_mut() {
                        Some(d) => titles.extend(d.push(&chunk, &mut audio)),
                        None => audio.extend_from_slice(&chunk),
                    }
                }
                drop(r); // the one connection to this station ends here
                         // Pure MP3: whole frames from the first header to the end.
                let mut framer = Framer::new();
                let frames = framer.push(&audio);
                let skipped = audio.len() - frames.bytes.len();
                if frames.count < 50 || skipped > 8 * 1024 {
                    return Err(format!(
                        "{} frames, {skipped} of {} bytes not MP3",
                        frames.count,
                        audio.len()
                    ));
                }
                if let Some(dir) = &dump {
                    std::fs::write(dir.join(format!("{}.mp3", station.id)), &frames.bytes)
                        .map_err(|e| format!("dump: {e}"))?;
                }
                let mut pcm = 0usize;
                let _ = decode_mp3(std::io::Cursor::new(frames.bytes.clone()), |p| {
                    pcm += p.len();
                    true
                });
                let secs = pcm as f64 / 2.0 / 48_000.0;
                if secs < 2.0 {
                    return Err(format!("only {secs:.1} s decoded"));
                }
                let shown: Vec<Option<String>> = titles
                    .iter()
                    .map(|t| crate::title::clean(t, station))
                    .collect();
                Ok(format!(
                    "{ctype}, icy-metaint {metaint}, {wire} B on the wire, {} B audio \
                     ({} frames, {skipped} B before the first frame), {secs:.1} s decoded; \
                     raw titles {titles:?} -> shown {shown:?}",
                    audio.len(),
                    frames.count
                ))
            }
            .await;
            match result {
                Ok(line) => println!("OK   {:<10} {url}: {line}", station.id),
                Err(e) => {
                    println!("FAIL {:<10} {url}: {e}", station.id);
                    failed.push(station.id.clone());
                }
            }
        }
        assert!(failed.is_empty(), "failed: {failed:?}");
    }
}
