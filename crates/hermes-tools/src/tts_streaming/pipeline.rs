//! Streaming TTS pipeline.
//!
//! Glues together:
//!
//! ```text
//!   LLM deltas (strings)
//!       │
//!       ▼
//! IncrementalThinkStripper      (hide <think>...</think>)
//!       │
//!       ▼
//!   SentenceBuffer              (collect, split, dedup)
//!       │  (emits whole sentences)
//!       ▼
//!     SentenceSink              (user-supplied: display, audio, tests)
//! ```
//!
//! The pipeline itself is synchronous with respect to text; audio streaming
//! is delegated to a [`PcmSink`] that callers optionally plug in. A
//! [`VecSentenceSink`] is provided for tests and non-audio contexts.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt, StreamExt};
use hermes_core::sync::MutexExt;
use tokio::sync::Notify;

use hermes_core::ToolError;

use super::elevenlabs_stream::{ElevenLabsStreamConfig, PcmChunkStream, StreamingTtsBackend};
use super::sanitizer::{strip_markdown_for_tts, IncrementalThinkStripper};
use super::sentence_buffer::{SentenceBuffer, SentenceBufferConfig};

// ---------------------------------------------------------------------------
// Delta / sink types
// ---------------------------------------------------------------------------

/// A single piece of incoming text from the LLM. The sentinel `End` signals
/// end-of-stream (equivalent to Python's `None` queue sentinel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextDelta {
    Chunk(String),
    End,
}

impl TextDelta {
    pub fn chunk(s: impl Into<String>) -> Self {
        Self::Chunk(s.into())
    }
}

/// Consumer invoked once per completed sentence.
///
/// Implementors typically do at least two things:
///   1. Render the sentence for the user (print, display callback, ...).
///   2. Optionally trigger TTS synthesis (non-streaming file output, or the
///      streaming PCM path via [`PcmSink`]).
#[async_trait]
pub trait SentenceSink: Send + Sync {
    async fn on_sentence(&self, sentence: &str) -> Result<(), ToolError>;
    /// Called exactly once when the pipeline finishes (success or abort).
    async fn on_finish(&self, _stats: &PipelineStats) -> Result<(), ToolError> {
        Ok(())
    }
}

/// Consumer invoked with PCM chunks produced by the ElevenLabs streaming
/// endpoint. Kept separate from `SentenceSink` so tests can verify text
/// behaviour without plumbing an audio backend.
#[async_trait]
pub trait PcmSink: Send + Sync {
    async fn on_chunk(&self, sentence: &str, chunk: Bytes) -> Result<(), ToolError>;
    async fn on_sentence_end(&self, _sentence: &str) -> Result<(), ToolError> {
        Ok(())
    }
    /// Called once per hard interruption after active audio callbacks exit.
    /// The pipeline shares the result with all waiters for that interruption.
    async fn on_cancel(&self) -> Result<(), ToolError> {
        Ok(())
    }
}

struct CancelCoordinator {
    stop: Arc<AtomicBool>,
    pending: Mutex<Pending>,
    stats: Mutex<PipelineStats>,
    pcm_sink: Option<Arc<dyn PcmSink>>,
}

// Keep the stop check, both stages of buffering and cancellation under one lock.
struct Pending {
    sanitizer: IncrementalThinkStripper,
    buffer: SentenceBuffer,
    playback: Arc<Playback>,
    cancellations: u64,
}

impl Pending {
    fn discard(&mut self) {
        self.cancellations = self.cancellations.wrapping_add(1);
        self.sanitizer.clear();
        self.buffer.clear_pending();
    }
}

// Old feeds retain their own cancellation even if the caller clears stop_handle.
#[derive(Default)]
struct Playback {
    notify: Notify,
    flush: OnceLock<Shared<BoxFuture<'static, Result<(), ToolError>>>>,
    active_audio: AtomicUsize,
    audio_idle: Notify,
}

impl CancelCoordinator {
    fn mark_cancelled(&self) -> Arc<Playback> {
        let mut pending = self.pending.lock_or_recover();
        self.stats.lock_or_recover().aborted = true;
        pending.discard();
        let playback = pending.playback.clone();
        let first = playback.flush.get().is_none();
        if first {
            let sink = self.pcm_sink.clone();
            playback.flush.get_or_init(|| {
                async move {
                    if let Some(sink) = sink {
                        sink.on_cancel().await?;
                    }
                    Ok(())
                }
                .boxed()
                .shared()
            });
        }
        // Publish the hard interruption before the legacy cooperative stop.
        self.stop.store(true, Ordering::SeqCst);
        drop(pending);
        if first {
            playback.notify.notify_waiters();
            if self.pcm_sink.is_some() {
                TtsCancelHandle::schedule_flush(playback.clone());
            }
        }
        playback
    }
}

