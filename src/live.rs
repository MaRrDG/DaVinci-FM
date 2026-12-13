//! The web player's fan-out: the station's MP3 frames, untouched, to every browser on
//! `/live`.
//!
//! The hub's network task cuts the upstream bytes into whole frames (`mp3::Framer`) and
//! hands each batch to the [`Tee`], which appends the same shared buffer (`Bytes`, a
//! reference count, no copy) to every listener's [`Queue`]. Nothing is decoded or
//! encoded for the web: a listener costs a queue push and a socket write per batch.
//!
//! * A new listener is primed with the last [`PRIME`] of audio, starting on a frame
//!   boundary, so the browser starts playing at once.
//! * A listener whose queue holds more than [`BACKLOG_MAX`] bytes (a paused tab, a
//!   connection slower than the stream) is disconnected and its queue freed; the hub
//!   never waits for it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;

use crate::mp3::Frames;

/// Audio a new listener gets at once, from just behind the live edge.
pub const PRIME: Duration = Duration::from_secs(2);
/// Unsent bytes after which a listener is dropped: 256 KiB, about 16 s at 128 kbps.
pub const BACKLOG_MAX: usize = 256 * 1024;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Inner {
    items: VecDeque<Bytes>,
    bytes: usize,
    waker: Option<Waker>,
    closed: bool,
}

/// One listener's bounded queue: the hub pushes, the HTTP response body pops.
#[derive(Default)]
pub struct Queue(Mutex<Inner>);

impl Queue {
    /// Appends a batch; never blocks. `false` (and the queue emptied and closed) when the
    /// listener fell more than `max` bytes behind, or is already closed.
    fn push(&self, batch: &Bytes, max: usize) -> bool {
        let mut q = lock(&self.0);
        if q.closed {
            return false;
        }
        let keep = q.bytes + batch.len() <= max;
        if keep {
            q.items.push_back(batch.clone());
            q.bytes += batch.len();
        } else {
            q.items.clear();
            q.bytes = 0;
            q.closed = true;
        }
        let waker = q.waker.take();
        drop(q);
        if let Some(w) = waker {
            w.wake();
        }
        keep
    }

