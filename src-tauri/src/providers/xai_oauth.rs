//! Built-in `xAI OAuth` provider (`provider_id = "xai-oauth"`).
//!
//! Coexists with the API Key `grok` provider. Uses `AuthMode::OAuth`,
//! `quota_mode = "none"`, and stores credentials only in `oauth_state_enc`.

use crate::model::{AuthMode, ModelSpec, ProviderDescriptor, SubscriptionAccount};
use crate::providers::{Provider, QuotaRequest};

pub struct XaiOAuthProvider;

impl Provider for XaiOAuthProvider {
    fn id(&self) -> &str {
        "xai-oauth"
    }

    fn icon_file(&self) -> &str {
        "grok.svg"
    }

    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            id: "xai-oauth".into(),
            display_name: "Grok (xAI OAuth)".into(),
            icon_glyph: "⚡".into(),
            auth_mode: AuthMode::OAuth,
            supported_protocols: vec!["OpenAI Chat".into(), "OpenAI Responses".into()],
            quota_mode: "none".into(),
            default_endpoint: "https://api.x.ai/v1".into(),
            // Placeholder candidates until Phase 0 live `/models` locks exact IDs.
            default_models: vec![
                ModelSpec::new("grok-3", 131, 16, &["text", "image"], &["low", "high"]),
                ModelSpec::new("grok-3-mini", 131, 16, &["text"], &["low", "high"]),
            ],
        }
    }

    fn official_hosts(&self) -> &'static [&'static str] {
        &["api.x.ai"]
    }

    fn build_quota_request(&self, _sub: &SubscriptionAccount) -> Option<QuotaRequest> {
        None
    }
}
