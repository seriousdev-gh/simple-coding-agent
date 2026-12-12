//! Asking a provider what it has: its model list, and the window a session is
//! budgeted against.
//!
//! The probe is on a short timeout and nothing in a turn calls it — a window that
//! changed behind the person's back mid-session would move the fold threshold
//! under a running turn, so the number is stored on the model entry and read from
//! there (`store::model_context_window`).

use super::*;
use crate::provider::ProviderClient;

impl Daemon {
    pub(super) fn client_for(&self, provider_id: Uuid) -> Result<ProviderClient, DaemonError> {
        let provider = self
            .store()
            .get_provider(provider_id)?
            .ok_or(DaemonError::ProviderNotFound)?;
        self.build_client(&provider)
    }
    /// One place every ProviderClient is born: the entry, plus the global
    /// proxy read fresh from the settings table each time, so toggling the
    /// proxy in settings reaches the next turn without anything holding old
    /// state.
    fn build_client(&self, provider: &Provider) -> Result<ProviderClient, DaemonError> {
        Ok(ProviderClient::new(provider)?.with_proxy(&self.store().proxy_config())?)
    }
    /// Query the provider for its model list (OpenAI-compatible /models), for the
    /// settings form. The probe runs on the client's short metadata timeout, so an
    /// endpoint that accepts and never answers costs three seconds here — which is
    /// why nothing else calls it any more: the window a session budgets against is
    /// the number stored on its model entry (`Provider::context_window`), filled
    /// when the person picks the model and never re-read behind their back.
    pub async fn list_models(&self, provider_id: Uuid) -> Result<Vec<ModelInfo>, DaemonError> {
        Ok(self.client_for(provider_id)?.list_models().await?)
    }
    /// What a probe says about one model's window, or `None` when it says nothing
    /// believable — `0` from a still-booting server is not a window, and storing
    /// it would poison every budget that later reads the entry (threshold 0 =>
    /// compaction on an empty chat). The settings form decides
    /// what to do with `None`: keep the number already in the field, or start a
    /// model never stored before from the default, and say so out loud.
    pub fn probed_window(models: &[ModelInfo], model: &str) -> Option<u64> {
        models
            .iter()
            .find(|m| m.id == model)
            .and_then(|m| m.context_length)
            .filter(|w| *w >= crate::agent::MIN_USABLE_WINDOW)
    }
    /// Query an arbitrary (possibly unsaved) endpoint — settings form.
    pub async fn list_models_at(
        &self,
        base_url: &str,
        api_key: Option<String>,
    ) -> Result<Vec<ModelInfo>, DaemonError> {
        let probe = Provider {
            id: Uuid::nil(),
            name: "probe".into(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: String::new(),
            // A throwaway row to build a client from: nothing is ever budgeted
            // against it, so the number here means nothing either.
            context_window: 0,
            is_default: false,
            created_at: chrono::Utc::now(),
        };
        let client = self.build_client(&probe)?;
        Ok(client.list_models().await?)
    }
    /// Point a session at another (provider, model) pair; the message history is
    /// kept as-is. Nothing is copied from the entry: the session names the pair,
    /// and every measurement reads that pair's window from where it lives.
    pub fn set_model(&self, session_id: Uuid, pair_id: Uuid) -> Result<Session, DaemonError> {
        let pair = self
            .store()
            .get_provider(pair_id)?
            .ok_or_else(|| DaemonError::Other(anyhow::anyhow!("model entry not found")))?;
        let mut s = self
            .store()
            .get_session(session_id)?
            .ok_or(DaemonError::SessionNotFound)?;
        // The entry the author picked IS the choice: one row = one
        // (endpoint, model) pair. This used to write only the budget hint, so
        // the session kept the pair it was created on - the dropdown closed on
        // the new name while the next request still went to the old model at the
        // old endpoint.
        s.provider_id = pair.id;
        s.model = pair.model.clone();
        s.updated_at = chrono::Utc::now();
        self.store().update_session(&s)?;
        Ok(s)
    }
}
