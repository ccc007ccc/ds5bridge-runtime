//! Single-producer single-consumer rings, for handing samples between the
//! native ALSA workers and the engine thread.
//!
//! The realtime side may not take a lock, allocate, or block: a process
//! PCM worker that stalls can stall the native USB stream, not just this crate.
//! Everything here is therefore two atomics and a fixed slab, and the failure
//! mode for a full ring is to drop and count — a dropped audio frame is a
//! click, a blocked callback is a seized audio server.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// A byte ring for PCM.
///
/// Capacity is rounded up to a power of two so the indices can run free and be
/// masked, which is what makes overflow arithmetic safe with plain wrapping.
pub struct ByteRing {
    buffer: Box<[std::cell::UnsafeCell<u8>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// Safety: the ring is SPSC by construction — one side only ever writes `head`
// and reads `tail`, the other only writes `tail` and reads `head`, and each
// byte cell is touched by exactly one side at a time because the indices
// partition the buffer.
unsafe impl Send for ByteRing {}
unsafe impl Sync for ByteRing {}

impl ByteRing {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.next_power_of_two();
        let buffer = (0..capacity)
            .map(|_| std::cell::UnsafeCell::new(0u8))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        ByteRing {
            buffer,
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.head
            .load(Ordering::Acquire)
            .wrapping_sub(self.tail.load(Ordering::Acquire))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes dropped because the consumer fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Producer side. Whole-or-nothing: audio is framed, and half a frame is
    /// worse than none, because everything after it would be misaligned.
    pub fn push(&self, bytes: &[u8]) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) + bytes.len() > self.buffer.len() {
            self.dropped
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            return false;
        }
        for (offset, byte) in bytes.iter().enumerate() {
            let index = head.wrapping_add(offset) & self.mask;
            // Safety: SPSC — this side owns every index in [tail+cap, head)
            // and no reader touches them until head is published below.
            unsafe { *self.buffer[index].get() = *byte };
        }
        self.head
            .store(head.wrapping_add(bytes.len()), Ordering::Release);
        true
    }

    /// Consumer side. Whole-or-nothing, for the same framing reason.
    pub fn pop(&self, out: &mut [u8]) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if head.wrapping_sub(tail) < out.len() {
            return false;
        }
        for (offset, byte) in out.iter_mut().enumerate() {
            let index = tail.wrapping_add(offset) & self.mask;
            // Safety: SPSC — the producer published these bytes with the
            // Release store above and will not rewrite them until tail moves.
            *byte = unsafe { *self.buffer[index].get() };
        }
        self.tail
            .store(tail.wrapping_add(out.len()), Ordering::Release);
        true
    }

    /// Pop up to `out.len()` bytes; the shortfall is left untouched.
    /// For the source stream, where a late microphone frame must become
    /// silence rather than a stalled callback.
    pub fn pop_up_to(&self, out: &mut [u8]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let take = out.len().min(head.wrapping_sub(tail));
        for offset in 0..take {
            let index = tail.wrapping_add(offset) & self.mask;
            // Safety: as in pop().
            out[offset] = unsafe { *self.buffer[index].get() };
        }
        self.tail.store(tail.wrapping_add(take), Ordering::Release);
        take
    }
}

/// Wakes the engine when a producer has given it work.
///
/// Both producers use it: the ALSA capture worker after pushing PCM, and
/// the input hot path after pushing a microphone frame. Neither may block, and
/// the engine sleeps indefinitely between them, so the wake has to be both
/// realtime-safe and impossible to lose.
///
/// `Thread::unpark` is the only notification primitive here that is both
/// realtime-safe and free of the lost-wakeup race. It is an atomic swap plus a
/// futex wake — no lock, no allocation — and its permit is *sticky*: an unpark
/// that arrives before the park makes the next park return immediately. A
/// condvar has neither property: closing its check-then-wait window needs the
/// producer to take the mutex, and not closing it loses the edge.
///
/// The handle arrives after the ALSA worker does, so it lives behind a
/// `OnceLock`. `before_attach` closes the only window `Thread::unpark` cannot:
/// work published before the thread handle itself exists.
#[derive(Default)]
pub struct Waker {
    thread: std::sync::OnceLock<std::thread::Thread>,
    before_attach: AtomicBool,
}

impl Waker {
    /// Called from a PCM producer or the controller input path. Never blocks.
    pub fn wake(&self) {
        if let Some(thread) = self.thread.get() {
            thread.unpark();
            return;
        }

        // Publish the pending edge before checking the OnceLock again. This
        // pairs with attach() so neither order of the two operations can lose
        // the first producer wake.
        self.before_attach.store(true, Ordering::Release);
        if let Some(thread) = self.thread.get() {
            if self.before_attach.swap(false, Ordering::AcqRel) {
                thread.unpark();
            }
        }
    }

    /// Called once, when the thread to wake exists.
    pub fn attach(&self, thread: std::thread::Thread) {
        if self.thread.set(thread).is_ok() && self.before_attach.swap(false, Ordering::AcqRel) {
            self.thread
                .get()
                .expect("thread was just attached")
                .unpark();
        }
    }
}

