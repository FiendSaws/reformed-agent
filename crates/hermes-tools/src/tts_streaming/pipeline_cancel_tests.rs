use std::future::Future;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::tts_streaming::elevenlabs_stream::tests::FakeStreamingBackend;

pub(super) async fn within_500ms<T>(fut: impl Future<Output = T>, msg: &str) -> T {
    tokio::time::timeout(std::time::Duration::from_millis(500), fut)
        .await
        .expect(msg)
}

struct TrackingPcmSink {
    chunks: Mutex<Vec<Bytes>>,
    sentence_end_calls: AtomicUsize,
    cancel_calls: AtomicUsize,
    first_chunk_seen: Arc<Notify>,
    sentence_end_entered: Arc<Notify>,
    cancel_seen: Arc<Notify>,
    hang_on_chunk: bool,
    hang_on_sentence_end: bool,
}

impl TrackingPcmSink {
    fn new(first_chunk_seen: Arc<Notify>, hang_on_chunk: bool) -> Self {
        Self {
            chunks: Mutex::new(Vec::new()),
            sentence_end_calls: AtomicUsize::new(0),
            cancel_calls: AtomicUsize::new(0),
            first_chunk_seen,
            sentence_end_entered: Arc::new(Notify::new()),
            cancel_seen: Arc::new(Notify::new()),
            hang_on_chunk,
            hang_on_sentence_end: false,
        }
    }

    fn hanging_on_sentence_end(sentence_end_entered: Arc<Notify>) -> Self {
        Self {
            sentence_end_entered,
            hang_on_sentence_end: true,
            ..Self::new(Arc::new(Notify::new()), false)
        }
    }
}

#[async_trait]
impl PcmSink for TrackingPcmSink {
    async fn on_chunk(&self, _sentence: &str, chunk: Bytes) -> Result<(), ToolError> {
        self.first_chunk_seen.notify_one();
        if self.hang_on_chunk {
            futures::future::pending::<()>().await;
        }
        self.chunks.lock().unwrap().push(chunk);
        Ok(())
    }

    async fn on_sentence_end(&self, _sentence: &str) -> Result<(), ToolError> {
        self.sentence_end_calls.fetch_add(1, Ordering::SeqCst);
        self.sentence_end_entered.notify_one();
        if self.hang_on_sentence_end {
            futures::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn on_cancel(&self) -> Result<(), ToolError> {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        self.cancel_seen.notify_waiters();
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

struct CancellingSentenceSink {
    seen: Mutex<Vec<String>>,
    cancel: std::sync::OnceLock<TtsCancelHandle>,
}

impl CancellingSentenceSink {
    fn new() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            cancel: std::sync::OnceLock::new(),
        }
    }
}

#[async_trait]
impl SentenceSink for CancellingSentenceSink {
    async fn on_sentence(&self, sentence: &str) -> Result<(), ToolError> {
        self.seen.lock().unwrap().push(sentence.to_string());
        if let Some(handle) = self.cancel.get() {
            handle.cancel();
        }
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_between_sentences_flushes_pcm_sink_once_without_calling_finish() {
    let sink = Arc::new(VecSentenceSink::new());
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
        Bytes::from_static(b"spoken-1"),
    ]]));
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
        .with_pcm_sink(pcm.clone() as Arc<dyn PcmSink>)
        .with_streaming_backend(backend as Arc<dyn StreamingTtsBackend>)
        .build()
        .unwrap();

