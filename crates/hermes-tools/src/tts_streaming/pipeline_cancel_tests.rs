use std::sync::atomic::AtomicUsize;

use super::*;
use crate::tts_streaming::elevenlabs_stream::tests::FakeStreamingBackend;

struct TrackingPcmSink {
    chunks: Mutex<Vec<Bytes>>,
    ended: AtomicBool,
    cancel_calls: AtomicUsize,
    first_chunk_seen: Arc<Notify>,
    hang_on_chunk: bool,
}

impl TrackingPcmSink {
    fn new(first_chunk_seen: Arc<Notify>, hang_on_chunk: bool) -> Self {
        Self {
            chunks: Mutex::new(Vec::new()),
            ended: AtomicBool::new(false),
            cancel_calls: AtomicUsize::new(0),
            first_chunk_seen,
            hang_on_chunk,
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
        self.ended.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn on_cancel(&self) -> Result<(), ToolError> {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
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

#[tokio::test]
async fn cancel_discards_queued_text_and_notifies_pcm_sink_once_on_finish() {
    let sink = Arc::new(VecSentenceSink::new());
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone() as Arc<dyn SentenceSink>)
        .with_pcm_sink(pcm.clone() as Arc<dyn PcmSink>)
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
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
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
    pipeline.cancel_handle().cancel();
    let outcome = pipeline.finish().await.unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 0);
    assert!(sink.snapshot().is_empty());
}

#[tokio::test]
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
            cancel.cancel();
        }
    });

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pipeline.feed(TextDelta::chunk(
            "First sentence spoken now. Second queued sentence right here. ",
        )),
    )
    .await
    .expect("cancel must interrupt active stream promptly")
    .unwrap();
    cancel_task.await.unwrap();

    assert!(cancel.is_cancelled());
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert!(pcm_sink.ended.load(Ordering::SeqCst));
    assert_eq!(pcm_sink.chunks.lock().unwrap().len(), 1);
    assert_eq!(sentence_sink.snapshot(), ["First sentence spoken now. "]);

    let outcome = pipeline.finish().await.unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 1);
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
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
        std::time::Duration::from_secs(5),
        pipeline.feed(TextDelta::chunk(
            "Opening TTS stream now. Second queued sentence. ",
        )),
    )
    .await
    .expect("cancel must interrupt pending stream_sentence open")
    .unwrap();
    cancel_task.await.unwrap();

    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert!(pcm_sink.ended.load(Ordering::SeqCst));
    assert!(pcm_sink.chunks.lock().unwrap().is_empty());
    let outcome = pipeline.finish().await.unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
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
        std::time::Duration::from_secs(5),
        pipeline.feed(TextDelta::chunk("Interrupt while sink writes audio. ")),
    )
    .await
    .expect("cancel must interrupt blocked on_chunk promptly")
    .unwrap();
    cancel_task.await.unwrap();

    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert!(pcm_sink.ended.load(Ordering::SeqCst));
    assert!(pcm_sink.chunks.lock().unwrap().is_empty());
    let outcome = pipeline.finish().await.unwrap();
    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.pcm_chunks_forwarded, 0);
}

#[tokio::test]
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

    pipeline
        .feed(TextDelta::chunk(
            "Cancel immediately during sentence display. Second sentence never seen. ",
        ))
        .await
        .unwrap();
    let outcome = pipeline.finish().await.unwrap();

    assert!(outcome.stats.aborted);
    assert_eq!(outcome.stats.sentences_emitted, 1);
    assert_eq!(outcome.stats.pcm_chunks_forwarded, 0);
    assert!(backend.seen_texts.lock().unwrap().is_empty());
    assert_eq!(pcm_sink.cancel_calls.load(Ordering::SeqCst), 1);
    assert!(pcm_sink.ended.load(Ordering::SeqCst));
}
