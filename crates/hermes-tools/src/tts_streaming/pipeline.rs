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
    /// Called when active automatic TTS synthesis is cancelled on interruption
    /// so playback sinks can flush queued audio immediately.
    async fn on_cancel(&self) -> Result<(), ToolError> {
        Ok(())
    }
}

/// Cloneable cancellation handle for interrupting active and queued automatic TTS.
#[derive(Clone)]
pub struct TtsCancelHandle {
    stop: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl TtsCancelHandle {
    /// Cancel any active audio stream and discard queued TTS sentences.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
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
    sanitizer: Mutex<IncrementalThinkStripper>,
    buffer: Mutex<SentenceBuffer>,
    stats: Mutex<PipelineStats>,
    stop: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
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
        }
    }

    /// Cancel active and queued automatic TTS immediately, discarding any
    /// buffered text that has not yet been spoken.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stats.lock().unwrap().aborted = true;
        self.discard_queued();
        self.cancel_notify.notify_waiters();
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn discard_queued(&self) {
        let _ = self.sanitizer.lock().unwrap().flush();
        let _ = self.buffer.lock().unwrap().finish();
    }

    /// Push a single delta through the pipeline. Completed sentences are
    /// forwarded to the configured sinks before this method returns.
    pub async fn feed(&self, delta: TextDelta) -> Result<(), ToolError> {
        if self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match delta {
            TextDelta::Chunk(s) => {
                // (1) Strip <think> blocks across delta boundaries.
                let visible = {
                    let mut guard = self.sanitizer.lock().unwrap();
                    guard.push(&s)
                };
                if visible.is_empty() {
                    return Ok(());
                }
                // (2) Feed into the sentence buffer and emit completed ones.
                let sentences = {
                    let mut buf = self.buffer.lock().unwrap();
                    buf.push(&visible)
                };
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
        let flushed = {
            let mut buf = self.buffer.lock().unwrap();
            buf.force_flush()
        };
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
            return Ok(());
        }
        // Flush sanitizer remainder (dropped per Python semantics if inside
        // an unclosed `<think>` block).
        let tail = {
            let mut guard = self.sanitizer.lock().unwrap();
            guard.flush()
        };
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
        sink.on_cancel().await?;
        sink.on_sentence_end(sentence).await
    }

    async fn forward_audio(
        &self,
        backend: Arc<dyn StreamingTtsBackend>,
        sink: Arc<dyn PcmSink>,
        sentence: &str,
    ) -> Result<(), ToolError> {
        // Apply the same markdown strip Python did before calling the TTS
        // API, so fences and URLs don't end up in the synthesised audio.
        let tts_text = if self.strip_markdown_before_audio {
            strip_markdown_for_tts(sentence)
        } else {
            sentence.to_string()
        };
        if tts_text.is_empty() {
            return Ok(());
        }
        let open_notified = self.cancel_notify.notified();
        tokio::pin!(open_notified);
        open_notified.as_mut().enable();
        if self.stop.load(Ordering::SeqCst) {
            return self.abort_audio(&sink, sentence).await;
        }
        let mut stream: PcmChunkStream = tokio::select! {
            biased;
            _ = &mut open_notified => return self.abort_audio(&sink, sentence).await,
            res = backend.stream_sentence(&tts_text, &self.stream_config) => res?,
        };
        loop {
            let chunk_notified = self.cancel_notify.notified();
            tokio::pin!(chunk_notified);
            chunk_notified.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                return self.abort_audio(&sink, sentence).await;
            }
            let next = tokio::select! {
                biased;
                _ = &mut chunk_notified => return self.abort_audio(&sink, sentence).await,
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = next else {
                break;
            };
            let bytes = chunk?;
            let len = bytes.len();
            sink.on_chunk(sentence, bytes).await?;
            let mut stats = self.stats.lock().unwrap();
            stats.pcm_chunks_forwarded += 1;
            stats.pcm_bytes_forwarded += len;
        }
        sink.on_sentence_end(sentence).await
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
            sanitizer: Mutex::new(IncrementalThinkStripper::new()),
            buffer: Mutex::new(SentenceBuffer::new(self.buffer_config)),
            stats: Mutex::new(PipelineStats::default()),
            stop: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            strip_markdown_before_audio: self.strip_markdown_before_audio,
        })
    }
}