impl Playback {
    async fn coordinate_and_flush(&self) -> Result<(), ToolError> {
        let Some(flush) = self.flush.get() else {
            return Ok(());
        };
        loop {
            let idle = self.audio_idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.active_audio.load(Ordering::SeqCst) == 0 {
                // Keep an unpolled handle so a dropped waiter cannot abandon the
                // callback, and all callers receive the same success or error.
                return flush.clone().await;
            }
            idle.await;
        }
    }

    async fn race_cancel<T>(&self, fut: impl Future<Output = T>) -> Option<T> {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.flush.get().is_some() {
            return None;
        }
        tokio::select! {
            biased;
            _ = &mut notified => None,
            value = fut => Some(value),
        }
    }
}

struct ActiveAudioGuard(Arc<Playback>);

impl ActiveAudioGuard {
    fn enter(playback: &Arc<Playback>) -> Self {
        playback.active_audio.fetch_add(1, Ordering::SeqCst);
        Self(playback.clone())
    }
}

impl Drop for ActiveAudioGuard {
    fn drop(&mut self) {
        if self.0.active_audio.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.audio_idle.notify_waiters();
        }
    }
}

/// Cloneable cancellation handle for interrupting active and queued automatic TTS.
#[derive(Clone)]
pub struct TtsCancelHandle {
    coord: Arc<CancelCoordinator>,
}

impl TtsCancelHandle {
    /// Cancel any active audio stream, discard queued TTS sentences immediately,
    /// and schedule playback-sink cancellation once active work exits.
    pub fn cancel(&self) {
        self.coord.mark_cancelled();
    }

    fn schedule_flush(playback: Arc<Playback>) {
        fn report<T>(result: Result<T, impl std::fmt::Display>, context: &str) {
            if let Err(err) = result {
                tracing::warn!(%err, "{context}");
            }
        }

        let flush = async move {
            report(
                playback.coordinate_and_flush().await,
                "could not flush cancelled TTS",
            );
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(flush);
        } else {
            // A UI thread can interrupt an idle pipeline without a Tokio context.
            let thread = std::thread::Builder::new().spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                report(
                    runtime.map(|rt| rt.block_on(flush)),
                    "could not start TTS flush runtime",
                );
            });
            report(thread, "could not schedule TTS flush");
        }
    }

    /// Cancel active and queued TTS and await the shared result of
    /// [`PcmSink::on_cancel`] after all active audio work has stopped.
    pub async fn cancel_and_flush(&self) -> Result<(), ToolError> {
        self.coord.mark_cancelled().coordinate_and_flush().await
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.coord.stop.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

/// Per-run counters surfaced on completion.
#[derive(Debug, Default, Clone)]
pub struct PipelineStats {
    pub sentences_emitted: usize,
    pub sentences_deduped_or_dropped: usize,
    pub pcm_chunks_forwarded: usize,
    pub pcm_bytes_forwarded: usize,
    pub aborted: bool,
}

#[derive(Debug, Clone)]
pub struct PipelineOutcome {
    pub stats: PipelineStats,
}

// ---------------------------------------------------------------------------
// Helper: sentence sink that records into a Vec (test + diagnostic use)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct VecSentenceSink {
    inner: Mutex<Vec<String>>,
}

impl VecSentenceSink {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock_or_recover())
    }
    pub fn snapshot(&self) -> Vec<String> {
        self.inner.lock_or_recover().clone()
    }
}

