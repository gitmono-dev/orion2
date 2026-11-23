use std::io;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;

/// Minimum UTF-8 byte length of a single emitted output chunk (fits any 4-byte UTF-8 scalar).
pub const MIN_CHUNK_BYTES: usize = 4;

/// Maximum UTF-8 byte length of a single emitted output chunk (`8 KiB`).
pub const DEFAULT_MAX_CHUNK_BYTES: usize = 8 * 1024;

/// Maximum flush delay for buffered partial output (`250ms`).
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum total output bytes emitted per attempt before truncation (`64 MiB`).
pub const DEFAULT_MAX_TOTAL_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;

/// Truncation marker emitted once when an attempt exceeds the output cap while draining to EOF.
pub const OUTPUT_TRUNCATION_NOTICE: &str = "\n[orion-worker] output truncated: attempt exceeded output limit; draining remaining output to EOF\n";

const PIPE_READ_BUF_BYTES: usize = 8 * 1024;
const PIPE_INTERNAL_CHANNEL_CAPACITY: usize = 32;

/// Configuration for [`OutputChunker`] and [`ChunkAccumulator`].
///
/// Hard production bounds enforced by [`OutputChunkerConfig::validated`]:
/// - `4 <= max_chunk_bytes <= 8 KiB`
/// - `0 < flush_interval <= 250ms`
/// - `0 < max_total_bytes <= 64 MiB`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputChunkerConfig {
    pub max_chunk_bytes: usize,
    pub flush_interval: Duration,
    pub max_total_bytes: u64,
}

impl Default for OutputChunkerConfig {
    fn default() -> Self {
        Self {
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_total_bytes: DEFAULT_MAX_TOTAL_OUTPUT_BYTES,
        }
    }
}

impl OutputChunkerConfig {
    pub fn validated(self) -> Result<Self, String> {
        if self.max_chunk_bytes < MIN_CHUNK_BYTES || self.max_chunk_bytes > DEFAULT_MAX_CHUNK_BYTES
        {
            return Err(format!(
                "max_chunk_bytes must be within {}..={}, got {}",
                MIN_CHUNK_BYTES, DEFAULT_MAX_CHUNK_BYTES, self.max_chunk_bytes
            ));
        }
        if self.flush_interval.is_zero() || self.flush_interval > DEFAULT_FLUSH_INTERVAL {
            return Err(format!(
                "flush_interval must be > 0 and <= {:?}, got {:?}",
                DEFAULT_FLUSH_INTERVAL, self.flush_interval
            ));
        }
        if self.max_total_bytes == 0 || self.max_total_bytes > DEFAULT_MAX_TOTAL_OUTPUT_BYTES {
            return Err(format!(
                "max_total_bytes must be within 1..={}, got {}",
                DEFAULT_MAX_TOTAL_OUTPUT_BYTES, self.max_total_bytes
            ));
        }
        Ok(self)
    }
}

/// Summary statistics produced after draining an attempt's output streams to EOF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputChunkerStats {
    pub total_bytes_read: u64,
    pub emitted_bytes: u64,
    pub chunks_emitted: u64,
    pub dropped_chunks: u64,
    pub truncated: bool,
}

/// Incremental UTF-8 chunker enforcing:
/// - non-empty chunks strictly `<= max_chunk_bytes` (`<= 8 KiB`),
/// - flush interval `<= flush_interval` (`<= 250ms`),
/// - total output cap (`64 MiB`) emitting one truncation notice and discarding subsequent bytes
///   while callers continue draining upstream streams to EOF (zero OOM, zero deadlock).
#[derive(Debug)]
pub struct ChunkAccumulator {
    config: OutputChunkerConfig,
    pending: String,
    pending_since: Option<Instant>,
    stats: OutputChunkerStats,
    truncation_notice_sent: bool,
}

impl ChunkAccumulator {
    pub fn new(config: OutputChunkerConfig) -> Result<Self, String> {
        let config = config.validated()?;
        Ok(Self {
            config,
            pending: String::new(),
            pending_since: None,
            stats: OutputChunkerStats::default(),
            truncation_notice_sent: false,
        })
    }

    pub fn stats(&self) -> OutputChunkerStats {
        self.stats
    }

