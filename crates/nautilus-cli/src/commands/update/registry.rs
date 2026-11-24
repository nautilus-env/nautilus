//! Whether a package registry already has the version an update installs.
//!
//! The release workflow publishes to PyPI, npm and crates.io after it creates
//! the GitHub release, so for a while the release exists and the packages do
//! not.

use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, blocking::Client, header::USER_AGENT};
use semver::Version;

/// crates.io asks API clients for a user agent that says who they are.
const USER_AGENT_VALUE: &str = "nautilus-cli (https://github.com/nautilus-env/nautilus)";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Registry {
    PyPi,
    Npm,
    CratesIo,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RegistryPackage {
    pub(super) registry: Registry,
    pub(super) name: String,
}

impl RegistryPackage {
    pub(super) fn new(registry: Registry, name: impl Into<String>) -> Self {
        Self {
            registry,
            name: name.into(),
        }
    }

    pub(super) fn registry_name(&self) -> &'static str {
        match self.registry {
            Registry::PyPi => "PyPI",
            Registry::Npm => "npm",
            Registry::CratesIo => "crates.io",
        }
    }

    fn version_url(&self, version: &Version) -> String {
        match self.registry {
            Registry::PyPi => format!("https://pypi.org/pypi/{}/{version}/json", self.name),
            Registry::Npm => format!(
                "https://registry.npmjs.org/{}/{version}",
                self.name.replace('/', "%2F")
            ),
            Registry::CratesIo => {
                format!("https://crates.io/api/v1/crates/{}/{version}", self.name)
            }
        }
    }

    /// Whether the registry has `version` of the package: `Ok(false)` only when
    /// it answers that it does not.
    pub(super) fn has_version(&self, client: &Client, version: &Version) -> Result<bool> {
        let url = self.version_url(version);
        let response = client
            .get(&url)
            .header(USER_AGENT, USER_AGENT_VALUE)
            .send()
            .with_context(|| format!("Failed to request {url}"))?;
        match response.status() {
            status if status.is_success() => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            status => bail!("{url} answered HTTP {status}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Registry, RegistryPackage};
    use semver::Version;

    #[test]
    fn each_registry_is_asked_for_one_version_of_the_package() {
        let version = Version::parse("2.0.0").unwrap();
        assert_eq!(
            RegistryPackage::new(Registry::PyPi, "nautilus-orm").version_url(&version),
            "https://pypi.org/pypi/nautilus-orm/2.0.0/json"
        );
        assert_eq!(
            RegistryPackage::new(Registry::Npm, "@y0gm4/nautilus-orm").version_url(&version),
            "https://registry.npmjs.org/@y0gm4%2Fnautilus-orm/2.0.0"
        );
        assert_eq!(
            RegistryPackage::new(Registry::CratesIo, "nautilus-orm-lsp").version_url(&version),
            "https://crates.io/api/v1/crates/nautilus-orm-lsp/2.0.0"
        );
    }
}