    pipeline
        .feed(TextDelta::chunk("First sentence finishes streaming now. "))
        .await
        .unwrap();
    pipeline
        .feed(TextDelta::chunk("queued text not yet spoken"))
        .await
        .unwrap();
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 0);
    assert_eq!(pcm.sentence_end_calls.load(Ordering::SeqCst), 1);

    assert!(!pipeline.is_cancelled());
    let notified = pcm.cancel_seen.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    pipeline.cancel();
    assert!(pipeline.is_cancelled());

    tokio::time::timeout(std::time::Duration::from_millis(500), notified)
        .await
        .expect("idle cancel must flush pcm sink without calling finish");
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);

    within_500ms(pipeline.cancel_and_flush(), "idle cancel_and_flush")
        .await
        .unwrap();
    let outcome = within_500ms(pipeline.finish(), "idle finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 1);
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_in_text_only_pipeline_discards_queued_text() {
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
        .build()
        .unwrap();

    pipeline
        .feed(TextDelta::chunk("queued text without pcm sink"))
        .await
        .unwrap();
    within_500ms(pipeline.cancel_and_flush(), "text-only cancel_and_flush")
        .await
        .unwrap();
    assert!(pipeline
        .coord
        .pending
        .lock()
        .unwrap()
        .sanitizer
        .flush()
        .is_empty());
    assert_eq!(
        pipeline.coord.pending.lock().unwrap().buffer.pending_len(),
        0
    );
    let outcome = within_500ms(pipeline.finish(), "text-only finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 0);
    assert!(sink.snapshot().is_empty());
}

#[tokio::test(start_paused = true)]
async fn cancel_handle_interrupts_active_audio_and_drops_queued_sentences() {
    let sentence_sink = Arc::new(VecSentenceSink::new());
    let first_chunk_seen = Arc::new(Notify::new());
    let pcm_sink = Arc::new(TrackingPcmSink::new(first_chunk_seen.clone(), false));
    let backend = Arc::new(BlockingStreamBackend {
        started: Arc::new(Notify::new()),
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
            cancel.cancel_and_flush().await.unwrap();
        }
    });

    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        pipeline.feed(TextDelta::chunk(
            "First sentence spoken now. Second queued sentence right here. ",
        )),
    )
    .await
    .expect("cancel must interrupt active stream promptly")
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), cancel_task)
        .await
        .expect("cancel task must complete promptly")
        .unwrap();

    assert!(cancel.is_cancelled());
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 0);
    assert_eq!(pcm_sink.chunks.lock().unwrap().len(), 1);
    assert_eq!(sentence_sink.snapshot(), ["First sentence spoken now. "]);

    let outcome = within_500ms(pipeline.finish(), "cancelled finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 1);
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_handle_interrupts_pending_backend_open() {
    let sentence_sink = Arc::new(VecSentenceSink::new());
    let pcm_sink = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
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
        std::time::Duration::from_millis(500),
        pipeline.feed(TextDelta::chunk(
            "Opening TTS stream now. Second queued sentence. ",
        )),
    )
    .await
    .expect("cancel must interrupt pending stream_sentence open")
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), cancel_task)
        .await
        .expect("cancel task must complete promptly")
        .unwrap();

    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 0);
    assert!(pcm_sink.chunks.lock().unwrap().is_empty());
    let outcome = within_500ms(pipeline.finish(), "cancelled finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_handle_interrupts_blocked_pcm_sink_on_chunk() {
    let sentence_sink = Arc::new(VecSentenceSink::new());
    let first_chunk_seen = Arc::new(Notify::new());
    let pcm_sink = Arc::new(TrackingPcmSink::new(first_chunk_seen.clone(), true));
    let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
        Bytes::from_static(b"blocked-pcm"),
    ]]));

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
            first_chunk_seen.notified().await;
            cancel.cancel();
        }
    });

    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        pipeline.feed(TextDelta::chunk("Interrupt while sink writes audio. ")),
    )
    .await
    .expect("cancel must interrupt blocked on_chunk promptly")
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), cancel_task)
        .await
        .expect("cancel task must complete promptly")
        .unwrap();

    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 0);
    assert!(pcm_sink.chunks.lock().unwrap().is_empty());
    let outcome = within_500ms(pipeline.finish(), "cancelled finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.pcm_chunks_forwarded, 0);
}

