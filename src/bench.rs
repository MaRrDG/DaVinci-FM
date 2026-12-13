//! `--bench-audio [seconds]`: what the audio path costs in CPU, per second of audio.
//!
//! (a) MP3 decode + resample to 48 kHz, on real audio captured from the stream (skipped
//!     without network), (b) one Opus encode at several settings, and (c) what one guild
//!     costs while a sound effect (`/efect`) plays over the radio: songbird decodes both
//!     tracks, mixes them and encodes the result. Single thread, so wall time is CPU
//!     time; each figure is the best of a few runs.

use std::fmt::Write as _;
use std::io::Cursor;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use songbird::driver::opus::{Channels, Decoder as OpusDecoder};

use crate::config::DEFAULT_EFFECTS_DIR;
use crate::effects::{Effects, DUCK};
use crate::hub::{Frame, FRAME_SAMPLES, SAMPLE_RATE};
use crate::station;
use crate::upstream::{decode_mp3, Encoder, OpusSettings, DEFAULT_OPUS_BITRATE};

pub const DEFAULT_SECS: u64 = 20;
const MAX_SECS: u64 = 600;
/// The station sends 128 kbps MP3.
const MP3_BYTES_PER_SEC: usize = 16_000;
const RUNS: usize = 3;
/// songbird's own encoder default, which every guild paid before the hub.
const OLD_BITRATE: u32 = 128_000;
const OLD_COMPLEXITY: u8 = 10;
/// Guild count the projection is made for.
const GUILDS: f64 = 40.0;

/// Parses the optional `[seconds]` argument.
pub fn parse_secs(arg: Option<&str>) -> Result<u64, String> {
    match arg {
        None => Ok(DEFAULT_SECS),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|s| (1..=MAX_SECS).contains(s))
            .ok_or_else(|| format!("seconds must be a number from 1 to {MAX_SECS}, got {v:?}")),
    }
}

pub fn run(secs: u64) -> ExitCode {
    print!("{}", report(secs));
    ExitCode::SUCCESS
}

/// Reads about `secs` seconds of the first station's MP3 from the first mirror that answers
/// (without metadata: no `Icy-MetaData` header, so the bytes are pure MP3).
fn capture(secs: u64) -> Result<Vec<u8>, String> {
    let want = secs as usize * MP3_BYTES_PER_SEC;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?;
    runtime.block_on(async {
        let client = crate::player::http_client().map_err(|e| format!("client: {e}"))?;
        let mut last = String::from("no mirrors");
        for url in &station::all()[0].urls {
            let read = async {
                let mut response = client
                    .get(url.as_str())
                    .send()
                    .await
                    .and_then(reqwest::Response::error_for_status)
                    .map_err(|e| format!("connect: {e}"))?;
                let mut bytes = Vec::with_capacity(want + 8192);
                while bytes.len() < want {
                    match response.chunk().await {
                        Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
                        Ok(None) => break,
                        Err(e) => return Err(format!("read: {e}")),
                    }
                }
                Ok(bytes)
            };
            match tokio::time::timeout(Duration::from_secs(secs + 20), read).await {
                Ok(Ok(bytes)) if bytes.len() >= MP3_BYTES_PER_SEC => return Ok(bytes),
                Ok(Ok(_)) => last = "stream ended at once".to_owned(),
                Ok(Err(e)) => last = e,
                Err(_) => last = "timed out".to_owned(),
            }
        }
        Err(last)
    })
}

/// Decodes and resamples `mp3`; returns the 48 kHz stereo PCM and the time it took.
fn decode(mp3: &[u8]) -> (Vec<f32>, Duration) {
    let mut pcm = Vec::with_capacity(mp3.len() / MP3_BYTES_PER_SEC * SAMPLE_RATE as usize * 2);
    let started = Instant::now();
    // Ends with "stream ended" at the end of the capture: expected.
    let _ = decode_mp3(Cursor::new(mp3.to_vec()), |chunk| {
        pcm.extend_from_slice(chunk);
        true
    });
    (pcm, started.elapsed())
}

