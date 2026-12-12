//! Provider request transport policy shared by configuration and adapters.

use serde::{Deserialize, Serialize};

/// Default provider request/read inactivity timeout in seconds.
pub const DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECS: u64 = 120;
/// Default provider connect timeout in seconds.
pub const DEFAULT_PROVIDER_CONNECT_TIMEOUT_SECS: u64 = 15;

/// Network timeouts belong to the provider they affect. Keeping them on the
/// provider avoids a single global runtime knob changing unrelated backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Network configuration for provider requests.
pub struct ProviderNetworkConfig {
    /// Response header and per-read/idle inactivity timeout in seconds.
    /// Active streaming responses reset this timer as data arrives.
    pub request_timeout_secs: u64,
    /// TCP/TLS connection timeout in seconds.
    pub connect_timeout_secs: u64,
}

impl Default for ProviderNetworkConfig {
    fn default() -> Self {
        Self {
            request_timeout_secs: DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECS,
            connect_timeout_secs: DEFAULT_PROVIDER_CONNECT_TIMEOUT_SECS,
        }
    }
}