impl Default for TtsStreamingPipelineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts_streaming::elevenlabs_stream::tests::FakeStreamingBackend;

    fn feed_text(p: &TtsStreamingPipeline, chunks: &[&str]) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            for c in chunks {
                p.feed(TextDelta::chunk(*c)).await.unwrap();
            }
            p.feed(TextDelta::End).await.unwrap();
            p.finish().await.unwrap();
        });
    }

    #[test]
    fn end_to_end_text_only() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();
        feed_text(
            &pipeline,
            &[
                "This is a fairly long opening sentence. ",
                "Now here comes the second cool sentence. ",
            ],
        );
        let got = sink.snapshot();
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("opening sentence"));
        assert!(got[1].contains("second cool"));
    }

    #[test]
    fn think_block_is_stripped_end_to_end() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();
        feed_text(
            &pipeline,
            &[
                "Hello there friend. ",
                "<think>this is hidden from the user</think> ",
                "Here is another spoken aloud sentence. ",
            ],
        );
        let got = sink.snapshot();
        let joined = got.join(" | ");
        assert!(
            !joined.contains("hidden"),
            "think content leaked: {joined:?}"
        );
        assert!(joined.contains("Hello there friend"));
        assert!(joined.contains("another spoken aloud"));
    }

    #[test]
    fn split_think_block_across_deltas() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();
        feed_text(
            &pipeline,
            &[
                "first half sentence is long enough. ",
                "before <thi",
                "nk>hidden stuff</thi",
                "nk> after text that is sufficiently long. ",
            ],
        );
        let got = sink.snapshot();
        let joined = got.join(" | ");
        assert!(!joined.contains("hidden stuff"));
        assert!(joined.contains("before  after text"));
    }

    #[test]
    fn dedup_runs_across_the_whole_pipeline() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();
        feed_text(
            &pipeline,
            &[
                "Repeated line that is rather long. ",
                "Repeated line that is rather long. ",
                "A different fairly long sentence lives here. ",
            ],
        );
        let got = sink.snapshot();
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("Repeated line"));
        assert!(got[1].contains("different fairly long"));
    }

    #[test]
    fn finish_flushes_trailing_text_without_boundary() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();
        feed_text(&pipeline, &["A trailing sentence with no period at end"]);
        let got = sink.snapshot();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], "A trailing sentence with no period at end");
    }

    // ---------- PCM sink integration -----------------------------------

    #[derive(Default)]
    struct RecordingPcmSink {
        chunks: Mutex<Vec<(String, Bytes)>>,
        sentence_ends: Mutex<Vec<String>>,
        stop_after_chunk: std::sync::OnceLock<Arc<AtomicBool>>,
    }

    #[async_trait]
    impl PcmSink for RecordingPcmSink {
        async fn on_chunk(&self, sentence: &str, chunk: Bytes) -> Result<(), ToolError> {
            self.chunks
                .lock()
                .unwrap()
                .push((sentence.to_string(), chunk));
            if let Some(stop) = self.stop_after_chunk.get() {
                stop.store(true, Ordering::SeqCst);
            }
            Ok(())
        }
        async fn on_sentence_end(&self, sentence: &str) -> Result<(), ToolError> {
            self.sentence_ends
                .lock()
                .unwrap()
                .push(sentence.to_string());
            Ok(())
        }
    }

    #[tokio::test]
    async fn pcm_sink_receives_chunks_per_sentence() {
        let sink = Arc::new(VecSentenceSink::new());
        let pcm = Arc::new(RecordingPcmSink::default());
        let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![
            vec![
                Bytes::from_static(&[1u8; 8]),
                Bytes::from_static(&[2u8; 16]),
            ],
            vec![Bytes::from_static(&[3u8; 4])],
        ]));
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .with_pcm_sink(pcm.clone() as Arc<dyn PcmSink>)
            .with_streaming_backend(backend.clone() as Arc<dyn StreamingTtsBackend>)
            .build()
            .unwrap();

        pipeline
            .feed(TextDelta::chunk(
                "First long enough sentence for the pipeline. ",
            ))
            .await
            .unwrap();
        pipeline
            .feed(TextDelta::chunk("Second reasonably long sentence here. "))
            .await
            .unwrap();
        pipeline.feed(TextDelta::End).await.unwrap();
        let outcome = pipeline.finish().await.unwrap();

        assert_eq!(outcome.stats.sentences_emitted, 2);
        let chunks = pcm.chunks.lock().unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].1.len(), 8);
        assert_eq!(chunks[1].1.len(), 16);
        assert_eq!(chunks[2].1.len(), 4);
        let ends = pcm.sentence_ends.lock().unwrap();
        assert_eq!(ends.len(), 2);
    }

    #[tokio::test]
    async fn stop_before_feed_discards_text_and_audio() {
        let sink = Arc::new(VecSentenceSink::new());
        let pcm = Arc::new(RecordingPcmSink::default());
        let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
            Bytes::from_static(&[0u8; 4]),
            Bytes::from_static(&[0u8; 4]),
        ]]));
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone())
            .with_pcm_sink(pcm.clone())
            .with_streaming_backend(backend.clone())
            .build()
            .unwrap();
        let stop = pipeline.stop_handle();
        stop.store(true, Ordering::SeqCst);

        pipeline
            .feed(TextDelta::chunk("Discard this unfinished fragment "))
            .await
            .unwrap();
        pipeline.poll_force_flush().await.unwrap();
        assert!(sink.snapshot().is_empty());
        assert!(pcm.chunks.lock().unwrap().is_empty());

        stop.store(false, Ordering::SeqCst);
        let fresh = "Fresh text after the interruption";
        pipeline.feed(TextDelta::chunk(fresh)).await.unwrap();
        assert_eq!(pipeline.finish().await.unwrap().stats.sentences_emitted, 1);
        assert_eq!(sink.snapshot(), [fresh]);
        assert_eq!(*backend.seen_texts.lock().unwrap(), [fresh]);
    }

    #[tokio::test]
    async fn stopping_mid_sentence_keeps_text_and_counts_only_forwarded_audio() {
        let sink = Arc::new(VecSentenceSink::new());
        let pcm = Arc::new(RecordingPcmSink::default());
        let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
            Bytes::from_static(b"first"),
            Bytes::from_static(b"second"),
        ]]));
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone())
            .with_pcm_sink(pcm.clone())
            .with_streaming_backend(backend)
            .build()
            .unwrap();
        pcm.stop_after_chunk.set(pipeline.stop_handle()).unwrap();

        let text = "Keep this sentence in the transcript";
        pipeline.feed(TextDelta::chunk(text)).await.unwrap();
        let outcome = pipeline.finish().await.unwrap();

        assert_eq!(sink.take(), [text]);
        assert!(sink.snapshot().is_empty());
        assert_eq!(
            *pcm.chunks.lock().unwrap(),
            [(text.to_string(), Bytes::from_static(b"first"))]
        );
        assert_eq!(*pcm.sentence_ends.lock().unwrap(), [text]);
        assert_eq!(outcome.stats.sentences_emitted, 1);
        assert_eq!(outcome.stats.pcm_chunks_forwarded, 1);
        assert_eq!(outcome.stats.pcm_bytes_forwarded, 5);
        assert!(outcome.stats.aborted);
    }

    #[tokio::test]
    async fn audio_markdown_stripping_respects_the_builder_setting() {
        let text = "Read **this** aloud";
        for (strip_markdown, expected) in [(true, "Read this aloud"), (false, text)] {
            let sink = Arc::new(VecSentenceSink::new());
            let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![Vec::new()]));
            let pipeline = TtsStreamingPipeline::builder()
                .with_sentence_sink(sink.clone())
                .with_pcm_sink(Arc::new(RecordingPcmSink::default()))
                .with_streaming_backend(backend.clone())
                .strip_markdown_before_audio(strip_markdown)
                .build()
                .unwrap();
            pipeline.feed(TextDelta::chunk(text)).await.unwrap();
            pipeline.finish().await.unwrap();

            assert_eq!(sink.snapshot(), [text]);
            assert_eq!(*backend.seen_texts.lock().unwrap(), [expected]);
        }
    }

    #[test]
    fn building_the_pipeline_requires_a_sentence_sink() {
        assert!(matches!(
            TtsStreamingPipelineBuilder::default().build(),
            Err(ToolError::InvalidParams(message))
                if message == "TtsStreamingPipeline requires a sentence sink"
        ));
    }

    #[tokio::test]
    async fn force_flush_emits_stalled_buffer() {
        let sink = Arc::new(VecSentenceSink::new());
        let cfg = SentenceBufferConfig {
            min_sentence_len: 20,
            long_flush_len: 10,
            dedup_window: 16,
        };
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .with_buffer_config(cfg)
            .build()
            .unwrap();
        pipeline
            .feed(TextDelta::chunk("a trickle of text without any boundary"))
            .await
            .unwrap();
        pipeline.poll_force_flush().await.unwrap();
        pipeline.finish().await.unwrap();
        let got = sink.snapshot();
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("trickle of text"));
    }

    #[tokio::test]
    async fn covers_default_pcm_sink_empty_tts_abort_and_stream_config() {
        struct MinimalPcmSink;
        #[async_trait]
        impl PcmSink for MinimalPcmSink {
            async fn on_chunk(&self, _sentence: &str, _chunk: Bytes) -> Result<(), ToolError> {
                Ok(())
            }
        }

        let sink = Arc::new(VecSentenceSink::new());
        let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
            Bytes::from_static(b"ok"),
        ]]));
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .with_pcm_sink(Arc::new(MinimalPcmSink))
            .with_streaming_backend(backend.clone())
            .with_stream_config(ElevenLabsStreamConfig::default())
            .build()
            .unwrap();

        // poll_force_flush with short buffer -> None branch (line 207).
        pipeline.poll_force_flush().await.unwrap();
        // Normal sentence triggers MinimalPcmSink::on_sentence_end default impl (lines 74, 76).
        pipeline
            .feed(TextDelta::chunk("This is a complete sentence for audio. "))
            .await
            .unwrap();
        // Empty after markdown strip skips TTS backend (line 277).
        pipeline
            .forward_audio(backend, Arc::new(MinimalPcmSink), "---")
            .await
            .unwrap();
        // Buffer leftover, set stop, then finish() -> emit sees stop=true (lines 249-250).
        pipeline
            .feed(TextDelta::chunk("trailing text before abort"))
            .await
            .unwrap();
        pipeline.stop_handle().store(true, Ordering::SeqCst);
        let outcome = pipeline.finish().await.unwrap();
        assert!(outcome.stats.aborted);
    }

    #[tokio::test]
    async fn finish_emits_trailing_sanitised_text_without_delimiter() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();

        pipeline
            .feed(TextDelta::chunk(
                "trailing text without delimiter<think>hidden",
            ))
            .await
            .unwrap();
        assert!(sink.snapshot().is_empty());

        let outcome = pipeline.finish().await.unwrap();
        assert!(!outcome.stats.aborted);
        assert_eq!(outcome.stats.sentences_emitted, 1);
        assert_eq!(sink.snapshot(), ["trailing text without delimiter"]);
    }

    struct TrackingPcmSink {
        chunks: Mutex<Vec<Bytes>>,
        ended: AtomicBool,
        cancelled: AtomicBool,
        first_chunk_seen: Arc<Notify>,
    }

    impl TrackingPcmSink {
        fn new(first_chunk_seen: Arc<Notify>) -> Self {
            Self {
                chunks: Mutex::new(Vec::new()),
                ended: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
                first_chunk_seen,
            }
        }
    }

    #[async_trait]
    impl PcmSink for TrackingPcmSink {
        async fn on_chunk(&self, _sentence: &str, chunk: Bytes) -> Result<(), ToolError> {
            self.chunks.lock().unwrap().push(chunk);
            self.first_chunk_seen.notify_one();
            Ok(())
        }
        async fn on_sentence_end(&self, _sentence: &str) -> Result<(), ToolError> {
            self.ended.store(true, Ordering::SeqCst);
            Ok(())
        }
        async fn on_cancel(&self) -> Result<(), ToolError> {
            self.cancelled.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct BlockingStreamBackend {
        started: Arc<Notify>,
        hang_on_open: bool,
    }

    #[async_trait]
    impl StreamingTtsBackend for BlockingStreamBackend {
        async fn stream_sentence(
            &self,
            _text: &str,
            _config: &ElevenLabsStreamConfig,
        ) -> Result<PcmChunkStream, ToolError> {
            self.started.notify_one();
            if self.hang_on_open {
                futures::future::pending::<()>().await;
            }
            let first = futures::stream::once(async { Ok(Bytes::from_static(b"pcm-1")) });
            let rest = futures::stream::pending::<Result<Bytes, ToolError>>();
            Ok(Box::pin(first.chain(rest)))
        }
    }

    #[tokio::test]
    async fn cancel_discards_queued_text_and_marks_pipeline_aborted() {
        let sink = Arc::new(VecSentenceSink::new());
        let pipeline = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
            .build()
            .unwrap();

        assert!(!pipeline.is_cancelled());
        pipeline
            .feed(TextDelta::chunk("queued text not yet spoken"))
            .await
            .unwrap();
        pipeline.cancel();
        assert!(pipeline.is_cancelled());

        let outcome = pipeline.finish().await.unwrap();
        assert!(outcome.stats.aborted);
        assert_eq!(outcome.stats.sentences_emitted, 0);
        assert!(sink.snapshot().is_empty());
    }

    #[tokio::test]
    async fn cancel_handle_interrupts_active_audio_stream_and_notifies_pcm_sink() {
        let sentence_sink = Arc::new(VecSentenceSink::new());
        let first_chunk_seen = Arc::new(Notify::new());
        let pcm_sink = Arc::new(TrackingPcmSink::new(first_chunk_seen.clone()));
        let started = Arc::new(Notify::new());
        let backend = Arc::new(BlockingStreamBackend {
            started: started.clone(),
            hang_on_open: false,
        });

        let pipeline = Arc::new(
            TtsStreamingPipeline::builder()
                .with_sentence_sink(sentence_sink.clone() as Arc<dyn SentenceSink>)
                .with_pcm_sink(pcm_sink.clone() as Arc<dyn PcmSink>)
                .with_streaming_backend(backend as Arc<dyn StreamingTtsBackend>)
                .build()
                .unwrap(),
        );
        let cancel = pipeline.cancel_handle();
        assert!(!cancel.is_cancelled());

        let cancel_task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                first_chunk_seen.notified().await;
                cancel.cancel();
            }
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            pipeline.feed(TextDelta::chunk(
                "First sentence spoken now. Second queued sentence.",
            )),
        )
        .await
        .expect("cancel must interrupt active stream promptly")
        .unwrap();
        cancel_task.await.unwrap();

        assert!(cancel.is_cancelled());
        assert!(pcm_sink.cancelled.load(Ordering::SeqCst));
        assert!(pcm_sink.ended.load(Ordering::SeqCst));
        assert_eq!(pcm_sink.chunks.lock().unwrap().len(), 1);
        assert_eq!(sentence_sink.snapshot(), ["First sentence spoken now. "]);

        let outcome = pipeline.finish().await.unwrap();
        assert!(outcome.stats.aborted);
        assert_eq!(outcome.stats.sentences_emitted, 1);
    }

    #[tokio::test]
    async fn cancel_handle_interrupts_pending_backend_open() {
        let sentence_sink = Arc::new(VecSentenceSink::new());
        let pcm_sink = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new())));
        let started = Arc::new(Notify::new());
        let backend = Arc::new(BlockingStreamBackend {
            started: started.clone(),
            hang_on_open: true,
        });

        let pipeline = Arc::new(
            TtsStreamingPipeline::builder()
                .with_sentence_sink(sentence_sink.clone() as Arc<dyn SentenceSink>)
                .with_pcm_sink(pcm_sink.clone() as Arc<dyn PcmSink>)
                .with_streaming_backend(backend as Arc<dyn StreamingTtsBackend>)
                .build()
                .unwrap(),
        );
        let cancel = pipeline.cancel_handle();

        let cancel_task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                started.notified().await;
                cancel.cancel();
            }
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            pipeline.feed(TextDelta::chunk(
                "Opening TTS stream now. Second queued sentence.",
            )),
        )
        .await
        .expect("cancel must interrupt pending stream_sentence open")
        .unwrap();
        cancel_task.await.unwrap();

        assert!(pcm_sink.cancelled.load(Ordering::SeqCst));
        assert!(pcm_sink.ended.load(Ordering::SeqCst));
        assert!(pcm_sink.chunks.lock().unwrap().is_empty());
        let outcome = pipeline.finish().await.unwrap();
        assert!(outcome.stats.aborted);
    }
}