#[async_trait]
impl SentenceSink for VecSentenceSink {
    async fn on_sentence(&self, sentence: &str) -> Result<(), ToolError> {
        self.inner.lock_or_recover().push(sentence.to_string());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------

/// Build-and-run harness for a single TTS streaming session.
///
/// Use [`TtsStreamingPipeline::builder`] to configure sinks, then call
/// [`feed`](Self::feed) with each [`TextDelta`] and finally wait for
/// [`finish`](Self::finish).
pub struct TtsStreamingPipeline {
    sentence_sink: Arc<dyn SentenceSink>,
    streaming_backend: Option<Arc<dyn StreamingTtsBackend>>,
    stream_config: ElevenLabsStreamConfig,
    coord: Arc<CancelCoordinator>,
    strip_markdown_before_audio: bool,
}

impl TtsStreamingPipeline {
    pub fn builder() -> TtsStreamingPipelineBuilder {
        TtsStreamingPipelineBuilder::new()
    }

    /// Cooperative stop. An open stream still sends its sentence-end callback.
    /// Clearing the flag resumes input after the previous cancellation has flushed.
    /// Use [`Self::cancel`] to interrupt a pending callback or discard queued audio.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        self.coord.stop.clone()
    }

    /// Return a cloneable handle that cancels both active audio streaming and
    /// queued sentences immediately on user interruption.
    pub fn cancel_handle(&self) -> TtsCancelHandle {
        TtsCancelHandle {
            coord: self.coord.clone(),
        }
    }

    /// Cancel active and queued automatic TTS immediately, discarding any
    /// buffered text that has not yet been spoken.
    pub fn cancel(&self) {
        self.cancel_handle().cancel();
    }

    /// Cancel active and queued TTS and await completion of the once-only
    /// [`PcmSink::on_cancel`] flush after active audio work has stopped.
    pub async fn cancel_and_flush(&self) -> Result<(), ToolError> {
        self.cancel_handle().cancel_and_flush().await
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.coord.stop.load(Ordering::SeqCst)
    }

    /// Push a single delta through the pipeline. Completed sentences are
    /// forwarded to the configured sinks before this method returns.
    pub async fn feed(&self, delta: TextDelta) -> Result<(), ToolError> {
        match delta {
            TextDelta::Chunk(s) => {
                self.process(|pending| {
                    let visible = pending.sanitizer.push(&s);
                    pending.buffer.push_candidates(&visible)
                })
                .await
            }
            TextDelta::End => self.drain_end().await,
        }
    }

    /// Emit pending text when it reaches the configured length threshold.
    pub async fn poll_force_flush(&self) -> Result<(), ToolError> {
        self.process(|pending| pending.buffer.force_candidate().into_iter().collect())
            .await
    }

    async fn process(
        &self,
        collect: impl FnOnce(&mut Pending) -> Vec<String>,
    ) -> Result<(), ToolError> {
        let (playback, sentences) = 'ready: {
            let (previous, cancellations) = {
                let mut pending = self.coord.pending.lock_or_recover();
                if self.is_cancelled() {
                    break 'ready (pending.playback.clone(), Vec::new());
                }
                if pending.playback.flush.get().is_none() {
                    break 'ready (pending.playback.clone(), collect(&mut pending));
                }
                (pending.playback.clone(), pending.cancellations)
            };
            // A resumed feed must not be flushed by the preceding interruption.
            let result = previous.coordinate_and_flush().await;
            let mut pending = self.coord.pending.lock_or_recover();
            // A second cancel also discards input waiting outside the buffer,
            // even when the caller has already cleared the stop flag again.
            if pending.cancellations != cancellations || self.is_cancelled() {
                return result;
            }
            if Arc::ptr_eq(&previous, &pending.playback) {
                pending.playback = Arc::default();
            }
            result?;
            (pending.playback.clone(), collect(&mut pending))
        };
        let mut result = Ok(());
        for sentence in sentences {
            {
                let mut pending = self.coord.pending.lock_or_recover();
                if playback.flush.get().is_some() || self.is_cancelled() {
                    self.coord.stats.lock_or_recover().aborted = true;
                    break;
                }
                if !pending.buffer.admit(&sentence) {
                    continue;
                }
            }
            result = self.emit(&playback, &sentence).await;
            if result.is_err() {
                break;
            }
        }
        // A callback may have cancelled and returned in the same poll. The
        // audio guard must be gone before we wait for the shared flush.
        result.and(playback.coordinate_and_flush().await)
    }

    /// End-of-stream: drain any pending sanitizer state and remaining
    /// buffered text, then notify sinks.
    pub async fn finish(&self) -> Result<PipelineOutcome, ToolError> {
        self.drain_end().await?;
        let stats = self.coord.stats.lock_or_recover().clone();
        self.sentence_sink.on_finish(&stats).await?;
        Ok(PipelineOutcome { stats })
    }

    async fn drain_end(&self) -> Result<(), ToolError> {
        if self.is_cancelled() {
            let playback = self.coord.pending.lock_or_recover().playback.clone();
            self.coord.stats.lock_or_recover().aborted = true;
            return playback.coordinate_and_flush().await;
        }
        self.process(|pending| {
            let tail = pending.sanitizer.flush();
            let mut sentences = pending.buffer.push_candidates(&tail);
            sentences.extend(pending.buffer.take_tail());
            sentences
        })
        .await
    }

