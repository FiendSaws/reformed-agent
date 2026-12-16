use super::*;

#[derive(Default)]
struct DelayedFlush {
    calls: AtomicUsize,
    release: Notify,
    cancel_on_chunk: Mutex<Option<TtsCancelHandle>>,
}

#[async_trait]
impl PcmSink for DelayedFlush {
    async fn on_chunk(&self, _: &str, _: Bytes) -> Result<(), ToolError> {
        self.cancel_on_chunk
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .cancel();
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
    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let logged = Arc::new(Notify::new());
    let ready = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || {
            ready.notify_one();
            writer.try_clone().unwrap()
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let pcm = Arc::new(DelayedFlush::default());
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
    within_500ms(logged.notified(), "background flush warning").await;
    let warning = std::fs::read_to_string(log.path()).unwrap();
    assert!(warning.contains("could not flush cancelled TTS"));
    assert!(warning.contains("playback"));
    assert_eq!(pcm.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sentence_end_error_stops_the_batch_and_leaves_the_queue_retryable() {
    struct FailedEnd;
    #[async_trait]
    impl PcmSink for FailedEnd {
        async fn on_chunk(&self, _: &str, _: Bytes) -> Result<(), ToolError> {
            Ok(())
        }
        async fn on_sentence_end(&self, _: &str) -> Result<(), ToolError> {
            Err(ToolError::Timeout("end".into()))
        }
    }

    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone())
        .with_pcm_sink(Arc::new(FailedEnd))
        .with_streaming_backend(Arc::new(FakeStreamingBackend::with_chunks(vec![
            vec![],
            vec![],
        ])))
        .build()
        .unwrap();
    let first = "This sentence fails at the end. ";
    let second = "This second sentence should be retryable. ";
    for text in [format!("{first}{second}"), second.to_owned()] {
        assert!(matches!(pipeline.feed(TextDelta::chunk(text)).await,
            Err(ToolError::Timeout(message)) if message == "end"));
    }
    assert_eq!(sink.snapshot(), [first, second]);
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
async fn hard_cancelled_feeds_wait_for_the_same_flush_error() {
    for audio in [true, false] {
        let pcm = Arc::new(DelayedFlush::default());
        let sink = Arc::new(CancellingSentenceSink::new());
        let mut builder = TtsStreamingPipeline::builder()
            .with_sentence_sink(sink.clone())
            .with_pcm_sink(pcm.clone());
        if audio {
            builder =
                builder.with_streaming_backend(Arc::new(FakeStreamingBackend::with_chunks(vec![
                    vec![Bytes::from_static(b"chunk")],
                ])));
        }
        let pipeline = builder.build().unwrap();
        if audio {
            *pcm.cancel_on_chunk.lock().unwrap() = Some(pipeline.cancel_handle());
        } else {
            assert!(sink.cancel.set(pipeline.cancel_handle()).is_ok());
        }
        let feed = pipeline.feed(TextDelta::chunk("Cancel inside the callback. "));
        let stopped = pipeline.feed(TextDelta::chunk("Already stopped. "));
        tokio::pin!(feed, stopped);
        assert!(futures::poll!(&mut feed).is_pending());
        assert!(futures::poll!(&mut stopped).is_pending());
        pcm.release.notify_one();
        let results = within_500ms(
            async { [feed.await, stopped.await] },
            "both feeds must receive the shared flush result",
        )
        .await;
        for result in results {
            assert!(matches!(result, Err(ToolError::Timeout(_))));
        }
        assert_eq!(pcm.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn cooperative_stop_during_chunk_read_discards_the_returned_audio() {
    struct StopOnRead(Arc<AtomicBool>);
    #[async_trait]
    impl StreamingTtsBackend for StopOnRead {
        async fn stream_sentence(
            &self,
            _: &str,
            _: &ElevenLabsStreamConfig,
        ) -> Result<PcmChunkStream, ToolError> {
            let stop = self.0.clone();
            Ok(Box::pin(futures::stream::once(async move {
                stop.store(true, Ordering::SeqCst);
                Ok(Bytes::from_static(b"stale"))
            })))
        }
    }

    let sink = Arc::new(TrackingPcmSink::new(Arc::new(Notify::new()), false));
    let mut pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(Arc::new(VecSentenceSink::new()))
        .with_pcm_sink(sink.clone())
        .build()
        .unwrap();
    pipeline.streaming_backend = Some(Arc::new(StopOnRead(pipeline.stop_handle())));
    pipeline
        .feed(TextDelta::chunk("Stop as this chunk arrives. "))
        .await
        .unwrap();
    assert!(sink.chunks.lock().unwrap().is_empty());
    assert_eq!(sink.sentence_end_calls.load(Ordering::SeqCst), 1);
    assert!(pipeline.finish().await.unwrap().stats.aborted);
}

#[tokio::test(start_paused = true)]
async fn repeated_cancel_discards_input_waiting_for_the_previous_flush() {
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone())
        .build()
        .unwrap();
    let playback = pipeline.coord.pending.lock().unwrap().playback.clone();
    let guard = ActiveAudioGuard::enter(&playback);
    pipeline.cancel();
    pipeline.stop_handle().store(false, Ordering::SeqCst);
    let stale = pipeline.feed(TextDelta::chunk("Discard this waiting sentence. "));
    tokio::pin!(stale);
    assert!(futures::poll!(&mut stale).is_pending());
    pipeline.cancel();
    pipeline.stop_handle().store(false, Ordering::SeqCst);
    drop(guard);
    let fresh = "This sentence survives the second cancellation. ";
    within_500ms(
        pipeline.feed(TextDelta::chunk(fresh)),
        "resume after guard release",
    )
    .await
    .unwrap();
    within_500ms(stale, "discard interrupted input")
        .await
        .unwrap();
    assert_eq!(sink.snapshot(), [fresh]);
}

#[tokio::test(start_paused = true)]
async fn only_forwarded_sentences_survive_cancellation_in_dedup_history() {
    let sink = Arc::new(CancellingSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone())
        .build()
        .unwrap();
    assert!(sink.cancel.set(pipeline.cancel_handle()).is_ok());
    let first = "First sentence spoken now. ";
    let second = "Second queued sentence right here. ";
    let both = format!("{first}{second}");
    pipeline.feed(TextDelta::chunk(&both)).await.unwrap();
    assert_eq!(*sink.seen.lock().unwrap(), [first]);
    pipeline.stop_handle().store(false, Ordering::SeqCst);
    pipeline.feed(TextDelta::chunk(both)).await.unwrap();
    assert_eq!(*sink.seen.lock().unwrap(), [first, second]);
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