    pub fn flush_interval(&self) -> Duration {
        self.config.flush_interval
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Returns the remaining duration until pending buffered text should be flushed.
    pub fn next_flush_delay(&self) -> Option<Duration> {
        let since = self.pending_since?;
        if self.pending.is_empty() {
            return None;
        }
        let elapsed = since.elapsed();
        Some(self.config.flush_interval.saturating_sub(elapsed))
    }

    /// Pushes UTF-8 text into the accumulator and returns zero or more ready non-empty chunks
    /// (each strictly `<= max_chunk_bytes`). Once `max_total_bytes` is exceeded, emits a single
    /// truncation notice and discards all subsequent input while tracking `total_bytes_read`.
    pub fn push_str(&mut self, text: &str) -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        self.stats.total_bytes_read = self
            .stats
            .total_bytes_read
            .saturating_add(text.len() as u64);

        let mut out = Vec::new();
        if self.stats.truncated {
            return out;
        }

        let remaining_budget = self
            .config
            .max_total_bytes
            .saturating_sub(self.stats.emitted_bytes + self.pending.len() as u64);

        if (text.len() as u64) <= remaining_budget {
            self.append_and_drain_full_chunks(text, &mut out);
            return out;
        }

        // Input overflows `max_total_bytes`: emit up to the remaining budget on a char boundary,
        // flush pending bytes, emit ONE truncation notice, and switch to silent-drain mode.
        let allowed = usize::try_from(remaining_budget).unwrap_or(text.len());
        let cut = floor_char_boundary(text, allowed);
        if cut > 0 {
            self.append_and_drain_full_chunks(&text[..cut], &mut out);
        }
        self.flush_pending_into(&mut out);

        self.stats.truncated = true;
        if !self.truncation_notice_sent {
            self.truncation_notice_sent = true;
            let notice = bounded_notice(self.config.max_chunk_bytes);
            if !notice.is_empty() {
                self.stats.chunks_emitted = self.stats.chunks_emitted.saturating_add(1);
                out.push(notice);
            }
        }
        out
    }

    /// Flushes any pending buffered bytes (e.g. on flush timer tick or EOF).
    pub fn flush(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        self.flush_pending_into(&mut out);
        out
    }

    fn append_and_drain_full_chunks(&mut self, mut slice: &str, out: &mut Vec<String>) {
        while !slice.is_empty() {
            if self.pending.is_empty() {
                self.pending_since = Some(Instant::now());
            }
            let space = self
                .config
                .max_chunk_bytes
                .saturating_sub(self.pending.len());
            if space == 0 {
                self.flush_pending_into(out);
                continue;
            }
            if slice.len() <= space {
                self.pending.push_str(slice);
                if self.pending.len() >= self.config.max_chunk_bytes {
                    self.flush_pending_into(out);
                }
                break;
            }
            let take = floor_char_boundary(slice, space);
            if take == 0 {
                // Single UTF-8 char exceeds remaining `space`: flush pending first, or if pending
                // is empty (max_chunk_bytes < char len), emit the single char alone.
                if !self.pending.is_empty() {
                    self.flush_pending_into(out);
                    continue;
                }
                let next_ch_len = slice
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(slice.len());
                self.pending.push_str(&slice[..next_ch_len]);
                self.flush_pending_into(out);
                slice = &slice[next_ch_len..];
                continue;
            }
            self.pending.push_str(&slice[..take]);
            self.flush_pending_into(out);
            slice = &slice[take..];
        }
    }

    fn flush_pending_into(&mut self, out: &mut Vec<String>) {
        if self.pending.is_empty() {
            self.pending_since = None;
            return;
        }
        let chunk = std::mem::take(&mut self.pending);
        self.pending_since = None;
        self.stats.emitted_bytes = self.stats.emitted_bytes.saturating_add(chunk.len() as u64);
        self.stats.chunks_emitted = self.stats.chunks_emitted.saturating_add(1);
        out.push(chunk);
    }
}

/// Concurrent stdout/stderr pipe reader that emits bounded non-empty UTF-8 lossy chunks
/// (`<= 8 KiB`, flush latency `<= 250ms`, `64 MiB` cap with truncation notice + drain to EOF).
#[derive(Debug, Clone, Copy)]
pub struct OutputChunker {
    config: OutputChunkerConfig,
}

impl OutputChunker {
    pub fn new(config: OutputChunkerConfig) -> Result<Self, String> {
        Ok(Self {
            config: config.validated()?,
        })
    }

