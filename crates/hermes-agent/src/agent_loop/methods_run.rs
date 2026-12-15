impl AgentLoop {
    /// Expands `@file:`, `@folder:`, `@diff` and `@git` references in the user message that
    /// opens this turn, confined to the working folder, for `run` and `run_stream` alike.
    /// Earlier messages stay as the history holds them: text an earlier expansion attached
    /// can itself name a file. In an ACP prompt's parts, only the text parts are expanded.
    async fn expand_context_references(&self, messages: &mut [Message]) {
        if self.config.isolated {
            return;
        }
        let Some(msg) = messages.iter_mut().rfind(|m| m.role == MessageRole::User) else {
            return;
        };
        let Some(content) = msg.content.clone() else {
            return;
        };
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let context_length = get_model_context_length(&self.config.model);
        let expand = |text: String| {
            let cwd = cwd.clone();
            async move {
                let result =
                    preprocess_context_references_async(&text, &cwd, context_length, None).await;
                (result.expanded && result.message != text).then_some(result.message)
            }
        };
        if let Some(mut parts) = crate::provider::parse_acp_multimodal_parts(&content) {
            let mut changed = false;
            for part in &mut parts {
                if part["type"] != "text" {
                    continue;
                }
                let Some(text) = part["text"].as_str() else {
                    continue;
                };
                if let Some(expanded) = expand(text.to_string()).await {
                    part["text"] = Value::String(expanded);
                    changed = true;
                }
            }
            if changed {
                msg.content = Some(format!(
                    "{}{}",
                    crate::provider::ACP_MULTIMODAL_PREFIX,
                    Value::Array(parts)
                ));
            }
        } else if let Some(expanded) = expand(content).await {
            msg.content = Some(expanded);
        }
    }

    /// Run the agent loop (non-streaming).
    ///
    /// Sends the initial messages to the LLM, then iteratively:
    /// - Executes any tool calls the LLM makes
    /// - Feeds results back as tool messages
    /// - Stops when the LLM responds without tool calls, or max turns exceeded
    pub async fn run(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
    ) -> Result<AgentResult, AgentError> {
        let _cache_use = tool_result_prune::CacheUse::new(self.config.session_id.as_deref());
        self.cancel_cache_keep_alive();
        let _budget_lock = self.restore_session_budget()?;
        if let Some(refused) = self.session_cap_refusal(&messages) {
            return Ok(refused);
        }
        let result =
            Self::complete_memory_flush(self.run_unified(messages, tools, RunMode::Blocking)).await;
        self.note_sub_agent_results_delivered(&result);
        if result.is_ok() {
            self.arm_cache_keep_alive();
        }
        result
    }

    /// The result of a run refused before any request because earlier runs
    /// of this session already spent `max_cost_usd`; `None` when it may start.
    fn session_cap_refusal(&self, messages: &[Message]) -> Option<AgentResult> {
        let limit = self.config.max_cost_usd?;
        let spent = self.session_spent_usd();
        (spent >= limit).then(|| {
            let mut messages = messages.to_vec();
            messages.push(Message::system(format!(
                "Cost guard tripped: session spend ${spent:.4} reached max_cost_usd ${limit:.4} before this run. Not starting."
            )));
            AgentResult {
                messages,
                session_cost_usd: Some(0.0),
                ..AgentResult::default()
            }
        })
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "methods_run_coverage_gen.rs"]
mod coverage_gen_agent_loop_methods_run;
