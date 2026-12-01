use crate::models::PublishParams;
use crate::sdk::{blocking_client, run_blocking, send_publish, Config};

/// Delivers a context's pending events to the ABsmartly collector.
pub trait ContextPublisher: Send + Sync {
    /// Publish `params`.
    ///
    /// Return `Err` when the events were not delivered. The context then keeps
    /// its exposures and goals pending, so a later `publish()` retries them.
    fn publish(&self, params: &PublishParams) -> Result<(), String>;
}

/// The publisher installed by `Client` on every context it creates. It sends
/// `PUT {endpoint}/context` with the same request as [`crate::Client::publish`].
///
/// The request runs to completion on a dedicated thread with its own runtime,
/// so this works on any tokio runtime flavor (or none) and never panics. A
/// failed delivery is returned as `Err` and the events stay pending.
pub struct DefaultContextPublisher {
    config: Config,
    /// The validated `X-Application-Version` value.
    application_version: String,
}

impl DefaultContextPublisher {
    pub fn new(endpoint: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::from_config(Config::new(endpoint, api_key, "", ""), "0".to_string())
    }

    pub(crate) fn from_config(config: Config, application_version: String) -> Self {
        Self {
            config,
            application_version,
        }
    }
}

impl ContextPublisher for DefaultContextPublisher {
    fn publish(&self, params: &PublishParams) -> Result<(), String> {
        let config = self.config.clone();
        let application_version = self.application_version.clone();
        let params = params.clone();
        let timeout_ms = config.timeout_ms.unwrap_or(3000);
        run_blocking(async move {
            let client = blocking_client(timeout_ms)?;
            send_publish(&client, &config, &application_version, &params)
                .await
                .map_err(|e| format!("Publish failed: {}", e))
        })?
    }
}