    pub fn with_defaults() -> Self {
        Self {
            config: OutputChunkerConfig::default(),
        }
    }

    pub fn config(&self) -> OutputChunkerConfig {
        self.config
    }

    /// Concurrently drains `stdout` and `stderr` to EOF, sending bounded non-empty UTF-8 chunks
    /// into `chunk_tx`. If `chunk_tx` is closed or the output cap is exceeded, both pipes are
    /// STILL drained completely to EOF so child writers never deadlock.
    pub async fn pump_pipes<R1, R2>(
        &self,
        stdout: R1,
        stderr: R2,
        chunk_tx: mpsc::Sender<String>,
    ) -> io::Result<OutputChunkerStats>
    where
        R1: AsyncRead + Unpin + Send + 'static,
        R2: AsyncRead + Unpin + Send + 'static,
    {
        let (raw_tx, mut raw_rx) = mpsc::channel::<RawPipeBytes>(PIPE_INTERNAL_CHANNEL_CAPACITY);
        let raw_tx_err = raw_tx.clone();

        let out_reader = tokio::spawn(async move {
            read_pipe_to_channel(stdout, raw_tx, RawPipeBytes::Stdout).await
        });
        let err_reader = tokio::spawn(async move {
            read_pipe_to_channel(stderr, raw_tx_err, RawPipeBytes::Stderr).await
        });

        let mut acc = ChunkAccumulator::new(self.config).map_err(io::Error::other)?;
        let mut out_carry = Vec::<u8>::with_capacity(4);
        let mut err_carry = Vec::<u8>::with_capacity(4);
        let mut downstream = DownstreamState::Open;
        let mut dropped_chunks: u64 = 0;
        let delivery_wait = self.config.flush_interval;

        loop {
            if let Some(delay) = acc.next_flush_delay() {
                tokio::select! {
                    maybe_bytes = raw_rx.recv() => {
                        match maybe_bytes {
                            Some(RawPipeBytes::Stdout(bytes)) => {
                                let text = decode_utf8_streaming(&mut out_carry, &bytes, false);
                                let chunks = acc.push_str(&text);
                                send_chunks_bounded(&chunk_tx, &mut downstream, &mut dropped_chunks, delivery_wait, chunks).await;
                            }
                            Some(RawPipeBytes::Stderr(bytes)) => {
                                let text = decode_utf8_streaming(&mut err_carry, &bytes, false);
                                let chunks = acc.push_str(&text);
                                send_chunks_bounded(&chunk_tx, &mut downstream, &mut dropped_chunks, delivery_wait, chunks).await;
                            }
                            None => break,
                        }
                    }
                    _ = tokio::time::sleep(delay) => {
                        let chunks = acc.flush();
                        send_chunks_bounded(&chunk_tx, &mut downstream, &mut dropped_chunks, delivery_wait, chunks).await;
                    }
                }
            } else {
                match raw_rx.recv().await {
                    Some(RawPipeBytes::Stdout(bytes)) => {
                        let text = decode_utf8_streaming(&mut out_carry, &bytes, false);
                        let chunks = acc.push_str(&text);
                        send_chunks_bounded(
                            &chunk_tx,
                            &mut downstream,
                            &mut dropped_chunks,
                            delivery_wait,
                            chunks,
                        )
                        .await;
                    }
                    Some(RawPipeBytes::Stderr(bytes)) => {
                        let text = decode_utf8_streaming(&mut err_carry, &bytes, false);
                        let chunks = acc.push_str(&text);
                        send_chunks_bounded(
                            &chunk_tx,
                            &mut downstream,
                            &mut dropped_chunks,
                            delivery_wait,
                            chunks,
                        )
                        .await;
                    }
                    None => break,
                }
            }
        }

        // Flush any incomplete trailing UTF-8 sequences for both pipes and remaining buffered text.
        for carry in [&mut out_carry, &mut err_carry] {
            let tail = decode_utf8_streaming(carry, &[], true);
            if !tail.is_empty() {
                let chunks = acc.push_str(&tail);
                send_chunks_bounded(
                    &chunk_tx,
                    &mut downstream,
                    &mut dropped_chunks,
                    delivery_wait,
                    chunks,
                )
                .await;
            }
        }
        let final_chunks = acc.flush();
        send_chunks_bounded(
            &chunk_tx,
            &mut downstream,
            &mut dropped_chunks,
            delivery_wait,
            final_chunks,
        )
        .await;

        let (out_res, err_res) = tokio::join!(out_reader, err_reader);
        match out_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(join_err) => {
                return Err(io::Error::other(format!(
                    "stdout reader task failed: {join_err}"
                )));
            }
        }
        match err_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(join_err) => {
                return Err(io::Error::other(format!(
                    "stderr reader task failed: {join_err}"
                )));
            }
        }

        let mut stats = acc.stats();
        stats.dropped_chunks = dropped_chunks;
        Ok(stats)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownstreamState {
    Open,
    Stalled,
    Closed,
}