    async fn emit(&self, playback: &Arc<Playback>, sentence: &str) -> Result<(), ToolError> {
        self.coord.stats.lock_or_recover().sentences_emitted += 1;
        self.sentence_sink.on_sentence(sentence).await?;
        if let (Some(backend), Some(pcm_sink)) = (
            self.streaming_backend.as_ref(),
            self.coord.pcm_sink.as_ref(),
        ) {
            let _guard = ActiveAudioGuard::enter(playback);
            return playback
                .race_cancel(self.forward_audio(
                    backend.clone(),
                    pcm_sink.clone(),
                    sentence,
                    playback,
                ))
                .await
                .unwrap_or(Ok(()));
        }
        Ok(())
    }

    async fn forward_audio(
        &self,
        backend: Arc<dyn StreamingTtsBackend>,
        sink: Arc<dyn PcmSink>,
        sentence: &str,
        playback: &Playback,
    ) -> Result<(), ToolError> {
        let tts_text = if self.strip_markdown_before_audio {
            strip_markdown_for_tts(sentence)
        } else {
            sentence.to_string()
        };
        if tts_text.is_empty() {
            return Ok(());
        }
        let mut stream: PcmChunkStream = backend
            .stream_sentence(&tts_text, &self.stream_config)
            .await?;
        while !self.is_cancelled() {
            let Some(chunk) = stream.next().await else {
                break;
            };
            if self.is_cancelled() || playback.flush.get().is_some() {
                break;
            }
            let bytes = chunk?;
            let len = bytes.len();
            sink.on_chunk(sentence, bytes).await?;
            let mut stats = self.coord.stats.lock_or_recover();
            stats.pcm_chunks_forwarded += 1;
            stats.pcm_bytes_forwarded += len;
        }
        if self.is_cancelled() {
            self.coord.stats.lock_or_recover().aborted = true;
        }
        if playback.flush.get().is_none() {
            sink.on_sentence_end(sentence).await?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

pub struct TtsStreamingPipelineBuilder {
    sentence_sink: Option<Arc<dyn SentenceSink>>,
    pcm_sink: Option<Arc<dyn PcmSink>>,
    streaming_backend: Option<Arc<dyn StreamingTtsBackend>>,
    stream_config: ElevenLabsStreamConfig,
    buffer_config: SentenceBufferConfig,
    strip_markdown_before_audio: bool,
}

impl TtsStreamingPipelineBuilder {
    pub fn new() -> Self {
        Self {
            sentence_sink: None,
            pcm_sink: None,
            streaming_backend: None,
            stream_config: ElevenLabsStreamConfig::default(),
            buffer_config: SentenceBufferConfig::default(),
            strip_markdown_before_audio: true,
        }
    }

    pub fn with_sentence_sink(mut self, sink: Arc<dyn SentenceSink>) -> Self {
        self.sentence_sink = Some(sink);
        self
    }

    pub fn with_pcm_sink(mut self, sink: Arc<dyn PcmSink>) -> Self {
        self.pcm_sink = Some(sink);
        self
    }

    pub fn with_streaming_backend(mut self, backend: Arc<dyn StreamingTtsBackend>) -> Self {
        self.streaming_backend = Some(backend);
        self
    }

    pub fn with_stream_config(mut self, cfg: ElevenLabsStreamConfig) -> Self {
        self.stream_config = cfg;
        self
    }

    pub fn with_buffer_config(mut self, cfg: SentenceBufferConfig) -> Self {
        self.buffer_config = cfg;
        self
    }

    pub fn strip_markdown_before_audio(mut self, yes: bool) -> Self {
        self.strip_markdown_before_audio = yes;
        self
    }

    pub fn build(self) -> Result<TtsStreamingPipeline, ToolError> {
        let sentence_sink = self.sentence_sink.ok_or_else(|| {
            ToolError::InvalidParams("TtsStreamingPipeline requires a sentence sink".into())
        })?;
        let coord = Arc::new(CancelCoordinator {
            stop: Arc::new(AtomicBool::new(false)),
            pending: Mutex::new(Pending {
                sanitizer: IncrementalThinkStripper::new(),
                buffer: SentenceBuffer::new(self.buffer_config),
                playback: Arc::default(),
                cancellations: 0,
            }),
            stats: Mutex::new(PipelineStats::default()),
            pcm_sink: self.pcm_sink,
        });
        Ok(TtsStreamingPipeline {
            sentence_sink,
            streaming_backend: self.streaming_backend,
            stream_config: self.stream_config,
            coord,
            strip_markdown_before_audio: self.strip_markdown_before_audio,
        })
    }
}

impl Default for TtsStreamingPipelineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pipeline_cancel_tests.rs"]
mod cancel_tests;
