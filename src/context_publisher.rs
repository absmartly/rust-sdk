use crate::models::{Exposure, Goal, PublishParams};
use crate::sdk::{blocking_client, run_blocking, send_publish, Config, Error};

pub(crate) enum Publisher {
    Default(Box<DefaultContextPublisher>, Deferred),
    Custom(Box<dyn ContextPublisher>),
}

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

const TARGET_BYTES: usize = 9 * 1024 * 1024;
const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_MESSAGES: usize = 9000;
const MAX_RECOVERY_ATTEMPTS: usize = 32;

#[derive(Default, Clone, Copy)]
pub(crate) struct Deferred {
    exposures: usize,
    goals: usize,
    next: usize,
    retry_first: bool,
}

impl Deferred {
    fn reject(&mut self, exposure: bool, retrying: bool) {
        if retrying {
            self.next += 1;
        } else if exposure {
            if self.goals > 0 && self.next >= self.exposures {
                self.next += 1;
            }
            self.exposures += 1;
        } else {
            self.goals += 1;
        }
    }
}

fn wire_size(value: &impl serde::Serialize) -> Result<usize, String> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| format!("Publish failed: {error}"))
}

fn batch_end(
    exposures: &[Exposure],
    goals: &[Goal],
    start: usize,
    stop: usize,
    batch_limit: usize,
    envelope: usize,
) -> Result<(usize, usize), String> {
    let mut end = start;
    let mut bytes = envelope;
    while end < stop && end - start < batch_limit {
        let item_bytes = if end < exposures.len() {
            wire_size(&exposures[end])?
                + if end == start {
                    r#","exposures":[]"#.len()
                } else {
                    1
                }
        } else {
            wire_size(&goals[end - exposures.len()])?
                + if end == start || end == exposures.len() {
                    r#","goals":[]"#.len()
                } else {
                    1
                }
        };
        if end != start && bytes + item_bytes > TARGET_BYTES {
            break;
        }
        bytes += item_bytes;
        end += 1;
    }

    Ok((end, bytes))
}

fn is_payload_too_large(error: &Error) -> bool {
    match error {
        Error::HttpError(error) => error.status() == Some(reqwest::StatusCode::PAYLOAD_TOO_LARGE),
        Error::HttpStatus(413) => true,
        _ => false,
    }
}

impl DefaultContextPublisher {
    pub(crate) fn publish_pending(
        &self,
        params: &PublishParams,
        accepted: &mut [bool],
        deferred: &mut Deferred,
    ) -> Result<(), String> {
        run_blocking(async {
            let client = blocking_client(self.config.timeout_ms.unwrap_or(3000))?;
            let exposures = params.exposures.as_deref().unwrap_or_default();
            let goals = params.goals.as_deref().unwrap_or_default();
            let total = exposures.len() + goals.len();
            let limit = (MAX_MESSAGES / params.units.len().max(1)).max(1);
            let mut batch = PublishParams {
                published_at: params.published_at,
                units: params.units.clone(),
                hashed: params.hashed,
                exposures: None,
                goals: None,
                attributes: params.attributes.clone(),
            };
            let envelope = wire_size(&batch)?;
            if envelope >= MAX_BYTES {
                return Err("Publish metadata exceeds the collector size limit".to_string());
            }

            let mut batch_limit = limit;
            let mut rejected = 0;
            let mut failure = None;
            let mut remote_failure = None;
            let mut remaining = MAX_RECOVERY_ATTEMPTS;
            let previous = *deferred;
            let split = if previous.goals > 0 {
                exposures.len()
            } else {
                total
            };
            let cursor = if previous.next < previous.exposures + previous.goals {
                previous.next
            } else {
                0
            };
            let skip_exposures = cursor.min(previous.exposures);
            let skip_goals = cursor - skip_exposures;
            let mut ranges = [
                (false, previous.exposures..split),
                (false, split + previous.goals..total),
                (true, skip_exposures..previous.exposures),
                (
                    true,
                    exposures.len() + skip_goals..exposures.len() + previous.goals,
                ),
                (true, 0..skip_exposures),
                (true, exposures.len()..exposures.len() + skip_goals),
            ];
            if previous.retry_first {
                ranges.rotate_left(2);
            }
            deferred.next = cursor;
            deferred.retry_first = false;
            for (retrying, range) in ranges {
                if range.is_empty() {
                    continue;
                }
                deferred.retry_first =
                    !retrying && !previous.retry_first && previous.exposures + previous.goals > 0;
                let mut start = range.start;
                if retrying {
                    deferred.next = if start < exposures.len() {
                        start
                    } else {
                        deferred.exposures + (start - exposures.len())
                    };
                }
                while start < range.end {
                    let (end, bytes) =
                        batch_end(exposures, goals, start, range.end, batch_limit, envelope)?;
                    let exposure = start < exposures.len();
                    if bytes > MAX_BYTES {
                        deferred.reject(exposure, retrying);
                        failure =
                            Some("Publish event exceeds the collector size limit".to_string());
                        start = end;
                        continue;
                    }

                    if let Some(error) = &remote_failure {
                        if remaining == 0 {
                            return Err(format!("Publish failed: {error}"));
                        }
                        remaining -= 1;
                    }
                    batch.exposures = (start < exposures.len())
                        .then(|| exposures[start..end.min(exposures.len())].to_vec());
                    batch.goals = (end > exposures.len()).then(|| {
                        goals[start.saturating_sub(exposures.len())..end - exposures.len()].to_vec()
                    });
                    match send_publish(&client, &self.config, &self.application_version, &batch)
                        .await
                    {
                        Ok(()) => {
                            accepted[start..end].fill(true);
                            if retrying {
                                if exposure {
                                    deferred.exposures -= end - start;
                                } else {
                                    deferred.goals -= end - start;
                                }
                            }
                            if rejected > 0 {
                                batch_limit = limit;
                            }
                            rejected = 0;
                        }
                        Err(error) if is_payload_too_large(&error) => {
                            remote_failure = Some(error.to_string());
                            if end - start > 1 {
                                batch_limit = (end - start).div_ceil(2);
                                continue;
                            }
                            deferred.reject(exposure, retrying);
                            rejected += 1;
                            if rejected >= 2 {
                                return Err(format!("Publish failed: {error}"));
                            }
                            failure = Some(format!("Publish failed: {error}"));
                        }
                        Err(error) => return Err(format!("Publish failed: {error}")),
                    }
                    start = end;
                }
            }
            failure.map_or(Ok(()), Err)
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_split_only_on_an_explicit_payload_too_large_status() {
        assert!(is_payload_too_large(&Error::HttpStatus(413)));
        assert!(!is_payload_too_large(&Error::HttpStatus(401)));
        assert!(!is_payload_too_large(&Error::Timeout(413)));
        assert!(!is_payload_too_large(&Error::ConfigError("413".into())));
    }
}