/// Music-like test signal for when the stream cannot be reached: a few moving tones
/// plus noise (noise is the expensive case for the encoder).
fn synthetic(secs: u64) -> Vec<f32> {
    let frames = secs as usize * SAMPLE_RATE as usize;
    let mut pcm = Vec::with_capacity(frames * 2);
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    for i in 0..frames {
        let t = i as f32 / SAMPLE_RATE as f32;
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let noise = (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
        let beat = (t * 2.0).fract();
        let tones = (t * 110.0 * std::f32::consts::TAU).sin() * 0.3 * (1.0 - beat)
            + (t * (440.0 + 60.0 * (t * 0.7).sin()) * std::f32::consts::TAU).sin() * 0.2
            + (t * 1760.0 * std::f32::consts::TAU).sin() * 0.08;
        let left = tones + noise * 0.15;
        let right = tones * 0.9 - noise * 0.12;
        pcm.extend_from_slice(&[left, right]);
    }
    pcm
}

struct Encoded {
    time: Duration,
    frames: usize,
    bytes: usize,
}

fn encode(pcm: &[f32], settings: OpusSettings) -> Result<Encoded, String> {
    let mut best: Option<Encoded> = None;
    for _ in 0..RUNS {
        let mut encoder = Encoder::new(settings)?;
        let (mut frames, mut bytes) = (0usize, 0usize);
        let started = Instant::now();
        // In blocks of the size the decoder hands over.
        for block in pcm.chunks(2304) {
            encoder.push(block, |frame| {
                frames += 1;
                bytes += frame.len();
                true
            });
        }
        let run = Encoded {
            time: started.elapsed(),
            frames,
            bytes,
        };
        if best.as_ref().is_none_or(|b| run.time < b.time) {
            best = Some(run);
        }
    }
    best.ok_or_else(|| "no runs".to_owned())
}

/// The radio as the hub sends it: `pcm` encoded once with the default settings.
fn hub_frames(pcm: &[f32]) -> Result<Vec<Frame>, String> {
    let mut encoder = Encoder::new(OpusSettings::default())?;
    let mut frames = Vec::with_capacity(pcm.len() / (FRAME_SAMPLES * 2) + 1);
    encoder.push(pcm, |frame| {
        frames.push(frame);
        true
    });
    Ok(frames)
}

/// One guild while an effect plays, as songbird does it each 20 ms: decode the radio's
/// and the effect's Opus frame, mix (radio ducked), encode. The effect loops over
/// `effect` for as long as the radio lasts. Returns the best run's time.
fn mix(radio: &[Frame], effect: &[Frame]) -> Result<Duration, String> {
    let mut best: Option<Duration> = None;
    let len = FRAME_SAMPLES * 2;
    for _ in 0..RUNS {
        let err = |e: songbird::driver::opus::Error| format!("opus: {e}");
        let mut radio_dec = OpusDecoder::new(SAMPLE_RATE, Channels::Stereo).map_err(err)?;
        let mut effect_dec = OpusDecoder::new(SAMPLE_RATE, Channels::Stereo).map_err(err)?;
        let mut encoder = Encoder::new(OpusSettings::default())?;
        let (mut a, mut b) = (vec![0f32; len], vec![0f32; len]);
        let started = Instant::now();
        for (i, frame) in radio.iter().enumerate() {
            let na = radio_dec.decode_float(frame, &mut a, false).map_err(err)?;
            let nb = effect_dec
                .decode_float(&effect[i % effect.len()], &mut b, false)
                .map_err(err)?;
            for (x, y) in a.iter_mut().zip(&b).take(na.min(nb) * 2) {
                *x = *x * DUCK + *y;
            }
            encoder.push(&a, |_| true);
        }
        let run = started.elapsed();
        if best.is_none_or(|b| run < b) {
            best = Some(run);
        }
    }
    best.ok_or_else(|| "no runs".to_owned())
}

/// Section (c) of the report.
fn effect_section(out: &mut String, pcm: &[f32]) {
    let _ = writeln!(
        out,
        "\n(c) /efect: one guild while a sound effect plays (decode radio + decode effect + mix + encode, default Opus settings)"
    );
    let radio = match hub_frames(pcm) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            let _ = writeln!(out, "    no frames to mix");
            return;
        }
        Err(e) => {
            let _ = writeln!(out, "    {e}");
            return;
        }
    };
    let dir = std::env::var("EFFECTS_DIR").unwrap_or_else(|_| DEFAULT_EFFECTS_DIR.to_owned());
    let effects = Effects::load(Path::new(&dir));
    let (effect, source): (Vec<Frame>, String) = match effects.list().first() {
        Some(e) => (e.frames().to_vec(), format!("effect {:?}", e.id)),
        // No effects folder here: the radio itself, half a stream apart, stands in.
        None => (
            radio[radio.len() / 2..]
                .iter()
                .chain(&radio[..radio.len() / 2])
                .cloned()
                .collect(),
            "radio audio as a stand-in (no effects folder)".to_owned(),
        ),
    };
    match mix(&radio, &effect) {
        Ok(time) => {
            let secs = radio.len() as f64 * FRAME_SAMPLES as f64 / f64::from(SAMPLE_RATE);
            let ms = ms_per_sec(time, secs);
            let _ = writeln!(out, "    mixed with {source}");
            let _ = writeln!(
                out,
                "    {ms:8.3} ms/s = {:5.2}% of one core, for that guild only and only while the effect plays",
                ms / 10.0
            );
            let _ = writeln!(
                out,
                "    (passthrough, the normal case, costs no decode or encode at all)"
            );
        }
        Err(e) => {
            let _ = writeln!(out, "    {e}");
        }
    }
}