#[tokio::test(start_paused = true)]
async fn cancel_handle_interrupts_pending_on_sentence_end_without_reawaiting() {
    let sentence_sink = Arc::new(VecSentenceSink::new());
    let sentence_end_entered = Arc::new(Notify::new());
    let pcm_sink = Arc::new(TrackingPcmSink::hanging_on_sentence_end(
        sentence_end_entered.clone(),
    ));
    let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
        Bytes::from_static(b"draining-pcm"),
    ]]));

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
            sentence_end_entered.notified().await;
            cancel.cancel();
        }
    });

    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        pipeline.feed(TextDelta::chunk(
            "Interrupt while playback drains sentence end. ",
        )),
    )
    .await
    .expect("cancel must interrupt pending on_sentence_end promptly")
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), cancel_task)
        .await
        .expect("cancel task must complete promptly")
        .unwrap();

    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 1);
    let outcome = within_500ms(pipeline.finish(), "cancelled finish")
        .await
        .unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_during_on_sentence_skips_backend_open_and_notifies_pcm_sink() {
    let sentence_sink = Arc::new(CancellingSentenceSink::new());
    let pcm_sink = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let backend = Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
        Bytes::from_static(b"never-reached"),
    ]]));

    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sentence_sink.clone() as Arc<dyn SentenceSink>)
        .with_pcm_sink(pcm_sink.clone() as Arc<dyn PcmSink>)
        .with_streaming_backend(backend.clone() as Arc<dyn StreamingTtsBackend>)
        .build()
        .unwrap();
    sentence_sink.cancel.set(pipeline.cancel_handle()).ok();

    let feed = pipeline.feed(TextDelta::chunk(
        "Cancel immediately during sentence display. Second sentence never seen. ",
    ));
    within_500ms(feed, "sentence cancellation must release the audio guard")
        .await
        .unwrap();
    let outcome = within_500ms(pipeline.finish(), "cancelled finish")
        .await
        .unwrap();

    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 1);
    assert_eq!(outcome.stats.pcm_chunks_forwarded, 0);
    assert!(backend.seen_texts.lock().unwrap().is_empty());
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm_sink.sentence_end_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn cancel_outside_tokio_runtime_still_marks_cancelled() {
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink as Arc<dyn SentenceSink>)
        .build()
        .unwrap();
    assert!(!pipeline.is_cancelled());
    pipeline.cancel();
    assert!(pipeline.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn cancel_and_flush_waits_for_active_audio_guard_before_flushing() {
    let sink = Arc::new(VecSentenceSink::new());
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink as Arc<dyn SentenceSink>)
        .with_pcm_sink(pcm.clone() as Arc<dyn PcmSink>)
        .build()
        .unwrap();

    let guard = ActiveAudioGuard::enter(&pipeline.coord.pending.lock().unwrap().playback);
    let cancel = pipeline.cancel_handle();
    let flush_task = tokio::spawn(async move { cancel.cancel_and_flush().await });

    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 0);
    assert!(!flush_task.is_finished());

    drop(guard);
    within_500ms(
        flush_task,
        "flush must unblock once active audio guard drops",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
}

#[path = "pipeline_flush_tests.rs"]
mod flush_tests;

#[tokio::test(start_paused = true)]
async fn poll_force_flush_emits_pending_until_cancelled() {
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
        .with_buffer_config(SentenceBufferConfig {
            min_sentence_len: 1,
            long_flush_len: 8,
            ..SentenceBufferConfig::default()
        })
        .build()
        .unwrap();

    pipeline
        .feed(TextDelta::chunk("buffered without punctuation"))
        .await
        .unwrap();
    assert!(sink.snapshot().is_empty());
    pipeline.poll_force_flush().await.unwrap();
    assert_eq!(sink.snapshot().len(), 1);

    pipeline.cancel();
    pipeline.poll_force_flush().await.unwrap();
    assert_eq!(sink.snapshot().len(), 1);
}
