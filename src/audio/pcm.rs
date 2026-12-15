//! Hardware sample packing for exclusive Windows output (WASAPI Exclusive and ASIO).
//!
//! Decoded audio inside the engine is normalized `f32` in `[-1.0, 1.0]`, which encodes
//! 16-bit and 24-bit integer audio without loss. Converting back with symmetric power-of-two
//! scaling (`* 32768.0` for 16-bit, `* 8388608.0` for 24-bit) recovers the exact integer
//! samples produced by Symphonia and `PcmSource`.

/// Sample representation accepted by an exclusive hardware endpoint or ASIO driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    I16,
    I24,
    /// 24-bit PCM MSB-aligned inside a 32-bit little-endian container (low 8 bits zero).
    I24In32,
    I32,
    F32,
    F64,
    // ASIO right-aligned 32-bit integer bus layouts.
    I32Lsb16,
    I32Lsb18,
    I32Lsb20,
    I32Lsb24,
    // Big-endian ASIO driver formats.
    I16Be,
    I24Be,
    I32Be,
    F32Be,
    F64Be,
}

impl SampleFormat {
    /// Bytes per single-channel sample in the hardware buffer.
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16 | Self::I16Be => 2,
            Self::I24 | Self::I24Be => 3,
            Self::I24In32
            | Self::I32
            | Self::F32
            | Self::I32Lsb16
            | Self::I32Lsb18
            | Self::I32Lsb20
            | Self::I32Lsb24
            | Self::I32Be
            | Self::F32Be => 4,
            Self::F64 | Self::F64Be => 8,
        }
    }

    /// Number of integer-exact bit-depth levels this hardware sample format can preserve
    /// from the engine's normalized `f32` pipeline (24-bit integer exactness).
    pub fn precision_bits(self) -> u32 {
        match self {
            Self::I16 | Self::I16Be | Self::I32Lsb16 => 16,
            Self::I32Lsb18 => 18,
            Self::I32Lsb20 => 20,
            Self::I24 | Self::I24In32 | Self::I32Lsb24 | Self::I24Be | Self::I32 | Self::I32Be | Self::F32 | Self::F32Be => 24,
            Self::F64 | Self::F64Be => 53,
        }
    }

    /// Short human label for Settings and Stats for nerds.
    pub fn label(self) -> &'static str {
        match self {
            Self::I16 | Self::I16Be | Self::I32Lsb16 => "16-bit",
            Self::I32Lsb18 => "18-bit",
            Self::I32Lsb20 => "20-bit",
            Self::I24 | Self::I24In32 | Self::I32Lsb24 | Self::I24Be => "24-bit",
            Self::I32 | Self::I32Be => "32-bit",
            Self::F32 | Self::F32Be => "32-bit float",
            Self::F64 | Self::F64Be => "64-bit float",
        }
    }
}

