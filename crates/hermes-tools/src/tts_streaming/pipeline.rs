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
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use hermes_core::sync::MutexExt;
use tokio::sync::{Mutex as AsyncMutex, Notify};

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
    /// Called at most once when automatic TTS synthesis is cancelled on
    /// interruption so playback sinks can flush queued audio immediately.
    async fn on_cancel(&self) -> Result<(), ToolError> {
        Ok(())
    }
}

struct CancelCoordinator {
    stop: Arc<AtomicBool>,
    notify: Arc<Notify>,
    sanitizer: Arc<Mutex<IncrementalThinkStripper>>,
    buffer: Arc<Mutex<SentenceBuffer>>,
    stats: Arc<Mutex<PipelineStats>>,
    pcm_sink: Option<Arc<dyn PcmSink>>,
    cancel_flushed: AsyncMutex<bool>,
    active_audio: AtomicUsize,
    audio_idle: Notify,
}

impl CancelCoordinator {
    fn mark_cancelled(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stats.lock_or_recover().aborted = true;
        self.discard_queued();
        self.notify.notify_waiters();
    }

    fn discard_queued(&self) {
        self.sanitizer.lock_or_recover().clear();
        self.buffer.lock_or_recover().clear_pending();
    }

    async fn wait_for_active_audio_exit(&self) {
        loop {
            let idle = self.audio_idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.active_audio.load(Ordering::SeqCst) == 0 {
                return;
            }
            idle.await;
        }
    }

    async fn flush_cancel_once(&self) -> Result<(), ToolError> {
        let Some(sink) = self.pcm_sink.as_ref() else {
            return Ok(());
        };
        let mut flushed = self.cancel_flushed.lock().await;
        if !*flushed {
            *flushed = true;
            sink.on_cancel().await?;
        }
        Ok(())
    }

    async fn coordinate_and_flush(&self) -> Result<(), ToolError> {
        self.wait_for_active_audio_exit().await;
        self.flush_cancel_once().await
    }
}

struct ActiveAudioGuard(Arc<CancelCoordinator>);

