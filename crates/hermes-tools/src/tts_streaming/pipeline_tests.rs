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
async fn cooperative_pause_preserves_hidden_text_state_until_resume() {
    let sink = Arc::new(VecSentenceSink::new());
    let pipeline = TtsStreamingPipeline::builder()
        .with_sentence_sink(sink.clone())
        .build()
        .unwrap();
    pipeline
        .feed(TextDelta::chunk("Visible <think>hidden"))
        .await
        .unwrap();
    let stop = pipeline.stop_handle();
    stop.store(true, Ordering::SeqCst);
    pipeline.poll_force_flush().await.unwrap();
    pipeline.feed(TextDelta::chunk("ignored")).await.unwrap();
    stop.store(false, Ordering::SeqCst);
    pipeline
        .feed(TextDelta::chunk("still hidden</think>ending. "))
        .await
        .unwrap();
    pipeline.finish().await.unwrap();
    assert_eq!(sink.snapshot(), ["Visible ending."]);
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

    let text = "Keep this sentence in the transcript. ";
    pipeline
        .feed(TextDelta::chunk(format!(
            "{text}Discard this queued sentence. "
        )))
        .await
        .unwrap();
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

#[tokio::test(start_paused = true)]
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

    pipeline.poll_force_flush().await.unwrap();
    pipeline
        .feed(TextDelta::chunk("This is a complete sentence for audio. "))
        .await
        .unwrap();
    pipeline
        .forward_audio(
            backend,
            Arc::new(MinimalPcmSink),
            "---",
            &Playback::default(),
        )
        .await
        .unwrap();
    pipeline
        .feed(TextDelta::chunk("trailing text before abort"))
        .await
        .unwrap();
    pipeline.stop_handle().store(true, Ordering::SeqCst);
    let outcome = pipeline.finish().await.unwrap();
    assert!(outcome.stats.aborted);
    super::cancel_tests::within_500ms(pipeline.cancel_and_flush(), "flush after abort")
        .await
        .unwrap();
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