#[inline]
fn to_i16(s: f32) -> i16 {
    (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[inline]
fn to_i24(s: f32) -> i32 {
    (s * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32
}

#[inline]
fn to_i18(s: f32) -> i32 {
    (s * 131_072.0).round().clamp(-131_072.0, 131_071.0) as i32
}

#[inline]
fn to_i20(s: f32) -> i32 {
    (s * 524_288.0).round().clamp(-524_288.0, 524_287.0) as i32
}

#[inline]
fn to_i32(s: f32) -> i32 {
    ((s as f64) * 2_147_483_648.0).round().clamp(-2_147_483_648.0, 2_147_483_647.0) as i32
}

#[inline]
fn write_one(s: f32, dst: &mut [u8], format: SampleFormat) {
    let s = if s.is_finite() { s } else { 0.0 };
    match format {
        SampleFormat::I16 => dst[..2].copy_from_slice(&to_i16(s).to_le_bytes()),
        SampleFormat::I16Be => dst[..2].copy_from_slice(&to_i16(s).to_be_bytes()),
        SampleFormat::I24 => {
            let b = to_i24(s).to_le_bytes();
            dst[..3].copy_from_slice(&b[..3]);
        }
        SampleFormat::I24Be => {
            let b = to_i24(s).to_be_bytes();
            dst[..3].copy_from_slice(&b[1..4]);
        }
        SampleFormat::I24In32 => {
            let shifted = to_i24(s) << 8;
            dst[..4].copy_from_slice(&shifted.to_le_bytes());
        }
        SampleFormat::I32 => dst[..4].copy_from_slice(&to_i32(s).to_le_bytes()),
        SampleFormat::I32Be => dst[..4].copy_from_slice(&to_i32(s).to_be_bytes()),
        SampleFormat::I32Lsb16 => dst[..4].copy_from_slice(&(to_i16(s) as i32).to_le_bytes()),
        SampleFormat::I32Lsb18 => dst[..4].copy_from_slice(&to_i18(s).to_le_bytes()),
        SampleFormat::I32Lsb20 => dst[..4].copy_from_slice(&to_i20(s).to_le_bytes()),
        SampleFormat::I32Lsb24 => dst[..4].copy_from_slice(&to_i24(s).to_le_bytes()),
        SampleFormat::F32 => dst[..4].copy_from_slice(&s.clamp(-1.0, 1.0).to_le_bytes()),
        SampleFormat::F32Be => dst[..4].copy_from_slice(&s.clamp(-1.0, 1.0).to_be_bytes()),
        SampleFormat::F64 => dst[..8].copy_from_slice(&(s.clamp(-1.0, 1.0) as f64).to_le_bytes()),
        SampleFormat::F64Be => dst[..8].copy_from_slice(&(s.clamp(-1.0, 1.0) as f64).to_be_bytes()),
    }
}

/// Packs interleaved `f32` samples into an endpoint byte slice (WASAPI Exclusive).
pub fn write_interleaved(samples: &[f32], out: &mut [u8], format: SampleFormat) {
    let step = format.bytes_per_sample();
    for (s, dst) in samples.iter().copied().zip(out.chunks_exact_mut(step)) {
        write_one(s, dst, format);
    }
}

/// Packs one channel of interleaved `f32` samples into a planar ASIO buffer.
///
/// # Safety
/// `out` must point to at least `frames * format.bytes_per_sample()` writable bytes.
#[cfg_attr(not(windows), allow(dead_code))]
pub unsafe fn write_planar_channel(samples: &[f32], channel: usize, channels: usize, frames: usize, out: *mut u8, format: SampleFormat) {
    let step = format.bytes_per_sample();
    let buf = unsafe { std::slice::from_raw_parts_mut(out, frames * step) };
    for frame in 0..frames {
        let s = samples.get(frame * channels + channel).copied().unwrap_or(0.0);
        write_one(s, &mut buf[frame * step..(frame + 1) * step], format);
    }
}

/// Pulls `count` samples from `source`, padding with `0.0` if the source ends early.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pull_samples(source: &mut (impl Iterator<Item = f32> + ?Sized), dst: &mut Vec<f32>, count: usize) {
    dst.clear();
    dst.reserve(count);
    for _ in 0..count {
        dst.push(source.next().unwrap_or(0.0));
    }
}

/// Shared lock-free backing storage accessed exclusively via non-clonable SPSC handles.
struct RingInner {
    buf: Box<[std::cell::UnsafeCell<f32>]>,
    mask: usize,
    read: std::sync::atomic::AtomicUsize,
    write: std::sync::atomic::AtomicUsize,
    flush_req: std::sync::atomic::AtomicU64,
    acked_epoch: std::sync::atomic::AtomicU64,
    cut_write: std::sync::atomic::AtomicUsize,
}

// Safety: Only `RingProducer` mutates `write`, `acked_epoch`, `cut_write`, and writes slots
// in `[write, read + cap)`, while only `RingConsumer` mutates `read` and reads slots published
// by a Release store to `write` / `acked_epoch`. Keeping both ends non-clonable and `!Sync`
// prevents concurrent producers or consumers statically.
unsafe impl Send for RingInner {}
unsafe impl Sync for RingInner {}

/// Single-producer write half of the lock-free audio ring buffer (`Send`, not `Sync` or `Clone`).
#[cfg_attr(not(windows), allow(dead_code))]
pub struct RingProducer {
    inner: std::sync::Arc<RingInner>,
    local_epoch: u64,
    _not_sync: std::marker::PhantomData<*mut f32>,
}

unsafe impl Send for RingProducer {}

/// Single-consumer read half of the lock-free audio ring buffer (`Send`, not `Sync` or `Clone`).
#[cfg_attr(not(windows), allow(dead_code))]
pub struct RingConsumer {
    inner: std::sync::Arc<RingInner>,
    seen_flush: u64,
    _not_sync: std::marker::PhantomData<*mut f32>,
}

unsafe impl Send for RingConsumer {}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn ring_channel(min_samples: usize) -> (RingProducer, RingConsumer) {
    let cap = min_samples.max(2).next_power_of_two();
    let buf = (0..cap).map(|_| std::cell::UnsafeCell::new(0.0)).collect::<Vec<_>>().into_boxed_slice();
    let inner = std::sync::Arc::new(RingInner {
        buf,
        mask: cap - 1,
        read: std::sync::atomic::AtomicUsize::new(0),
        write: std::sync::atomic::AtomicUsize::new(0),
        flush_req: std::sync::atomic::AtomicU64::new(0),
        acked_epoch: std::sync::atomic::AtomicU64::new(0),
        cut_write: std::sync::atomic::AtomicUsize::new(0),
    });
    let producer = RingProducer { inner: inner.clone(), local_epoch: 0, _not_sync: std::marker::PhantomData };
    let consumer = RingConsumer {
        inner,
        seen_flush: 0,
        _not_sync: std::marker::PhantomData,
    };
    (producer, consumer)
}

#[cfg_attr(not(windows), allow(dead_code))]
impl RingProducer {
    #[cfg(test)]
    pub fn capacity(&self) -> usize {
        self.inner.buf.len()
    }

    /// Publishes an explicit write-cursor boundary before producing any post-flush chunks so
    /// the consumer can discard pre-seek samples without skipping post-seek commits.
    pub fn sync_flush(&mut self) -> u64 {
        let req = self.inner.flush_req.load(std::sync::atomic::Ordering::Acquire);
        if req != self.local_epoch {
            let w = self.inner.write.load(std::sync::atomic::Ordering::Relaxed);
            self.inner.cut_write.store(w, std::sync::atomic::Ordering::Release);
            self.inner.acked_epoch.store(req, std::sync::atomic::Ordering::Release);
            self.local_epoch = req;
        }
        req
    }

    pub fn flush_req(&self) -> u64 {
        self.inner.flush_req.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn readable(&self) -> usize {
        let w = self.inner.write.load(std::sync::atomic::Ordering::Acquire);
        let r = self.inner.read.load(std::sync::atomic::Ordering::Acquire);
        w.wrapping_sub(r)
    }

    pub fn writable(&self) -> usize {
        self.inner.buf.len().saturating_sub(self.readable())
    }

    pub fn push(&mut self, samples: &[f32]) -> usize {
        let w = self.inner.write.load(std::sync::atomic::Ordering::Relaxed);
        let r = self.inner.read.load(std::sync::atomic::Ordering::Acquire);
        let avail = self.inner.buf.len().saturating_sub(w.wrapping_sub(r));
        let n = samples.len().min(avail);
        if n == 0 {
            return 0;
        }
        let start = w & self.inner.mask;
        let first = n.min(self.inner.buf.len() - start);
        unsafe {
            for (i, &v) in samples[..first].iter().enumerate() {
                *self.inner.buf[start + i].get() = v;
            }
            for (i, &v) in samples[first..n].iter().enumerate() {
                *self.inner.buf[i].get() = v;
            }
        }
        self.inner.write.store(w.wrapping_add(n), std::sync::atomic::Ordering::Release);
        n
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl RingConsumer {
    #[cfg(test)]
    pub fn readable(&self) -> usize {
        let w = self.inner.write.load(std::sync::atomic::Ordering::Acquire);
        let r = self.inner.read.load(std::sync::atomic::Ordering::Acquire);
        w.wrapping_sub(r)
    }

    /// Reads up to `out.len()` samples lock-free; pads any shortfall with silence.
    pub fn pop_or_zero(&mut self, out: &mut [f32]) -> usize {
        let cap = self.inner.buf.len();
        loop {
            let req = self.inner.flush_req.load(std::sync::atomic::Ordering::Acquire);
            if req == self.seen_flush {
                break;
            }
            let acked = self.inner.acked_epoch.load(std::sync::atomic::Ordering::Acquire);
            if acked >= req {
                let cut = self.inner.cut_write.load(std::sync::atomic::Ordering::Acquire);
                let acked_after = self.inner.acked_epoch.load(std::sync::atomic::Ordering::Acquire);
                if acked_after != acked {
                    continue;
                }
                let r = self.inner.read.load(std::sync::atomic::Ordering::Relaxed);
                if cut.wrapping_sub(r) <= cap {
                    self.inner.read.store(cut, std::sync::atomic::Ordering::Release);
                }
                self.seen_flush = acked;
                break;
            }
            // Producer has not acknowledged `req` yet: every sample committed up to `w_snap`
            // belongs to `< req` unless `acked_epoch` raced across the boundary right before load.
            let w_snap = self.inner.write.load(std::sync::atomic::Ordering::Acquire);
            let acked2 = self.inner.acked_epoch.load(std::sync::atomic::Ordering::Acquire);
            if acked2 != acked {
                continue;
            }
            let r = self.inner.read.load(std::sync::atomic::Ordering::Relaxed);
            if w_snap.wrapping_sub(r) <= cap {
                self.inner.read.store(w_snap, std::sync::atomic::Ordering::Release);
            }
            self.seen_flush = acked2;
            // Hold silence until the producer commits the seek boundary (`acked_epoch >= req`),
            // so we don't advance into partially rewritten pre-cut or post-cut samples.
            out.fill(0.0);
            return 0;
        }
        let r = self.inner.read.load(std::sync::atomic::Ordering::Relaxed);
        let w = self.inner.write.load(std::sync::atomic::Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let n = out.len().min(avail);
        if n > 0 {
            let start = r & self.inner.mask;
            let first = n.min(cap - start);
            unsafe {
                for (i, dst) in out[..first].iter_mut().enumerate() {
                    *dst = *self.inner.buf[start + i].get();
                }
                for (i, dst) in out[first..n].iter_mut().enumerate() {
                    *dst = *self.inner.buf[i].get();
                }
            }
            self.inner.read.store(r.wrapping_add(n), std::sync::atomic::Ordering::Release);
        }
        out[n..].fill(0.0);
        n
    }
}

/// Lock-free handle allowing control threads to discard queued ring samples on seek.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone)]
pub struct FlushHandle {
    inner: std::sync::Arc<RingInner>,
    thread: std::thread::Thread,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl FlushHandle {
    pub fn flush(&self) {
        self.inner.flush_req.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.thread.unpark();
    }
}

/// Deferred audio feeder prepared before hardware `Start()` so zero live mixer samples
/// are consumed if device startup fails.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct PreparedFeeder {
    source: Box<dyn Iterator<Item = f32> + Send>,
    producer: RingProducer,
    target_samples: usize,
    ch: usize,
    /// Streams a stalled pull can be interrupted through (see `BufferedSource`'s drop).
    pull_kick: Option<crate::stream::PullShareds>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PreparedFeeder {
    pub fn start(self) -> anyhow::Result<BufferedSource> {
        let mut producer = self.producer;
        let mut source = self.source;
        let target_samples = self.target_samples;
        let ch = self.ch;
        let pull_kick = self.pull_kick;
        let inner = producer.inner.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_w = stop.clone();
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let join = std::thread::Builder::new()
            .name("audio-feeder".into())
            .spawn(move || {
                let chunk_samples = 512 * ch;
                let mut scratch = Vec::with_capacity(chunk_samples);
                loop {
                    let stop_now = stop_w.load(std::sync::atomic::Ordering::Acquire);
                    let epoch = producer.sync_flush();
                    if stop_now {
                        break;
                    }
                    let readable = producer.readable();
                    if readable < target_samples {
                        let space = target_samples - readable;
                        let mut want = space.min(chunk_samples);
                        want -= want % ch;
                        if want > 0 && producer.writable() >= want {
                            pull_samples(&mut *source, &mut scratch, want);
                            // Drop chunks pulled across an in-place seek boundary.
                            if epoch == producer.flush_req() {
                                producer.push(&scratch[..want]);
                            }
                            continue;
                        }
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(2));
                }
                drop(source);
                let _ = done_tx.send(());
            })?;

        Ok(BufferedSource {
            inner,
            stop,
            join: Some(join),
            done: done_rx,
            pull_kick,
        })
    }
}

/// Producer thread continuously pre-buffering `RingProducer` so real-time audio callbacks
/// only copy memory and never block on decoders or stream mutexes.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct BufferedSource {
    inner: std::sync::Arc<RingInner>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
    /// Signals the feeder's exit, so a teardown can give a slow pull a moment before
    /// interrupting it.
    done: crossbeam_channel::Receiver<()>,
    /// Streams to interrupt when the feeder won't let go because its pull is stalled
    /// on a download block.
    pull_kick: Option<crate::stream::PullShareds>,
}

/// Frames buffered ahead of real-time WASAPI/ASIO hardware callbacks (~125 ms, and at
/// least three hardware periods so decoder spikes cannot underrun DMA).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn ring_target_frames(rate: u32, period_frames: usize) -> usize {
    let rate = rate.max(8_000) as usize;
    (rate / 8).max(period_frames.saturating_mul(3)).max(2048)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn ring_latency_ms(rate: u32, period_frames: usize) -> u32 {
    let target = ring_target_frames(rate, period_frames);
    (target as u64 * 1000 / rate.max(8_000) as u64) as u32
}

#[cfg_attr(not(windows), allow(dead_code))]
impl BufferedSource {
    pub fn prepare(
        source: Box<dyn Iterator<Item = f32> + Send>,
        rate: u32,
        channels: u16,
        period_frames: usize,
        pull_kick: Option<crate::stream::PullShareds>,
    ) -> (PreparedFeeder, RingConsumer) {
        let ch = (channels as usize).max(1);
        let min_frames = ring_target_frames(rate, period_frames);
        let target_samples = min_frames * ch;
        let (producer, consumer) = ring_channel(target_samples.saturating_mul(2));
        (
            PreparedFeeder {
                source,
                producer,
                target_samples,
                ch,
                pull_kick,
            },
            consumer,
        )
    }

    #[cfg(test)]
    pub fn start(
        source: Box<dyn Iterator<Item = f32> + Send>,
        rate: u32,
        channels: u16,
        period_frames: usize,
    ) -> anyhow::Result<(Self, RingConsumer)> {
        let (prepared, consumer) = Self::prepare(source, rate, channels, period_frames, None);
        let target_samples = prepared.target_samples;
        let feeder = prepared.start()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(80);
        while consumer.readable() < target_samples && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok((feeder, consumer))
    }

    pub fn flush_handle(&self) -> Option<FlushHandle> {
        self.join.as_ref().map(|j| FlushHandle {
            inner: self.inner.clone(),
            thread: j.thread().clone(),
        })
    }

    /// Discards queued samples across the ring and wakes the feeder for post-seek audio.
    #[cfg(test)]
    pub fn flush(&self) {
        if let Some(h) = self.flush_handle() {
            h.flush();
        }
    }
}

impl Drop for BufferedSource {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(join) = self.join.take() {
            join.thread().unpark();
            // Parked, the feeder lets go at once. A pull mid-read can be stuck on a
            // download block whose condvar an unpark can't reach: give it a moment,
            // then interrupt the stalled read itself, so an output teardown never
            // waits on the network. The download goes on for the next output.
            if self.done.recv_timeout(std::time::Duration::from_millis(250)).is_err()
                && let Some(kick) = &self.pull_kick
            {
                crate::stream::interrupt_pull_shareds(kick);
                let _ = self.done.recv();
            }
            let _ = join.join();
        }
    }
}

/// Candidate sample rates to fall back to when a DAC refuses the track's native rate.
/// Integer multiples of `want` come first so any unavoidable resampling stays cleanest.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fallback_rates(want: u32) -> Vec<u32> {
    let mut rates = Vec::with_capacity(8);
    let mut push = |r: u32| {
        if r > 0 && !rates.contains(&r) {
            rates.push(r);
        }
    };
    push(want);
    push(want.saturating_mul(2));
    if want.is_multiple_of(2) {
        push(want / 2);
    }
    for r in [48_000, 44_100, 96_000, 88_200, 192_000, 176_400] {
        push(r);
    }
    rates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_bit_pcm_round_trips_every_boundary() {
        for raw in [i16::MIN, -16384, -1, 0, 1, 16384, i16::MAX] {
            let f = raw as f32 / 32768.0;
            let mut bytes = [0u8; 2];
            write_interleaved(&[f], &mut bytes, SampleFormat::I16);
            assert_eq!(i16::from_le_bytes(bytes), raw);
        }
    }

    #[test]
    fn twenty_four_bit_packed_and_container_round_trip_with_clean_low_byte() {
        for raw in [-8_388_608i32, -123_456, -1, 0, 1, 123_456, 8_388_607] {
            let f = raw as f32 / 8_388_608.0;
            let mut packed = [0u8; 3];
            write_interleaved(&[f], &mut packed, SampleFormat::I24);
            let mut sign_ext = [packed[0], packed[1], packed[2], if packed[2] & 0x80 != 0 { 0xff } else { 0x00 }];
            assert_eq!(i32::from_le_bytes(sign_ext), raw);

            let mut container = [0xffu8; 4];
            write_interleaved(&[f], &mut container, SampleFormat::I24In32);
            assert_eq!(container[0], 0, "low 8 bits must be zeroed");
            sign_ext = [container[1], container[2], container[3], if container[3] & 0x80 != 0 { 0xff } else { 0x00 }];
            assert_eq!(i32::from_le_bytes(sign_ext), raw);
        }
    }

    #[test]
    fn clipping_and_non_finite_samples_clamp_cleanly() {
        let mut out = [0u8; 8];
        write_interleaved(&[2.5, -2.5, f32::NAN, f32::INFINITY], &mut out, SampleFormat::I16);
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([out[2], out[3]]), i16::MIN);
        assert_eq!(i16::from_le_bytes([out[4], out[5]]), 0);
        assert_eq!(i16::from_le_bytes([out[6], out[7]]), 0);
    }

    #[test]
    fn planar_asio_deinterleaves_stereo_channels() {
        let interleaved = [0.25f32, -0.5f32, 0.75f32, -0.25f32];
        let mut left = [0u8; 8];
        let mut right = [0u8; 8];
        unsafe {
            write_planar_channel(&interleaved, 0, 2, 2, left.as_mut_ptr(), SampleFormat::F32);
            write_planar_channel(&interleaved, 1, 2, 2, right.as_mut_ptr(), SampleFormat::F32);
        }
        assert_eq!(f32::from_le_bytes(left[0..4].try_into().unwrap()), 0.25);
        assert_eq!(f32::from_le_bytes(left[4..8].try_into().unwrap()), 0.75);
        assert_eq!(f32::from_le_bytes(right[0..4].try_into().unwrap()), -0.5);
        assert_eq!(f32::from_le_bytes(right[4..8].try_into().unwrap()), -0.25);
    }

    #[test]
    fn fallback_rates_put_native_and_integer_multiples_first() {
        let rates = fallback_rates(44_100);
        assert_eq!(&rates[..2], &[44_100, 88_200]);
        let rates_96 = fallback_rates(96_000);
        assert_eq!(&rates_96[..3], &[96_000, 192_000, 48_000]);
    }

    #[test]
    fn sample_ring_wraps_and_pads_underruns_without_losing_samples() {
        let (mut tx, mut rx) = ring_channel(8);
        assert_eq!(tx.capacity(), 8);
        assert_eq!(tx.push(&[1.0, 2.0, 3.0, 4.0, 5.0]), 5);
        let mut out = [99.0; 3];
        assert_eq!(rx.pop_or_zero(&mut out), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);

        // Pushing past end wraps cleanly into freed slots without overwriting unread samples.
        assert_eq!(tx.push(&[6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]), 6);
        let mut rest = [99.0; 10];
        assert_eq!(rx.pop_or_zero(&mut rest), 8);
        assert_eq!(&rest[..8], &[4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]);
        assert_eq!(&rest[8..], &[0.0, 0.0]);
    }

    #[test]
    fn buffered_source_prefills_flushes_and_delivers_contiguous_samples() {
        let seq = (1..=30_000).map(|i| (i % 1000) as f32 * 0.001);
        let (feeder, mut rx) = BufferedSource::start(Box::new(seq), 48_000, 2, 480).unwrap();
        assert!(ring_latency_ms(48_000, 480) >= 100);
        let mut chunk = vec![0.0; 960];
        let mut received = Vec::new();
        for _ in 0..10 {
            let n = rx.pop_or_zero(&mut chunk);
            received.extend_from_slice(&chunk[..n]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(received.len() >= 4800, "received only {}", received.len());
        for (idx, &val) in received.iter().enumerate() {
            let expected = ((idx + 1) % 1000) as f32 * 0.001;
            assert!((val - expected).abs() < 1e-6, "mismatch at {idx}");
        }
        // Flushing discards already buffered samples cleanly on the next read.
        feeder.flush();
        let _ = rx.pop_or_zero(&mut chunk);
        drop(feeder);
    }

    #[test]
    fn flush_boundary_preserves_post_flush_samples_committed_before_consumer_wakes() {
        let (mut tx, mut rx) = ring_channel(32);
        assert_eq!(tx.push(&[1.0; 12]), 12);

        let flush = FlushHandle {
            inner: tx.inner.clone(),
            thread: std::thread::current(),
        };
        flush.flush();

        // Producer observes the flush and commits post-seek samples BEFORE consumer runs.
        assert_eq!(tx.sync_flush(), 1);
        assert_eq!(tx.push(&[2.0, 3.0, 4.0, 5.0]), 4);

        let mut out = [0.0; 6];
        assert_eq!(rx.pop_or_zero(&mut out), 4);
        assert_eq!(out, [2.0, 3.0, 4.0, 5.0, 0.0, 0.0]);

        // Consumer waking BEFORE producer sees the flush discards pre-flush data cleanly,
        // then keeps post-flush samples once producer acknowledges the boundary.
        assert_eq!(tx.push(&[6.0; 8]), 8);
        flush.flush();
        let mut mid = [9.0; 4];
        assert_eq!(rx.pop_or_zero(&mut mid), 0);
        assert_eq!(mid, [0.0; 4]);
        assert_eq!(tx.sync_flush(), 2);
        assert_eq!(tx.push(&[7.0, 8.0]), 2);
        let mut after = [0.0; 4];
        assert_eq!(rx.pop_or_zero(&mut after), 2);
        assert_eq!(after, [7.0, 8.0, 0.0, 0.0]);
    }

    #[test]
    fn precision_bits_match_integer_exactness_through_f32_engine() {
        assert_eq!(SampleFormat::I16.precision_bits(), 16);
        assert_eq!(SampleFormat::I32Lsb18.precision_bits(), 18);
        assert_eq!(SampleFormat::I32Lsb20.precision_bits(), 20);
        for fmt in [SampleFormat::I24, SampleFormat::I24In32, SampleFormat::I32Lsb24, SampleFormat::I32, SampleFormat::F32] {
            assert_eq!(fmt.precision_bits(), 24, "{fmt:?}");
        }
        assert_eq!(SampleFormat::F64.precision_bits(), 53);

        // 16-bit integer PCM through f32 engine maps bit-exactly into 32-bit ASIO integer containers.
        for raw in [-32768i16, -12345, -1, 0, 1, 12345, 32767] {
            let f = raw as f32 / 32768.0;
            let mut bytes = [0xffu8; 4];
            write_interleaved(&[f], &mut bytes, SampleFormat::I32);
            assert_eq!(i32::from_le_bytes(bytes), (raw as i32) << 16);
        }

        // 24-bit integer PCM through f32 engine cannot preserve low bits in 16-bit hardware,
        // so `precision_bits() < 24` must fail a bit-perfect check while 32-bit preserves all 24 bits.
        let fine = 1.0 / 8_388_608.0;
        let mut trunc16 = [0u8; 2];
        write_interleaved(&[fine], &mut trunc16, SampleFormat::I16);
        assert_eq!(i16::from_le_bytes(trunc16), 0);
        let mut keep32 = [0u8; 4];
        write_interleaved(&[fine], &mut keep32, SampleFormat::I32);
        assert_eq!(i32::from_le_bytes(keep32), 1 << 8);
    }
}
