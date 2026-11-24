use anyhow::{Context, Result, bail};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, ETAG, IF_NONE_MATCH, USER_AGENT},
};
use semver::Version;
use serde::Deserialize;
use std::{fmt, path::Path, time::Duration};

const USER_AGENT_VALUE: &str = "nautilus-cli";

#[derive(Debug, Deserialize)]
pub(crate) struct GitHubRelease {
    pub(crate) tag_name: String,
    pub(crate) html_url: Option<String>,
    #[serde(default)]
    pub(crate) assets: Vec<GitHubReleaseAsset>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct GitHubReleaseAsset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
    /// The digest GitHub computed when the asset was uploaded, as
    /// `sha256:<hex>`; absent only for assets uploaded before GitHub kept one.
    #[serde(default)]
    pub(crate) digest: Option<String>,
}

#[derive(Debug)]
pub(crate) enum LatestReleaseResponse {
    NotModified,
    Found {
        release: GitHubRelease,
        etag: Option<String>,
    },
}

#[derive(Debug)]
pub(crate) struct GitHubLatestReleaseNotFound {
    repo: String,
}

impl fmt::Display for GitHubLatestReleaseNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "No published GitHub release was found for {}",
            latest_release_page_url(&self.repo)
        )
    }
}

impl std::error::Error for GitHubLatestReleaseNotFound {}

pub(crate) fn fetch_latest_release(
    repo: &str,
    timeout: Option<Duration>,
    etag: Option<&str>,
) -> Result<LatestReleaseResponse> {
    let mut client = Client::builder();
    if let Some(timeout) = timeout {
        client = client.timeout(timeout);
    }
    let client = client
        .build()
        .context("Failed to create HTTP client for GitHub release lookup")?;

    let mut request = client
        .get(latest_release_api_url(repo))
        .header(USER_AGENT, USER_AGENT_VALUE)
        .header(ACCEPT, "application/vnd.github+json");

    if let Some(etag) = etag {
        request = request.header(IF_NONE_MATCH, etag);
    }

    let response = request
        .send()
        .with_context(|| format!("Failed to request latest GitHub release for {repo}"))?;
    let status = response.status();

    if status == StatusCode::NOT_MODIFIED {
        return Ok(LatestReleaseResponse::NotModified);
    }

    if status == StatusCode::NOT_FOUND {
        return Err(GitHubLatestReleaseNotFound {
            repo: repo.to_string(),
        }
        .into());
    }

    let response = response
        .error_for_status()
        .with_context(|| format!("Could not resolve latest GitHub release for {repo}"))?;
    let etag = response
        .headers()
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let release = response
        .json::<GitHubRelease>()
        .with_context(|| format!("Failed to decode latest GitHub release metadata for {repo}"))?;

    Ok(LatestReleaseResponse::Found { release, etag })
}

/// The release tagged `tag` in `repo`, or `None` when the repository has no
/// such release.
pub(crate) fn fetch_release_by_tag(
    repo: &str,
    tag: &str,
    timeout: Duration,
) -> Result<Option<GitHubRelease>> {
    let client = Client::builder()
        .timeout(timeout)
        .build()
        .context("Failed to create HTTP client for GitHub release lookup")?;
    let response = client
        .get(format!(
            "https://api.github.com/repos/{repo}/releases/tags/{tag}"
        ))
        .header(USER_AGENT, USER_AGENT_VALUE)
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .with_context(|| format!("Failed to request the GitHub release {tag} of {repo}"))?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }

    let release = response
        .error_for_status()
        .with_context(|| format!("Could not resolve the GitHub release {tag} of {repo}"))?
        .json::<GitHubRelease>()
        .with_context(|| format!("Failed to decode the GitHub release {tag} of {repo}"))?;
    Ok(Some(release))
}

/// How long a download may take to connect.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a whole download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Download `asset` to `dest`, checking it against the SHA-256 GitHub reports
/// for it and refusing more than `max_bytes`; a download that does not match is
/// deleted. `what` names the download in errors.
pub(crate) fn download_verified(
    asset: &GitHubReleaseAsset,
    dest: &Path,
    max_bytes: u64,
    what: &str,
) -> Result<()> {
    let expected = expected_sha256(asset)?;
    let url = asset.browser_download_url.as_str();
    let client = Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .with_context(|| format!("Failed to create HTTP client to download {what}"))?;

    let response = client
        .get(url)
        .header(USER_AGENT, USER_AGENT_VALUE)
        .send()
        .with_context(|| format!("Failed to request {url}"))?;

    let status = response.status();
    if !status.is_success() {
        bail!(
            "Could not download {what} from {url} (HTTP {status}). The release asset may not exist yet."
        );
    }
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes)
    {
        bail!(
            "{url} is larger than the {} MiB {what} may be",
            max_bytes / (1024 * 1024)
        );
    }

    let written = copy_verified(response, dest, &expected, max_bytes)
        .with_context(|| format!("Failed to download {url}"));
    if written.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    written.map(drop)
}

