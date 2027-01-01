use super::*;

impl AgentManager {
    fn request_usage(
        state: &StreamingMessageState,
        usage: Option<TokenUsage>,
    ) -> Option<kraai_types::RequestUsage> {
        let generation = state.message.generation.as_ref()?;
        Some(kraai_types::RequestUsage {
            message_id: state.message.id.clone(),
            provider_id: generation.provider_id.clone(),
            model_id: generation.model_id.clone(),
            started_at: state.request_started_at,
            subscription: state.subscription,
            unpriced_attempts: state.unpriced_attempts,
            usage,
        })
    }

    async fn usage_order(
        &self,
        message_id: &MessageId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let order = self
            .streaming_messages
            .read()
            .await
            .lock(message_id)?
            .usage_order
            .clone();
        Some(order.lock_owned().await)
    }

    pub async fn record_request_started(
        &self,
        message_id: &MessageId,
    ) -> AgentResult<Option<kraai_types::RequestUsage>> {
        let missing = || eyre!("Missing streaming message");
        let _order = self.usage_order(message_id).await.ok_or_else(missing)?;
        let (session_id, request) = {
            let streaming = self.streaming_messages.read().await;
            let state = streaming.lock(message_id).ok_or_else(missing)?;
            (state.session_id.clone(), Self::request_usage(&state, None))
        };
        if let Some(request) = &request {
            self.usage_store.save(&session_id, request).await?;
        }
        Ok(request)
    }

    /// Records `request` as the one the provider accepted, so the next request can count what
    /// it repeats as cached, when the saved context it was built from is known. Call it only
    /// once the provider accepted that exact request, and pass the returned digest with the
    /// usage reported for it.
    pub async fn record_request_sent(
        &self,
        session_id: &SessionId,
        provider_id: &ProviderId,
        model_id: &ModelId,
        saved: Option<&crate::SavedContext>,
        request: &ProviderRequest,
    ) -> u64 {
        let items = crate::context_plan::request_hashes(request);
        let digest = crate::context_plan::request_digest(&items);
        let Some(saved) = saved else {
            return digest;
        };
        let layout = kraai_persistence::ModelLayout {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            layout: crate::context_plan::request_layout(
                request,
                items,
                saved.latest.clone(),
                current_unix_timestamp(),
            ),
        };
        match self
            .context_state_store
            .record_sent(session_id, saved.generation, layout)
            .await
        {
            Ok(true) => {}
            Ok(false) => tracing::debug!(%session_id,
                "File context changed after the request was built; keeping the earlier sent layout"),
            Err(error) => {
                tracing::warn!(%session_id, %error, "Failed to record the sent request layout");
            }
        }
        digest
    }

    pub async fn record_request_attempt(
        &self,
        message_id: &MessageId,
        unpriced_attempts: u32,
    ) -> AgentResult<Option<kraai_types::RequestUsage>> {
        let missing = || eyre!("Missing streaming message");
        let _order = self.usage_order(message_id).await.ok_or_else(missing)?;
        let (session_id, mut request, unpriced_attempts) = {
            let streaming = self.streaming_messages.read().await;
            let state = streaming.lock(message_id).ok_or_else(missing)?;
            (
                state.session_id.clone(),
                Self::request_usage(&state, None),
                state.reissued_attempts.saturating_add(unpriced_attempts),
            )
        };
        if let Some(request) = &mut request {
            request.unpriced_attempts = unpriced_attempts;
            self.usage_store.save(&session_id, request).await?;
            let streaming = self.streaming_messages.read().await;
            if let Some(mut state) = streaming.lock(message_id) {
                state.unpriced_attempts = unpriced_attempts;
            }
        }
        Ok(request)
    }

    pub async fn reset_streaming_message(
        &self,
        message_id: &MessageId,
    ) -> AgentResult<Option<Option<kraai_types::RequestUsage>>> {
        let Some(_order) = self.usage_order(message_id).await else {
            return Ok(None);
        };
        let (session_id, request) = {
            let streaming = self.streaming_messages.read().await;
            let Some(mut state) = streaming.lock(message_id) else {
                return Ok(None);
            };
            state.record(kraai_persistence::StreamDelta::Reset)?;
            state.text_item_ids.clear();
            state.reissued_attempts = state.unpriced_attempts.saturating_add(1);
            state.unpriced_attempts = state.reissued_attempts;
            (state.session_id.clone(), Self::request_usage(&state, None))
        };
        if let Some(request) = &request {
            self.usage_store.save(&session_id, request).await?;
        }
        Ok(Some(request))
    }

    pub async fn record_dropped_reasoning(
        &self,
        message_id: &MessageId,
        reasoning: Vec<u64>,
    ) -> AgentResult<()> {
        let streaming = self.streaming_messages.read().await;
        if let Some(mut state) = streaming.lock(message_id) {
            state.record(kraai_persistence::StreamDelta::ReasoningDropped { reasoning })?;
        }
        Ok(())
    }

    /// `request_digest` is what [`Self::record_request_sent`] returned for the request that
    /// reported `usage`.
    pub async fn set_streaming_message_usage(
        &self,
        message_id: &MessageId,
        usage: TokenUsage,
        request_digest: u64,
    ) -> AgentResult<Option<kraai_types::RequestUsage>> {
        let Some(_order) = self.usage_order(message_id).await else {
            return Ok(None);
        };
        let (session_id, request) = {
            let streaming = self.streaming_messages.read().await;
            let Some(state) = streaming.lock(message_id) else {
                return Ok(None);
            };
            (
                state.session_id.clone(),
                Self::request_usage(&state, Some(usage.clone())),
            )
        };
        let Some(request) = request else {
            return Ok(None);
        };
        self.usage_store.save(&session_id, &request).await?;
        let streaming = self.streaming_messages.read().await;
        if let Some(mut state) = streaming.lock(message_id) {
            state.record(kraai_persistence::StreamDelta::Usage {
                usage,
                request_digest: Some(request_digest),
            })?;
        }
        Ok(Some(request))
    }
}