impl ActiveAudioGuard {
    fn enter(coord: &Arc<CancelCoordinator>) -> Self {
        coord.active_audio.fetch_add(1, Ordering::SeqCst);
        Self(coord.clone())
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
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let coord = self.coord.clone();
            handle.spawn(async move {
                let _ = coord.coordinate_and_flush().await;
            });
        }
    }

    /// Cancel active and queued TTS and await completion of the once-only
    /// [`PcmSink::on_cancel`] flush after active audio work has stopped.
    pub async fn cancel_and_flush(&self) -> Result<(), ToolError> {
        self.coord.mark_cancelled();
        self.coord.coordinate_and_flush().await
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

    /// Cooperative abort signal. Callers flip this (e.g. on user interrupt)
    /// and the pipeline stops forwarding audio chunks.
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

    async fn race_cancel<F, T>(&self, fut: F) -> Option<T>
    where
        F: Future<Output = T>,
    {
        let notified = self.coord.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.coord.stop.load(Ordering::SeqCst) {
            return None;
        }
        tokio::select! {
            biased;
            _ = &mut notified => None,
            value = fut => Some(value),
        }
    }

    /// Push a single delta through the pipeline. Completed sentences are
    /// forwarded to the configured sinks before this method returns.
    pub async fn feed(&self, delta: TextDelta) -> Result<(), ToolError> {
        if self.coord.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match delta {
            TextDelta::Chunk(s) => {
                let visible = self.coord.sanitizer.lock_or_recover().push(&s);
                if visible.is_empty() {
                    return Ok(());
                }
                let sentences = self.coord.buffer.lock_or_recover().push(&visible);
                for sentence in sentences {
                    self.emit(&sentence).await?;
                }
            }
            TextDelta::End => {
                self.drain_end().await?;
            }
        }
        Ok(())
    }

    /// Attempt to force-flush the buffer if it has grown past the configured
    /// threshold. Mirrors Python's timeout-triggered flush in the queue
    /// reader. Callers can invoke this periodically (e.g. on a 500ms timer)
    /// when deltas are sparse.
    pub async fn poll_force_flush(&self) -> Result<(), ToolError> {
        if self.coord.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let flushed = self.coord.buffer.lock_or_recover().force_flush();
        if let Some(sentence) = flushed {
            self.emit(&sentence).await?;
        }
        Ok(())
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
        if self.coord.stop.load(Ordering::SeqCst) {
            self.coord.stats.lock_or_recover().aborted = true;
            self.coord.discard_queued();
            self.coord.coordinate_and_flush().await?;
            return Ok(());
        }
        let tail = self.coord.sanitizer.lock_or_recover().flush();
        let sentences = {
            let mut buf = self.coord.buffer.lock_or_recover();
            let mut out = buf.push(&tail);
            if let Some(leftover) = buf.finish() {
                out.push(leftover);
            }
            out
        };
        for sentence in sentences {
            self.emit(&sentence).await?;
        }
        Ok(())
    }

    async fn emit(&self, sentence: &str) -> Result<(), ToolError> {
        if self.coord.stop.load(Ordering::SeqCst) {
            self.coord.stats.lock_or_recover().aborted = true;
            self.coord.discard_queued();
            return Ok(());
        }
        self.coord.stats.lock_or_recover().sentences_emitted += 1;
        self.sentence_sink.on_sentence(sentence).await?;
        if let (Some(backend), Some(pcm_sink)) = (
            self.streaming_backend.as_ref(),
            self.coord.pcm_sink.as_ref(),
        ) {
            self.forward_audio(backend.clone(), pcm_sink.clone(), sentence)
                .await?;
        }
        Ok(())
    }

    async fn abort_audio(&self, guard: ActiveAudioGuard) -> Result<(), ToolError> {
        self.coord.stats.lock_or_recover().aborted = true;
        self.coord.discard_queued();
        drop(guard);
        self.coord.flush_cancel_once().await
    }

    async fn forward_audio(
        &self,
        backend: Arc<dyn StreamingTtsBackend>,
        sink: Arc<dyn PcmSink>,
        sentence: &str,
    ) -> Result<(), ToolError> {
        let tts_text = if self.strip_markdown_before_audio {
            strip_markdown_for_tts(sentence)
        } else {
            sentence.to_string()
        };
        if tts_text.is_empty() {
            return Ok(());
        }
        let guard = ActiveAudioGuard::enter(&self.coord);
        let Some(stream_res) = self
            .race_cancel(backend.stream_sentence(&tts_text, &self.stream_config))
            .await
        else {
            return self.abort_audio(guard).await;
        };
        let mut stream: PcmChunkStream = stream_res?;
        while let Some(next) = self.race_cancel(stream.next()).await {
            let Some(chunk) = next else {
                let Some(end_res) = self.race_cancel(sink.on_sentence_end(sentence)).await else {
                    return self.abort_audio(guard).await;
                };
                return end_res;
            };
            let bytes = chunk?;
            let len = bytes.len();
            let Some(chunk_res) = self.race_cancel(sink.on_chunk(sentence, bytes)).await else {
                return self.abort_audio(guard).await;
            };
            chunk_res?;
            let mut stats = self.coord.stats.lock_or_recover();
            stats.pcm_chunks_forwarded += 1;
            stats.pcm_bytes_forwarded += len;
        }
        self.abort_audio(guard).await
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
            notify: Arc::new(Notify::new()),
            sanitizer: Arc::new(Mutex::new(IncrementalThinkStripper::new())),
            buffer: Arc::new(Mutex::new(SentenceBuffer::new(self.buffer_config))),
            stats: Arc::new(Mutex::new(PipelineStats::default())),
            pcm_sink: self.pcm_sink,
            cancel_flushed: AsyncMutex::new(false),
            active_audio: AtomicUsize::new(0),
            audio_idle: Notify::new(),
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
