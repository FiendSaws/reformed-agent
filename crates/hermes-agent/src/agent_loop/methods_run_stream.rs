impl AgentLoop {
    /// Run the agent loop with streaming.
    ///
    /// Uses the LLM provider's streaming API and invokes `on_chunk` for each
    /// incremental delta. The stream is collected into a complete response
    /// before tool execution proceeds.
    pub async fn run_stream(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
        on_chunk: Option<Box<dyn Fn(StreamChunk) + Send + Sync>>,
    ) -> Result<AgentResult, AgentError> {
        match on_chunk {
            Some(on_chunk) => {
                let _cache_use =
                    tool_result_prune::CacheUse::new(self.config.session_id.as_deref());
                self.cancel_cache_keep_alive();
                let _budget_lock = self.restore_session_budget()?;
                if let Some(refused) = self.session_cap_refusal(&messages) {
                    return Ok(refused);
                }
                let mode = RunMode::Streaming(StreamDriver::new(on_chunk));
                let result =
                    Self::complete_memory_flush(self.run_unified(messages, tools, mode)).await;
                self.note_sub_agent_results_delivered(&result);
                if result.is_ok() {
                    self.arm_cache_keep_alive();
                }
                result
            }
            None => self.run(messages, tools).await,
        }
    }
}
