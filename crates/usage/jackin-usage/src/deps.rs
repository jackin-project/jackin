// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use jackin_core::{Clock, EnvSnapshot, FileSystem, HostPath, ProcessRunner, Provider};

use jackin_usage_provider_core::{Http, ProviderError};

use crate::accounts::UsageProvider;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct ProviderEndpoints {
    bases: BTreeMap<Provider, String>,
    anthropic_billing_base: Option<String>,
    openai_billing_base: Option<String>,
    timeout: Duration,
}

#[derive(Clone, Debug)]
pub struct UsageDeps {
    pub clock: Arc<dyn Clock>,
    pub fs: Arc<dyn FileSystem>,
    pub runner: Arc<dyn ProcessRunner>,
    pub env: EnvSnapshot,
    pub endpoints: ProviderEndpoints,
    pub home: HostPath,
    pub state_dir: HostPath,
}

impl ProviderEndpoints {
    pub fn real() -> ProviderEndpoints {
        ProviderEndpoints {
            bases: BTreeMap::new(),
            anthropic_billing_base: None,
            openai_billing_base: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    #[must_use]
    pub fn with(mut self, provider: Provider, base_url: String) -> ProviderEndpoints {
        self.bases.insert(provider, base_url);
        self
    }

    #[must_use]
    pub fn with_anthropic_billing_base(mut self, base_url: String) -> ProviderEndpoints {
        self.anthropic_billing_base = Some(base_url);
        self
    }

    #[must_use]
    pub fn with_openai_billing_base(mut self, base_url: String) -> ProviderEndpoints {
        self.openai_billing_base = Some(base_url);
        self
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> ProviderEndpoints {
        self.timeout = timeout;
        self
    }

    pub fn http(&self, provider: Provider) -> Result<Http, ProviderError> {
        let http = Http::new(self.timeout);
        match self.base(provider) {
            Some(base) => http.with_base(base),
            None => Ok(http),
        }
    }

    pub fn billing_http(&self, provider: UsageProvider) -> Result<Http, ProviderError> {
        let http = Http::new(self.timeout);
        match self.billing_base(provider) {
            Some(base) => http.with_base(base),
            None => Ok(http),
        }
    }

    pub(crate) fn base(&self, provider: Provider) -> Option<&str> {
        self.bases.get(&provider).map(String::as_str)
    }

    pub(crate) fn billing_base(&self, provider: UsageProvider) -> Option<&str> {
        match provider {
            UsageProvider::AnthropicPlatform => self.anthropic_billing_base.as_deref(),
            UsageProvider::OpenAiPlatform => self.openai_billing_base.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }
}
