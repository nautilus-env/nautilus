use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use std::{fmt, path::Path, time::Duration};

use crate::{
    github_release::{
        GitHubLatestReleaseNotFound, GitHubRelease, GitHubReleaseAsset, LatestReleaseResponse,
        fetch_latest_release as fetch_github_latest_release, latest_release_page_url,
    },
    tui,
};

use super::{STUDIO_GITHUB_REPO, STUDIO_RELEASE_ASSET_PREFIX};

#[derive(Debug)]
pub(super) struct StudioReleaseUnavailable {
    pub(super) detail: String,
}

impl StudioReleaseUnavailable {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for StudioReleaseUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for StudioReleaseUnavailable {}

fn fetch_latest_release() -> Result<GitHubRelease> {
    match fetch_github_latest_release(STUDIO_GITHUB_REPO, None, None) {
        Ok(LatestReleaseResponse::Found { release, .. }) => Ok(release),
        Ok(LatestReleaseResponse::NotModified) => {
            bail!("GitHub returned 304 Not Modified without an ETag request")
        }
        Err(err) if err.downcast_ref::<GitHubLatestReleaseNotFound>().is_some() => {
            Err(StudioReleaseUnavailable::new(format!(
                "No published Nautilus Studio release was found for {}. Publish a release first or update STUDIO_GITHUB_REPO.",
                latest_release_page_url(STUDIO_GITHUB_REPO)
            ))
            .into())
        }
        Err(err) => Err(err)
            .context("Could not resolve or decode the latest Nautilus Studio release metadata"),
    }
}

pub(super) fn latest_release_asset() -> Result<GitHubReleaseAsset> {
    let release = fetch_latest_release()?;
    let asset = select_release_asset(&release)?;
    Ok(asset)
}

fn select_release_asset(release: &GitHubRelease) -> Result<GitHubReleaseAsset> {
    select_release_asset_for_platform(release, release_asset_platform())
}

fn select_release_asset_for_platform(
    release: &GitHubRelease,
    platform: &str,
) -> Result<GitHubReleaseAsset> {
    let expected_name = expected_release_asset_name_for_platform(&release.tag_name, platform);

    release
        .assets
        .iter()
        .find(|asset| asset.name == expected_name)
        .cloned()
        .ok_or_else(|| {
            StudioReleaseUnavailable::new(format!(
                "The latest Nautilus Studio release for {} does not include the expected asset `{}` for the current platform ({})",
                STUDIO_GITHUB_REPO, expected_name, platform,
            ))
            .into()
        })
}

fn expected_release_asset_name_for_platform(tag_name: &str, platform: &str) -> String {
    format!(
        "{}{}-{}.zip",
        STUDIO_RELEASE_ASSET_PREFIX, tag_name, platform
    )
}

fn release_asset_platform() -> &'static str {
    std::env::consts::OS
}

pub(super) fn fetch_latest_release_tag_silently() -> Option<String> {
    match fetch_github_latest_release(STUDIO_GITHUB_REPO, Some(Duration::from_secs(5)), None)
        .ok()?
    {
        LatestReleaseResponse::Found { release, .. } => Some(release.tag_name),
        LatestReleaseResponse::NotModified => None,
    }
}

/// The largest Studio archive accepted; a release weighs a few MiB.
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// How long the server may take to accept the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the whole download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Download `asset` to `archive_path`, checking it against the SHA-256 GitHub
/// reports for it; a download that does not match is deleted.
pub(super) fn download_release_archive(
    asset: &GitHubReleaseAsset,
    archive_path: &Path,
) -> Result<()> {
    let expected = expected_sha256(asset)?;
    let url = asset.browser_download_url.as_str();
    let client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .context("Failed to create HTTP client for Studio download")?;

    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "nautilus-cli")
        .send()
        .with_context(|| format!("Failed to request {}", url))?;

    let status = response.status();
    if !status.is_success() {
        bail!(
            "Could not download Nautilus Studio from {} (HTTP {}). The release asset may not exist yet.",
            url,
            status
        );
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARCHIVE_BYTES)
    {
        bail!(
            "{} is larger than the {} MiB a Studio archive may be",
            url,
            MAX_ARCHIVE_BYTES / (1024 * 1024)
        );
    }

    let written = copy_verified(response, archive_path, &expected, MAX_ARCHIVE_BYTES)
        .with_context(|| format!("Failed to download {}", url));
    if written.is_err() {
        let _ = std::fs::remove_file(archive_path);
    }
    written?;

    tui::print_ok(&format!("Downloaded {}", archive_path.display()));
    Ok(())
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
            bail!("the archive is larger than {max_bytes} bytes");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_release_asset_name_matches_workflow() {
        assert_eq!(
            expected_release_asset_name_for_platform("v0.1.0", "windows"),
            "nautilus-orm-studio-v0.1.0-windows.zip"
        );
    }

    #[test]
    fn release_asset_selection_matches_release_workflow_naming() {
        let release = GitHubRelease {
            tag_name: "v0.1.0".to_string(),
            html_url: None,
            assets: vec![
                GitHubReleaseAsset {
                    name: "checksums.txt".to_string(),
                    browser_download_url: "https://example.com/checksums.txt".to_string(),
                    digest: None,
                },
                GitHubReleaseAsset {
                    name: "nautilus-orm-studio-v0.1.0-windows.zip".to_string(),
                    browser_download_url:
                        "https://example.com/nautilus-orm-studio-v0.1.0-windows.zip".to_string(),
                    digest: None,
                },
            ],
        };

        let asset = select_release_asset_for_platform(&release, "windows").expect("studio asset");
        assert_eq!(asset.name, "nautilus-orm-studio-v0.1.0-windows.zip");
    }

    #[test]
    fn release_asset_selection_uses_current_platform() {
        let release = GitHubRelease {
            tag_name: "v0.1.0".to_string(),
            html_url: None,
            assets: vec![
                GitHubReleaseAsset {
                    name: "nautilus-orm-studio-v0.1.0-linux.zip".to_string(),
                    browser_download_url:
                        "https://example.com/nautilus-orm-studio-v0.1.0-linux.zip".to_string(),
                    digest: None,
                },
                GitHubReleaseAsset {
                    name: "nautilus-orm-studio-v0.1.0-macos.zip".to_string(),
                    browser_download_url:
                        "https://example.com/nautilus-orm-studio-v0.1.0-macos.zip".to_string(),
                    digest: None,
                },
                GitHubReleaseAsset {
                    name: "nautilus-orm-studio-v0.1.0-windows.zip".to_string(),
                    browser_download_url:
                        "https://example.com/nautilus-orm-studio-v0.1.0-windows.zip".to_string(),
                    digest: None,
                },
            ],
        };

        let asset = select_release_asset(&release).expect("studio asset");
        assert_eq!(
            asset.name,
            format!(
                "nautilus-orm-studio-v0.1.0-{}.zip",
                release_asset_platform()
            )
        );
    }

    #[test]
    fn release_asset_selection_reports_missing_zip() {
        let release = GitHubRelease {
            tag_name: "v0.1.0".to_string(),
            html_url: None,
            assets: vec![GitHubReleaseAsset {
                name: "checksums.txt".to_string(),
                browser_download_url: "https://example.com/checksums.txt".to_string(),
                digest: None,
            }],
        };

        let err = select_release_asset(&release).expect_err("missing asset should fail");
        assert!(err.downcast_ref::<StudioReleaseUnavailable>().is_some());
        assert!(err.to_string().contains(STUDIO_GITHUB_REPO));
    }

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
}