/// The lowercase hex SHA-256 GitHub reports for `asset`.
fn expected_sha256(asset: &GitHubReleaseAsset) -> Result<String> {
    let digest = asset.digest.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "GitHub reports no SHA-256 for {}, so the download cannot be checked",
            asset.name
        )
    })?;
    digest
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "GitHub reports an unexpected digest for {}: {}",
                asset.name,
                digest
            )
        })
}

/// The SHA-256 GitHub reports for `asset`, as lowercase hex.
pub(crate) fn asset_sha256(asset: &GitHubReleaseAsset) -> Option<String> {
    expected_sha256(asset).ok()
}

/// Stream `reader` into `dest`, failing past `max_bytes` or when the SHA-256
/// of what was read is not `expected_hex`.
fn copy_verified(
    reader: impl std::io::Read,
    dest: &Path,
    expected_hex: &str,
    max_bytes: u64,
) -> Result<u64> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    let mut limited = reader.take(max_bytes + 1);
    let mut file = std::io::BufWriter::new(
        std::fs::File::create(dest)
            .with_context(|| format!("Failed to create {}", dest.display()))?,
    );
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = limited.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > max_bytes {
            bail!("the download is larger than {max_bytes} bytes");
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
    }
    file.flush()?;

    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != expected_hex {
        bail!(
            "the download does not match the SHA-256 GitHub reports (expected {expected_hex}, got {actual})"
        );
    }
    Ok(total)
}

pub(crate) fn releases_page_url(repo: &str) -> String {
    format!("https://github.com/{repo}/releases")
}

pub(crate) fn latest_release_page_url(repo: &str) -> String {
    format!("https://github.com/{repo}/releases/latest")
}

pub(crate) fn normalized_version_label(label: &str) -> Option<String> {
    parse_version_label(label).map(|version| version.to_string())
}

pub(crate) fn parse_version_label(label: &str) -> Option<Version> {
    let candidate = label
        .trim()
        .rsplit('/')
        .find(|part| !part.trim().is_empty())?
        .trim()
        .trim_start_matches(['v', 'V']);

    Version::parse(candidate).ok()
}

pub(crate) fn same_version(left: &str, right: &str) -> bool {
    match (parse_version_label(left), parse_version_label(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn latest_release_api_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases/latest")
}

#[cfg(test)]
mod tests {
    use super::{
        GitHubReleaseAsset, copy_verified, expected_sha256, normalized_version_label,
        parse_version_label, same_version,
    };
    use semver::Version;

    fn asset_with_digest(digest: Option<&str>) -> GitHubReleaseAsset {
        GitHubReleaseAsset {
            name: "nautilus-orm-studio-v0.1.0-linux.zip".to_string(),
            browser_download_url: "https://example.com/studio.zip".to_string(),
            digest: digest.map(str::to_string),
        }
    }

    const HELLO_SHA256: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn the_expected_digest_comes_from_github_and_must_be_sha256() {
        let upper = format!("sha256:{}", HELLO_SHA256.to_ascii_uppercase());
        assert_eq!(
            expected_sha256(&asset_with_digest(Some(&upper))).unwrap(),
            HELLO_SHA256
        );
        assert!(expected_sha256(&asset_with_digest(None)).is_err());
        assert!(expected_sha256(&asset_with_digest(Some("md5:abc"))).is_err());
        assert!(expected_sha256(&asset_with_digest(Some("sha256:abc"))).is_err());
    }

    #[test]
    fn a_download_is_kept_only_when_it_matches_its_digest() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let dest = dir.path().join("studio.zip");

        let written = copy_verified(&b"hello"[..], &dest, HELLO_SHA256, 1024).expect("matches");
        assert_eq!(written, 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");

        let err = copy_verified(&b"hellO"[..], &dest, HELLO_SHA256, 1024).expect_err("tampered");
        assert!(err.to_string().contains("does not match"), "{err}");
    }

    #[test]
    fn a_download_past_the_size_limit_is_refused() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let dest = dir.path().join("studio.zip");
        let err = copy_verified(&b"hello"[..], &dest, HELLO_SHA256, 4).expect_err("too large");
        assert!(err.to_string().contains("larger than 4 bytes"), "{err}");
    }

    #[test]
    fn version_label_normalization_accepts_common_release_tags() {
        assert_eq!(normalized_version_label("v1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(normalized_version_label("1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(
            normalized_version_label("releases/v1.2.3").as_deref(),
            Some("1.2.3")
        );
    }

    #[test]
    fn version_comparison_detects_newer_equal_and_older_versions() {
        let current = Version::parse("1.2.2").expect("current version");

        assert!(parse_version_label("v1.2.3").expect("latest version") > current);
        assert_eq!(parse_version_label("1.2.2").expect("same version"), current);
        assert!(parse_version_label("v1.2.1").expect("older version") < current);
    }

    #[test]
    fn same_version_ignores_optional_v_prefix() {
        assert!(same_version("0.1.0", "v0.1.0"));
        assert!(same_version("V0.1.0", "0.1.0"));
        assert!(!same_version("0.1.0", "v0.2.0"));
    }
}