    /// Ends the stream (the hub gave up); what is queued is still delivered.
    fn close(&self) {
        let waker = {
            let mut q = lock(&self.0);
            q.closed = true;
            q.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Next batch for the response body; `None` once closed and drained.
    pub fn poll_pop(&self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        let mut q = lock(&self.0);
        if let Some(batch) = q.items.pop_front() {
            q.bytes -= batch.len();
            return Poll::Ready(Some(batch));
        }
        if q.closed {
            return Poll::Ready(None);
        }
        if !q.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
            q.waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }

    #[cfg(test)]
    pub fn queued(&self) -> (usize, bool) {
        let q = lock(&self.0);
        (q.bytes, q.closed)
    }
}

/// Every web listener, and the last [`PRIME`] of audio for the next one.
#[derive(Default)]
pub struct Tee {
    clients: Vec<(u64, Arc<Queue>)>,
    recent: VecDeque<(Bytes, Duration)>,
    recent_len: Duration,
    next_id: u64,
}

impl Tee {
    pub fn len(&self) -> usize {
        self.clients.len()
    }

    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    /// Registers a listener, primed with the recent audio.
    pub fn add(&mut self) -> (u64, Arc<Queue>) {
        let id = self.next_id;
        self.next_id += 1;
        let queue = Arc::new(Queue::default());
        for (batch, _) in &self.recent {
            queue.push(batch, BACKLOG_MAX);
        }
        self.clients.push((id, queue.clone()));
        (id, queue)
    }

    /// Unregisters a listener; `false` if it was not registered (any more).
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.clients.len();
        self.clients.retain(|(i, _)| *i != id);
        self.clients.len() != before
    }

    /// Hands whole frames to every listener; returns how many were dropped for lagging.
    pub fn publish(&mut self, frames: Frames) -> usize {
        if frames.count == 0 {
            return 0;
        }
        let batch = Bytes::from(frames.bytes);
        let before = self.clients.len();
        self.clients
            .retain(|(_, queue)| queue.push(&batch, BACKLOG_MAX));
        self.recent.push_back((batch, frames.duration));
        self.recent_len += frames.duration;
        while let Some((_, d)) = self.recent.front() {
            if self.recent_len - *d < PRIME {
                break;
            }
            self.recent_len -= *d;
            self.recent.pop_front();
        }
        before - self.clients.len()
    }

    /// A new upstream connection (or none): old audio is not primed any more.
    pub fn forget_recent(&mut self) {
        self.recent.clear();
        self.recent_len = Duration::ZERO;
    }

    /// The stream is over for everybody: every listener's response ends.
    pub fn close_all(&mut self) {
        for (_, queue) in self.clients.drain(..) {
            queue.close();
        }
        self.forget_recent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp3::{test_frame, Header};
    use std::task::Wake;

    struct Flag(std::sync::atomic::AtomicBool);
    impl Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// `n` frames of the test stream as one batch, the first frame marked with `tag`.
    fn batch(n: usize, tag: u8) -> Frames {
        let mut bytes = Vec::new();
        for i in 0..n {
            bytes.extend_from_slice(&test_frame(false, if i == 0 { tag } else { 0 }));
        }
        Frames {
            bytes,
            count: n,
            duration: Duration::from_micros(26_122 * n as u64),
        }
    }

    fn drain(queue: &Queue) -> Vec<Bytes> {
        let flag = Arc::new(Flag(false.into()));
        let waker = Waker::from(flag);
        let mut cx = Context::from_waker(&waker);
        let mut out = Vec::new();
        while let Poll::Ready(Some(b)) = queue.poll_pop(&mut cx) {
            out.push(b);
        }
        out
    }

    #[test]
    fn a_new_listener_is_primed_with_the_last_two_seconds_from_a_frame() {
        let mut tee = Tee::default();
        // Ten seconds before anybody listens: 4 frames (about 0.1 s) per batch.
        for tag in 0..96u8 {
            tee.publish(batch(4, tag));
        }
        let (_, queue) = tee.add();
        let primed = drain(&queue);
        let secs: f64 = primed.len() as f64 * 4.0 * 0.026_122;
        assert!((2.0..2.2).contains(&secs), "{secs} s primed");
        // Newest audio, in order, each batch starting on a frame header.
        let tags: Vec<u8> = primed.iter().map(|b| b[4]).collect();
        assert_eq!(*tags.last().unwrap(), 95);
        assert!(tags.windows(2).all(|w| w[1] == w[0] + 1));
        assert!(primed.iter().all(|b| Header::parse(b).is_some()));
        // Then it follows live, without a gap.
        tee.publish(batch(4, 96));
        assert_eq!(drain(&queue)[0][4], 96);
        // A new connection: nothing stale is primed.
        tee.forget_recent();
        let (_, fresh) = tee.add();
        assert!(drain(&fresh).is_empty());
    }

    #[test]
    fn a_listener_that_stops_reading_is_dropped_and_the_others_keep_going() {
        let mut tee = Tee::default();
        let (_, slow) = tee.add();
        let (_, fast) = tee.add();
        let mut dropped = 0;
        let mut heard = 0;
        // A minute of audio; `slow` never reads.
        for tag in 0..575u32 {
            dropped += tee.publish(batch(4, tag as u8));
            heard += drain(&fast).len();
            assert!(slow.queued().0 <= BACKLOG_MAX, "unbounded queue");
        }
        assert_eq!(dropped, 1);
        assert_eq!(heard, 575, "the reading listener lost nothing");
        assert_eq!(tee.len(), 1);
        // Dropped: its queue was freed and its response ends.
        assert_eq!(slow.queued(), (0, true));
        assert!(drain(&slow).is_empty());
        let flag = Arc::new(Flag(false.into()));
        let waker = Waker::from(flag);
        assert!(matches!(
            slow.poll_pop(&mut Context::from_waker(&waker)),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn pushing_wakes_the_reader_and_close_ends_after_the_queue() {
        let mut tee = Tee::default();
        let (id, queue) = tee.add();
        let flag = Arc::new(Flag(false.into()));
        let waker = Waker::from(flag.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(queue.poll_pop(&mut cx).is_pending());
        tee.publish(batch(1, 7));
        assert!(flag.0.load(std::sync::atomic::Ordering::SeqCst), "woken");
        tee.publish(batch(1, 8));
        tee.close_all();
        assert_eq!(tee.len(), 0);
        assert!(!tee.remove(id));
        assert_eq!(drain(&queue).len(), 2, "queued audio still delivered");
        assert!(matches!(queue.poll_pop(&mut cx), Poll::Ready(None)));
    }
}