/// A slot ring for microphone Opus frames.
///
/// The producer is the input hot path, so a push is a copy into a
/// preallocated slot and two atomic operations — no allocation, no lock, and
/// a full ring drops the frame rather than delaying a controller report.
pub struct MicRing {
    slots: Box<[std::cell::UnsafeCell<[u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN]>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// Safety: same SPSC partition argument as ByteRing.
unsafe impl Send for MicRing {}
unsafe impl Sync for MicRing {}

impl MicRing {
    pub fn new(slots: usize) -> Self {
        let slots = slots.next_power_of_two();
        MicRing {
            slots: (0..slots)
                .map(|_| {
                    std::cell::UnsafeCell::new(
                        [0u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN],
                    )
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            mask: slots - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn push(&self, frame: &[u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN]) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.slots.len() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        // Safety: SPSC — the slot at head is unpublished until the store below.
        unsafe { *self.slots[head & self.mask].get() = *frame };
        self.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    pub fn pop(&self, out: &mut [u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN]) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if head == tail {
            return false;
        }
        // Safety: published by the Release store in push.
        *out = unsafe { *self.slots[tail & self.mask].get() };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_come_out_in_order_across_wraparound() {
        let ring = ByteRing::new(64);
        let mut expected = 0u32;
        // Push and pop unequal sizes long enough to wrap several times.
        let mut pending = Vec::new();
        for round in 0..200u32 {
            let chunk: Vec<u8> = (0..7).map(|i| (round * 7 + i) as u8).collect();
            if ring.push(&chunk) {
                pending.extend_from_slice(&chunk);
            }
            if round % 3 == 0 {
                let mut out = [0u8; 11];
                if ring.pop(&mut out) {
                    for byte in out {
                        assert_eq!(byte, pending[expected as usize], "order broke");
                        expected += 1;
                    }
                }
            }
        }
        assert!(expected > 0, "the test must actually have popped something");
    }

    #[test]
    fn a_full_ring_drops_the_frame_and_counts_it() {
        let ring = ByteRing::new(16);
        assert!(ring.push(&[1; 12]));
        assert!(!ring.push(&[2; 12]), "would not fit");
        assert_eq!(ring.dropped(), 12);
        // The first frame is intact: rejection is whole-or-nothing.
        let mut out = [0u8; 12];
        assert!(ring.pop(&mut out));
        assert_eq!(out, [1; 12]);
    }

    #[test]
    fn popping_more_than_present_takes_nothing() {
        let ring = ByteRing::new(16);
        ring.push(&[7; 4]);
        let mut out = [0u8; 8];
        assert!(!ring.pop(&mut out), "framed reads are whole-or-nothing");
        assert_eq!(ring.len(), 4, "a failed pop must not consume");
    }

    #[test]
    fn pop_up_to_gives_what_there_is() {
        let ring = ByteRing::new(16);
        ring.push(&[9; 5]);
        let mut out = [0u8; 8];
        assert_eq!(ring.pop_up_to(&mut out), 5);
        assert_eq!(&out[..5], &[9; 5]);
        assert_eq!(ring.pop_up_to(&mut out), 0);
    }

    #[test]
    fn mic_slots_preserve_frames_and_drop_when_full() {
        let ring = MicRing::new(2);
        let frame_a = [0xAAu8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN];
        let frame_b = [0xBBu8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN];
        let frame_c = [0xCCu8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN];
        assert!(ring.push(&frame_a));
        assert!(ring.push(&frame_b));
        assert!(!ring.push(&frame_c), "full: the hot path must not wait");
        assert_eq!(ring.dropped(), 1);

        let mut out = [0u8; ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN];
        assert!(ring.pop(&mut out));
        assert_eq!(out, frame_a);
        assert!(ring.pop(&mut out));
        assert_eq!(out, frame_b);
        assert!(!ring.pop(&mut out));
    }

    #[test]
    fn wake_before_attach_preserves_the_first_notification() {
        // Remove any unrelated permit before testing this Waker's edge.
        std::thread::park_timeout(std::time::Duration::ZERO);
        let waker = Waker::default();
        waker.wake();
        waker.attach(std::thread::current());

        let (cancel_watchdog, watchdog_cancelled) = std::sync::mpsc::channel();
        let timed_out = std::sync::Arc::new(AtomicBool::new(false));
        let watchdog_timed_out = std::sync::Arc::clone(&timed_out);
        let parked_thread = std::thread::current();
        let watchdog = std::thread::spawn(move || {
            if watchdog_cancelled
                .recv_timeout(std::time::Duration::from_secs(1))
                .is_err()
            {
                watchdog_timed_out.store(true, Ordering::Release);
                parked_thread.unpark();
            }
        });

        std::thread::park();
        let _ = cancel_watchdog.send(());
        watchdog.join().unwrap();
        assert!(!timed_out.load(Ordering::Acquire));
    }

    #[test]
    fn rings_move_between_threads() {
        let ring = std::sync::Arc::new(ByteRing::new(4096));
        let producer = std::sync::Arc::clone(&ring);
        let writer = std::thread::spawn(move || {
            for round in 0..1000u32 {
                while !producer.push(&round.to_le_bytes()) {
                    std::thread::yield_now();
                }
            }
        });
        let mut seen = 0u32;
        let mut out = [0u8; 4];
        while seen < 1000 {
            if ring.pop(&mut out) {
                assert_eq!(u32::from_le_bytes(out), seen);
                seen += 1;
            } else {
                std::thread::yield_now();
            }
        }
        writer.join().unwrap();
    }
}
