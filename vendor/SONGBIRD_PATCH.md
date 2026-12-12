# Patched songbird

`vendor/songbird` is [songbird](https://github.com/serenity-rs/songbird) **0.6.1** as published on crates.io (upstream commit `957e17fcbc687cd88979c90b76bdf79017803b09`, see `songbird/.cargo_vcs_info.json`), plus one small patch. The root `Cargo.toml` swaps it in with:

```toml
[patch.crates-io]
songbird = { path = "vendor/songbird" }
```

License: ISC, `songbird/LICENSE.md` (copied from the upstream repository at that commit; the crates.io package does not ship it).

## Why

The production VPS freezes single vCPUs for 50 to 170 ms at a time. Songbird's mixer thread sends one RTP packet per 20 ms tick itself (`src/driver/scheduler/live.rs`: sleep to the deadline, then `mixer.send_packet`), so a freeze makes packets leave late and then in a catch-up burst: a stutter followed by sped-up audio. All vCPUs are almost never frozen at the same moment, so the patch separates producing a packet from transmitting it: the mixer hands each finished packet to a pacer, which sends it a fixed delay later, on an even 20 ms grid, from whichever of several CPU-pinned threads is awake.

## What changed

Compared with the crates.io package:

| File | Change |
|---|---|
| `src/driver/pacer.rs` | **New.** The whole pacer: `Config` (env), `Schedule` (due-time assignment), `Pacer` (sender threads + shared queue), `Stream` (one connection), `config()`, `global()`. |
| `src/driver/mod.rs` | `pub mod pacer;` |
| `src/driver/tasks/message/mixer.rs` | `MixerConnection` gets the field `pacer: Option<pacer::Stream>` and the method `send_voice(&self, packet)`, which queues on the pacer, or sends on `udp_tx` when the field is `None`. |
| `src/driver/tasks/mixer/mod.rs` | In `Mixer::send_packet_`, both `conn.udp_tx.send(packet)?` become `conn.send_voice(packet)?`. Keepalives (`check_and_send_keepalive`) still use `udp_tx` directly. |
| `src/driver/connection/mod.rs` | Where `MixerConnection` is built in `Connection::new_inner`: `pacer: crate::driver::pacer::Stream::new(&udp_tx),` |
| `src/driver/test_impls.rs` | `pacer: None,` in the two test `MixerConnection` literals (only compiled for songbird's own tests / `internals`). |
| `Cargo.toml` | `[target.'cfg(target_os = "linux")'.dependencies.libc] version = "0.2"` (for `sched_getaffinity` / `sched_setaffinity`). `Cargo.toml.orig` is untouched. |
| `LICENSE.md` | Added from the upstream repository. |
| `Cargo.lock`, `.cargo-ok` | Not copied (unused for a path dependency). |

Nothing else is touched: RTP sequence numbers, timestamps, nonces, encryption (transport and DAVE) and the mixer's timing are exactly upstream. The pacer only sees finished, encrypted packets and copies them.

In this repository's history the commit `chore(vendor): add pristine songbird 0.6.1` holds the unmodified package, so `git diff <that commit> HEAD -- vendor/songbird` is the whole patch. Against a pristine copy on disk:

```sh
diff -ru ~/.cargo/registry/src/index.crates.io-*/songbird-0.6.1 vendor/songbird
```

(a pristine copy appears in the registry after `cargo fetch` in any project that depends on songbird 0.6.1 without the patch, or download `https://crates.io/api/v1/crates/songbird/0.6.1/download`).

## How the pacer behaves

- One `Stream` per voice connection, created with the connection, holding a `try_clone` of its UDP socket. A reconnect builds a new `MixerConnection`, hence a new stream with a fresh schedule.
- Due time of a packet: `previous due + 20 ms` if that is not in the past, otherwise `now + delay` (stream start, or the queue ran dry). If the due time would be more than `delay + 1 s` ahead of now, the stream is re-anchored to `now + delay` and its still-queued packets are discarded (debug log), so the queue is bounded to about `(delay + 1 s) / 20 ms` packets per stream and packets never leave out of order because of the re-anchor.
- Sender threads `dfm-pacer-N` start on first use. Each one sleeps until the earliest due time (at most 20 ms), pops everything that is due while holding the queue lock, and sends after releasing it.
- On Linux each thread is pinned to its own CPU, spread evenly over the CPUs in the process's affinity mask. Elsewhere threads are not pinned.
- Packets of a closed connection are still sent for up to `delay` (+ backlog) through the stream's own socket clone. Send errors never panic: `WouldBlock` is ignored, others are logged at debug level.
- Environment (read once): `DFM_PACER=0` disables it (then `send_voice` sends directly, as upstream), `DFM_PACER_DELAY_MS` (default 300, clamped to 20..5000), `DFM_PACER_THREADS` (default `min(4, available cores)`, max 16).

Known limits: the mixer thread itself can still be frozen; that is only hidden while the freeze is shorter than the delay (otherwise the queue runs dry: a gap, then a clean restart instead of a burst). A sender thread frozen in the few microseconds between taking a packet off the queue and sending it delays that one packet, and the next packet may overtake it; Discord's receivers reorder by RTP sequence number.

## Opus encoder complexity

A second, unrelated patch. Upstream creates the mixer's Opus encoder with libopus's default complexity (10) and offers no way to change it. The bot normally bypasses that encoder (the hub's Opus frames pass through untouched, see the README's "Scaling notes"), but a guild whose volume is not 100% is decoded, scaled and re-encoded by songbird, and should then cost the same as the hub's own encoder.

| File | Change |
|---|---|
| `src/driver/mod.rs` | New `pub fn set_opus_complexity(u8)` and `pub(crate) fn opus_complexity()`, backed by a static (default 10, as upstream). |
| `src/driver/tasks/mixer/mod.rs` | `new_encoder` calls `encoder.set_complexity(crate::driver::opus_complexity())?` after setting the bitrate. |

The bot calls `songbird::driver::set_opus_complexity` once at startup with `DFM_OPUS_COMPLEXITY` (`src/main.rs`). Without that call behaviour is exactly upstream. When upgrading songbird, re-apply these two edits; search for `fn new_encoder`.

## Tests

The pacer's tests live in the bot crate (`src/jitter.rs`), because `cargo test` at the repository root does not run a path dependency's own tests. `davinci-fm --jitter-test [seconds]` measures it on a host.

## Upgrading songbird

1. Replace `vendor/songbird` with the new crates.io package (`src/`, `Cargo.toml`, `Cargo.toml.orig`, `README.md`, `build.rs`, `.cargo_vcs_info.json`) and the matching `LICENSE.md`; bump the version in the root `Cargo.toml` if needed.
2. Copy `src/driver/pacer.rs` back in unchanged. It depends only on `crate::constants::TIMESTEP_LENGTH`, `parking_lot`, `tracing` and (Linux) `libc`.
3. Re-apply the six small edits from the table above. Search for `udp_tx` in `src/driver` to find every place a voice packet is sent or a `MixerConnection` is built.
4. `cargo update -p songbird`, check that `git diff Cargo.lock` only shows what the new songbird version needs, then `cargo test`, `cargo build --release` and `davinci-fm --jitter-test 10`.

If upstream ever sends voice packets from somewhere other than `Mixer::send_packet_`, route that path through `MixerConnection::send_voice` too, or packets of one connection will leave out of order.
