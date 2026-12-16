use super::*;

struct DelayedFlush {
    calls: AtomicUsize,
    release: Notify,
}

#[async_trait]
impl PcmSink for DelayedFlush {
    async fn on_chunk(&self, _: &str, _: Bytes) -> Result<(), ToolError> {
        Ok(())
    }

    async fn on_cancel(&self) -> Result<(), ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.release.notified().await;
        Err(ToolError::Timeout("playback".into()))
    }
}

#[tokio::test(start_paused = true)]
async fn dropped_waiter_preserves_the_flush_and_its_error() {
    let pcm = Arc::new(DelayedFlush {
        calls: AtomicUsize::new(0),
        release: Notify::new(),
    });
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(Arc::new(VecSentenceSink::new()))
        .with_pcm_sink(pcm.clone())
        .build()
        .unwrap();
    {
        let interrupted = pipeline.cancel_and_flush();
        tokio::pin!(interrupted);
        assert!(futures::poll!(interrupted).is_pending());
    }
    assert_eq!(pcm.calls.load(Ordering::SeqCst), 1);
    pcm.release.notify_one();
    for _ in 0..2 {
        let result = within_500ms(pipeline.cancel_and_flush(), "waiting for shared error").await;
        assert!(matches!(result, Err(ToolError::Timeout(ref message)) if message == "playback"));
    }
    assert!(matches!(
        pipeline.finish().await,
        Err(ToolError::Timeout(_))
    ));
    assert_eq!(pcm.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn plain_thread_cancel_flushes_an_idle_sink_without_finish_or_runtime() {
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(Arc::new(VecSentenceSink::new()))
        .with_pcm_sink(pcm.clone())
        .build()
        .unwrap();
    let notified = pcm.cancel_seen.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    pipeline.cancel();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(3), notified)
                .await
                .expect("plain thread cancel must drive playback cleanup");
        });
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn resumed_pipeline_flushes_each_interruption_and_drops_old_text() {
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone())
        .with_pcm_sink(pcm.clone())
        .with_streaming_backend(Arc::new(FakeStreamingBackend::with_chunks(vec![vec![
            Bytes::from_static(b"fresh"),
        ]])))
        .build()
        .unwrap();
    pipeline
        .feed(TextDelta::chunk("stale text <think>hidden"))
        .await
        .unwrap();
    pipeline.cancel();
    pipeline.stop_handle().store(false, Ordering::SeqCst);
    let fresh = "Only this new sentence should be spoken. ";
    within_500ms(pipeline.feed(TextDelta::chunk(fresh)), "resume")
        .await
        .unwrap();
    assert_eq!(sink.snapshot(), [fresh]);
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pcm.chunks.lock().unwrap().len(), 1);
    within_500ms(pipeline.cancel_and_flush(), "second interruption")
        .await
        .unwrap();
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn an_aborting_feed_waits_for_other_active_audio_before_flushing() {
    let pcm = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), true));
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(Arc::new(VecSentenceSink::new()))
        .with_pcm_sink(pcm.clone())
        .with_streaming_backend(Arc::new(BlockingStreamBackend {
            started: Arc::new(Notify::new()),
            hang_on_open: false,
        }))
        .build()
        .unwrap();
    let first = pipeline.feed(TextDelta::chunk("This is the first sentence. "));
    let second = pipeline.feed(TextDelta::chunk("This is a different sentence. "));
    tokio::pin!(first, second);
    assert!(futures::poll!(&mut first).is_pending());
    assert!(futures::poll!(&mut second).is_pending());
    pipeline.cancel();
    assert!(futures::poll!(&mut first).is_pending());
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 0);
    within_500ms(second, "second exits").await.unwrap();
    within_500ms(first, "first exits").await.unwrap();
    assert_eq!(pcm.cancel_calls.load(Ordering::SeqCst), 1);
}