enum RawPipeBytes {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

async fn read_pipe_to_channel<R, F>(
    mut reader: R,
    tx: mpsc::Sender<RawPipeBytes>,
    wrap: F,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    F: Fn(Vec<u8>) -> RawPipeBytes,
{
    let mut buf = vec![0u8; PIPE_READ_BUF_BYTES];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        if tx.send(wrap(buf[..n].to_vec())).await.is_err() {
            // Receiver closed: continue draining pipe to EOF without buffering!
            loop {
                let drained = reader.read(&mut buf).await?;
                if drained == 0 {
                    return Ok(());
                }
            }
        }
    }
}

async fn send_chunks_bounded(
    chunk_tx: &mpsc::Sender<String>,
    downstream: &mut DownstreamState,
    dropped_chunks: &mut u64,
    delivery_wait: Duration,
    chunks: Vec<String>,
) {
    if *downstream == DownstreamState::Closed {
        return;
    }
    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        match chunk_tx.try_send(chunk) {
            Ok(()) => {
                *downstream = DownstreamState::Open;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                *downstream = DownstreamState::Closed;
                return;
            }
            Err(mpsc::error::TrySendError::Full(chunk)) => {
                if *downstream == DownstreamState::Stalled {
                    *dropped_chunks = dropped_chunks.saturating_add(1);
                    continue;
                }
                match tokio::time::timeout(delivery_wait, chunk_tx.send(chunk)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => {
                        *downstream = DownstreamState::Closed;
                        return;
                    }
                    Err(_) => {
                        // Consumer is open but stalled: switch to non-blocking best-effort
                        // delivery so upstream stdout/stderr pipes ALWAYS drain to EOF without
                        // deadlocking the child process or exceeding flush latency.
                        *downstream = DownstreamState::Stalled;
                        *dropped_chunks = dropped_chunks.saturating_add(1);
                    }
                }
            }
        }
    }
}

/// Lossily decodes `input` as UTF-8 while carrying up to 3 trailing incomplete UTF-8 bytes in
/// `carry` across read boundaries; when `eof` is true, flushes any leftover incomplete bytes as
/// replacement characters (`U+FFFD`).
fn decode_utf8_streaming(carry: &mut Vec<u8>, input: &[u8], eof: bool) -> String {
    let mut combined;
    let bytes: &[u8] = if carry.is_empty() {
        input
    } else {
        combined = Vec::with_capacity(carry.len() + input.len());
        combined.extend_from_slice(carry);
        combined.extend_from_slice(input);
        carry.clear();
        &combined
    };

    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    // SAFETY/invariant: `from_utf8` verified `..valid_up_to` is valid UTF-8.
                    if let Ok(prefix) = std::str::from_utf8(&rest[..valid_up_to]) {
                        out.push_str(prefix);
                    }
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        out.push('\u{FFFD}');
                        rest = &rest[valid_up_to + invalid_len..];
                    }
                    None => {
                        // Incomplete multi-byte sequence at the end of the buffer.
                        if eof {
                            out.push('\u{FFFD}');
                        } else {
                            carry.extend_from_slice(&rest[valid_up_to..]);
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn bounded_notice(max_chunk_bytes: usize) -> String {
    if OUTPUT_TRUNCATION_NOTICE.len() <= max_chunk_bytes {
        return OUTPUT_TRUNCATION_NOTICE.to_owned();
    }
    let cut = floor_char_boundary(OUTPUT_TRUNCATION_NOTICE, max_chunk_bytes);
    if cut > 0 {
        OUTPUT_TRUNCATION_NOTICE[..cut].to_owned()
    } else {
        String::new()
    }
}