/// Milliseconds of CPU per second of audio.
fn ms_per_sec(time: Duration, audio_secs: f64) -> f64 {
    if audio_secs > 0.0 {
        time.as_secs_f64() * 1000.0 / audio_secs
    } else {
        0.0
    }
}

fn report(secs: u64) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "DaVinci FM audio benchmark ({secs} s of audio, best of {RUNS} runs, one thread)"
    );
    let _ = writeln!(
        out,
        "figures: ms of CPU per second of audio (10 ms/s = 1% of one core)\n"
    );

    // (a) decode + resample.
    let mut decode_ms = None;
    let pcm = match capture(secs) {
        Ok(mp3) => {
            let mut best: Option<(Vec<f32>, Duration)> = None;
            for _ in 0..RUNS {
                let run = decode(&mp3);
                if best.as_ref().is_none_or(|b| run.1 < b.1) {
                    best = Some(run);
                }
            }
            let (pcm, time) = best.unwrap_or_default();
            let audio = pcm.len() as f64 / 2.0 / f64::from(SAMPLE_RATE);
            let ms = ms_per_sec(time, audio);
            let _ = writeln!(
                out,
                "(a) MP3 decode + resample 44.1 -> 48 kHz (real stream, {} kB, {audio:.1} s)",
                mp3.len() / 1000
            );
            let _ = writeln!(out, "    {ms:8.3} ms/s\n");
            decode_ms = Some(ms);
            pcm
        }
        Err(e) => {
            let _ = writeln!(
                out,
                "(a) MP3 decode + resample: SKIPPED, stream not reachable ({e})"
            );
            let _ = writeln!(out, "    encoding a synthetic signal instead\n");
            synthetic(secs)
        }
    };
    let audio = pcm.len() as f64 / 2.0 / f64::from(SAMPLE_RATE);
    if audio < 1.0 {
        let _ = writeln!(out, "not enough audio to measure the encoder");
        return out;
    }

    // (b) one Opus encode.
    let _ = writeln!(out, "(b) one Opus encode, 48 kHz stereo, 20 ms frames");
    let _ = writeln!(
        out,
        "    bitrate  complexity     ms/s   us/frame  actual kbps"
    );
    let mut rows = vec![(OLD_BITRATE, OLD_COMPLEXITY)];
    rows.extend((5..=10).rev().map(|c| (DEFAULT_OPUS_BITRATE, c)));
    let default = OpusSettings::default();
    if !rows.contains(&(default.bitrate, default.complexity)) {
        rows.push((default.bitrate, default.complexity));
    }
    let (mut old_ms, mut new_ms) = (None, None);
    for (bitrate, complexity) in rows {
        let settings = OpusSettings {
            bitrate,
            complexity,
        };
        match encode(&pcm, settings) {
            Ok(e) if e.frames > 0 => {
                let secs_encoded = e.frames as f64 * FRAME_SAMPLES as f64 / f64::from(SAMPLE_RATE);
                let ms = ms_per_sec(e.time, secs_encoded);
                let us = e.time.as_secs_f64() * 1e6 / e.frames as f64;
                let kbps = e.bytes as f64 * 8.0 / secs_encoded / 1000.0;
                let mut note = "";
                if (bitrate, complexity) == (OLD_BITRATE, OLD_COMPLEXITY) {
                    old_ms = Some(ms);
                    note = "  <- songbird default (before)";
                }
                if settings == default {
                    new_ms = Some(ms);
                    note = "  <- hub default";
                }
                let _ = writeln!(
                    out,
                    "    {:4} k       {complexity:2}      {ms:8.3}   {us:8.1}     {kbps:6.1}{note}",
                    bitrate / 1000
                );
            }
            Ok(_) => {
                let _ = writeln!(out, "    {bitrate} c{complexity}: no frames");
            }
            Err(e) => {
                let _ = writeln!(out, "    {bitrate} c{complexity}: {e}");
            }
        }
    }

    // Projection.
    if let (Some(dec), Some(old), Some(new)) = (decode_ms, old_ms, new_ms) {
        let before = GUILDS * (dec + old);
        let after = dec + new;
        let _ = writeln!(out, "\nprojection for {GUILDS:.0} guilds (decode + encode only; mixing, encryption and sending not included)");
        let _ = writeln!(
            out,
            "    before (per guild decode + encode): {before:8.1} ms/s = {:5.1}% of one core",
            before / 10.0
        );
        let _ = writeln!(
            out,
            "    after  (once in the hub):           {after:8.1} ms/s = {:5.1}% of one core",
            after / 10.0
        );
    }

    effect_section(&mut out, &pcm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_argument() {
        assert_eq!(parse_secs(None), Ok(DEFAULT_SECS));
        assert_eq!(parse_secs(Some("5")), Ok(5));
        assert!(parse_secs(Some("0")).is_err());
        assert!(parse_secs(Some("x")).is_err());
        assert!(parse_secs(Some("100000")).is_err());
    }

    #[test]
    fn encoder_measurement_counts_every_frame() {
        let pcm = synthetic(1);
        assert_eq!(pcm.len(), 96_000);
        assert!(pcm.iter().all(|s| s.abs() < 1.0));
        let e = encode(&pcm, OpusSettings::default()).unwrap();
        assert_eq!(e.frames, 50);
        assert!(e.bytes > 50 * 20);
        assert!((ms_per_sec(Duration::from_millis(30), 2.0) - 15.0).abs() < 1e-9);
    }

    #[test]
    fn effect_mix_runs_over_real_frames() {
        let pcm = synthetic(1);
        let radio = hub_frames(&pcm).unwrap();
        assert_eq!(radio.len(), 50);
        let effects = Effects::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("effects"));
        let effect = effects.list()[0].frames();
        assert!(mix(&radio, effect).unwrap() > Duration::ZERO);
        let mut out = String::new();
        effect_section(&mut out, &pcm);
        assert!(out.contains("ms/s"), "{out}");
    }
}
