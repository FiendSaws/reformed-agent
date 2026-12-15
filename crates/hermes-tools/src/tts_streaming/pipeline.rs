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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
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
    /// Called at most once when automatic TTS synthesis is cancelled on
    /// interruption so playback sinks can flush queued audio immediately.
    async fn on_cancel(&self) -> Result<(), ToolError> {
        Ok(())
    }
}

/// Cloneable cancellation handle for interrupting active and queued automatic TTS.
#[derive(Clone)]
pub struct TtsCancelHandle {
    stop: Arc<AtomicBool>,
    notify: Arc<Notify>,
    sanitizer: Arc<Mutex<IncrementalThinkStripper>>,
    buffer: Arc<Mutex<SentenceBuffer>>,
    stats: Arc<Mutex<PipelineStats>>,
}

impl TtsCancelHandle {
    /// Cancel any active audio stream and discard queued TTS sentences immediately.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stats.lock().unwrap().aborted = true;
        self.sanitizer.lock().unwrap().clear();
        self.buffer.lock().unwrap().clear_pending();
        self.notify.notify_waiters();
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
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
        std::mem::take(&mut self.inner.lock().unwrap())
    }
    pub fn snapshot(&self) -> Vec<String> {
        self.inner.lock().unwrap().clone()
    }
}

#[async_trait]
impl SentenceSink for VecSentenceSink {
    async fn on_sentence(&self, sentence: &str) -> Result<(), ToolError> {
        self.inner.lock().unwrap().push(sentence.to_string());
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
    pcm_sink: Option<Arc<dyn PcmSink>>,
    streaming_backend: Option<Arc<dyn StreamingTtsBackend>>,
    stream_config: ElevenLabsStreamConfig,
    sanitizer: Arc<Mutex<IncrementalThinkStripper>>,
    buffer: Arc<Mutex<SentenceBuffer>>,
    stats: Arc<Mutex<PipelineStats>>,
    stop: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    cancel_notified_sink: AtomicBool,
    strip_markdown_before_audio: bool,
}

impl TtsStreamingPipeline {
    pub fn builder() -> TtsStreamingPipelineBuilder {
        TtsStreamingPipelineBuilder::new()
    }

    /// Cooperative abort signal. Callers flip this (e.g. on user interrupt)
    /// and the pipeline stops forwarding audio chunks.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// Return a cloneable handle that cancels both active audio streaming and
    /// queued sentences immediately on user interruption.
    pub fn cancel_handle(&self) -> TtsCancelHandle {
        TtsCancelHandle {
            stop: self.stop.clone(),
            notify: self.cancel_notify.clone(),
            sanitizer: self.sanitizer.clone(),
            buffer: self.buffer.clone(),
            stats: self.stats.clone(),
        }
    }

    /// Cancel active and queued automatic TTS immediately, discarding any
    /// buffered text that has not yet been spoken.
    pub fn cancel(&self) {
        self.cancel_handle().cancel();
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn discard_queued(&self) {
        self.sanitizer.lock().unwrap().clear();
        self.buffer.lock().unwrap().clear_pending();
    }

    async fn notify_pcm_cancel(&self, sink: &Arc<dyn PcmSink>) -> Result<(), ToolError> {
        if !self.cancel_notified_sink.swap(true, Ordering::SeqCst) {
            sink.on_cancel().await?;
        }
        Ok(())
    }

    async fn race_cancel<F, T>(&self, fut: F) -> Option<T>
    where
        F: Future<Output = T>,
    {
        let notified = self.cancel_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.stop.load(Ordering::SeqCst) {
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
        if self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match delta {
            TextDelta::Chunk(s) => {
                let visible = self.sanitizer.lock().unwrap().push(&s);
                if visible.is_empty() {
                    return Ok(());
                }
                let sentences = self.buffer.lock().unwrap().push(&visible);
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
        if self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let flushed = self.buffer.lock().unwrap().force_flush();
        if let Some(sentence) = flushed {
            self.emit(&sentence).await?;
        }
        Ok(())
    }

    /// End-of-stream: drain any pending sanitizer state and remaining
    /// buffered text, then notify sinks.
    pub async fn finish(&self) -> Result<PipelineOutcome, ToolError> {
        self.drain_end().await?;
        let stats = self.stats.lock().unwrap().clone();
        self.sentence_sink.on_finish(&stats).await?;
        Ok(PipelineOutcome { stats })
    }

    async fn drain_end(&self) -> Result<(), ToolError> {
        if self.stop.load(Ordering::SeqCst) {
            self.stats.lock().unwrap().aborted = true;
            self.discard_queued();
            if let Some(sink) = self.pcm_sink.as_ref() {
                self.notify_pcm_cancel(sink).await?;
            }
            return Ok(());
        }
        let tail = self.sanitizer.lock().unwrap().flush();
        let sentences = {
            let mut buf = self.buffer.lock().unwrap();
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
        if self.stop.load(Ordering::SeqCst) {
            self.stats.lock().unwrap().aborted = true;
            self.discard_queued();
            return Ok(());
        }
        self.stats.lock().unwrap().sentences_emitted += 1;
        self.sentence_sink.on_sentence(sentence).await?;
        if let (Some(backend), Some(pcm_sink)) =
            (self.streaming_backend.as_ref(), self.pcm_sink.as_ref())
        {
            self.forward_audio(backend.clone(), pcm_sink.clone(), sentence)
                .await?;
        }
        Ok(())
    }

    async fn abort_audio(&self, sink: &Arc<dyn PcmSink>, sentence: &str) -> Result<(), ToolError> {
        self.stats.lock().unwrap().aborted = true;
        self.discard_queued();
        self.notify_pcm_cancel(sink).await?;
        sink.on_sentence_end(sentence).await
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
        let Some(stream_res) = self
            .race_cancel(backend.stream_sentence(&tts_text, &self.stream_config))
            .await
        else {
            return self.abort_audio(&sink, sentence).await;
        };
        let mut stream: PcmChunkStream = stream_res?;
        while let Some(next) = self.race_cancel(stream.next()).await {
            let Some(chunk) = next else {
                return sink.on_sentence_end(sentence).await;
            };
            let bytes = chunk?;
            let len = bytes.len();
            let Some(chunk_res) = self.race_cancel(sink.on_chunk(sentence, bytes)).await else {
                return self.abort_audio(&sink, sentence).await;
            };
            chunk_res?;
            let mut stats = self.stats.lock().unwrap();
            stats.pcm_chunks_forwarded += 1;
            stats.pcm_bytes_forwarded += len;
        }
        self.abort_audio(&sink, sentence).await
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
        Ok(TtsStreamingPipeline {
            sentence_sink,
            pcm_sink: self.pcm_sink,
            streaming_backend: self.streaming_backend,
            stream_config: self.stream_config,
            sanitizer: Arc::new(Mutex::new(IncrementalThinkStripper::new())),
            buffer: Arc::new(Mutex::new(SentenceBuffer::new(self.buffer_config))),
            stats: Arc::new(Mutex::new(PipelineStats::default())),
            stop: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            cancel_notified_sink: AtomicBool::new(false),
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
