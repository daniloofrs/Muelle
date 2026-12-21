use std::{
    io::{Read, Write},
    process::Command,
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const FORK_REPO_URL: &str = "https://github.com/daniloofrs/Muelle";
pub const UPSTREAM_REPO_URL: &str = "https://github.com/crafter-station/Muelle";
pub const FORK_RELEASES_PREFIX: &str = "https://github.com/daniloofrs/Muelle/releases/";
pub const UPSTREAM_RELEASES_PREFIX: &str = "https://github.com/crafter-station/Muelle/releases/";
const FORK_DOWNLOAD_PREFIX: &str = "https://github.com/daniloofrs/Muelle/releases/download/";
const FORK_LATEST_API: &str = "https://api.github.com/repos/daniloofrs/Muelle/releases/latest";
const DEFAULT_FORK_REVISION: u64 = 4;

#[derive(Clone, Debug)]
pub struct ForkUpdate {
    pub version: String,
    pub notes: Option<String>,
    pub download_url: String,
    pub sha256: Option<String>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

pub fn parse_version_tuple(raw: &str) -> Option<(u64, u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("fork-"))
    {
        &trimmed[5..]
    } else if trimmed
        .get(..1)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("v"))
    {
        &trimmed[1..]
    } else {
        trimmed
    };
    let core = stripped.split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    let revision = match parts.next() {
        Some(part) => part.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, revision))
}

pub fn current_fork_version() -> (u64, u64, u64, u64) {
    let base = parse_version_tuple(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0, 0));
    let revision = option_env!("MUELLE_FORK_REVISION")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_FORK_REVISION);
    (base.0, base.1, base.2, revision)
}

fn format_version(version: (u64, u64, u64, u64)) -> String {
    if version.3 > 0 {
        format!("{}.{}.{}.{}", version.0, version.1, version.2, version.3)
    } else {
        format!("{}.{}.{}", version.0, version.1, version.2)
    }
}

pub fn is_valid_fork_download(url: &str) -> bool {
    url.starts_with(FORK_DOWNLOAD_PREFIX)
        && url.ends_with("-setup.exe")
        && !url.contains(char::is_whitespace)
}

pub fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn check_latest_blocking() -> Result<Option<ForkUpdate>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("Muelle/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(FORK_LATEST_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let release: GitHubRelease = response.json().map_err(|error| error.to_string())?;
    let latest = parse_version_tuple(&release.tag_name)
        .ok_or_else(|| format!("versão inválida do fork: {}", release.tag_name))?;
    if latest <= current_fork_version() {
        return Ok(None);
    }
    let asset = release
        .assets
        .iter()
        .find(|asset| {
            asset.name.ends_with("_x64-setup.exe")
                && is_valid_fork_download(&asset.browser_download_url)
        })
        .or_else(|| {
            release.assets.iter().find(|asset| {
                asset.name.ends_with("-setup.exe")
                    && is_valid_fork_download(&asset.browser_download_url)
            })
        })
        .ok_or_else(|| "instalador NSIS não encontrado no release do fork".to_owned())?;
    let notes = (release.html_url.starts_with(FORK_RELEASES_PREFIX)
        && !release.html_url.contains(char::is_whitespace))
    .then_some(release.html_url);
    Ok(Some(ForkUpdate {
        version: format_version(latest),
        notes,
        download_url: asset.browser_download_url.clone(),
        sha256: parse_sha256_digest(asset.digest.as_deref()),
    }))
}

pub fn download_and_install_blocking(
    download_url: &str,
    expected_sha256: Option<&str>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    if !is_valid_fork_download(download_url) {
        return Err("URL de download do fork não permitida".into());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("Muelle/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.to_string())?;
    let mut response = client
        .get(download_url)
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let total = response.content_length();
    let installer_path =
        std::env::temp_dir().join(format!("muelle-fork-update-{}.exe", std::process::id()));
    let mut file = std::fs::File::create(&installer_path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        file.write_all(chunk).map_err(|error| error.to_string())?;
        hasher.update(chunk);
        downloaded += read as u64;
        on_progress(downloaded, total);
    }
    file.flush().map_err(|error| error.to_string())?;
    drop(file);

    if let Some(expected) = expected_sha256 {
        let digest = hasher.finalize();
        let actual: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        if actual != expected {
            let _ = std::fs::remove_file(&installer_path);
            return Err("SHA-256 mismatch".into());
        }
    }

    Command::new(&installer_path)
        .arg("/S")
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_valid_fork_download, parse_sha256_digest, parse_version_tuple};

    #[test]
    fn parses_fork_and_semver_tags() {
        assert_eq!(parse_version_tuple("fork-0.1.40.2"), Some((0, 1, 40, 2)));
        assert_eq!(parse_version_tuple("fork-0.1.40.3"), Some((0, 1, 40, 3)));
        assert_eq!(parse_version_tuple("v0.1.41"), Some((0, 1, 41, 0)));
        assert!(parse_version_tuple("fork-0.1.40.3") > parse_version_tuple("fork-0.1.40.2"));
        assert_eq!(parse_version_tuple("invalid"), None);
        assert_eq!(parse_version_tuple("fork-1.2"), None);
        assert_eq!(parse_version_tuple("1.2.3.4.5"), None);
    }

    #[test]
    fn validates_fork_download_urls() {
        assert!(is_valid_fork_download(
            "https://github.com/daniloofrs/Muelle/releases/download/fork-0.1.40.3/Muelle_0.1.40_x64-setup.exe"
        ));
        assert!(!is_valid_fork_download(
            "https://evil.example.com/daniloofrs/Muelle/releases/download/fork-0.1.40.3/Muelle_0.1.40_x64-setup.exe"
        ));
        assert!(!is_valid_fork_download(
            "https://github.com/daniloofrs/Muelle/releases/download/fork-0.1.40.3/Muelle.zip"
        ));
        assert!(!is_valid_fork_download(
            "https://github.com/daniloofrs/Muelle/releases/download/fork-0.1.40.3/Muelle setup.exe"
        ));
    }

    #[test]
    fn parses_sha256_digests() {
        let hex = "0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_sha256_digest(Some(&format!("sha256:{hex}"))),
            Some(hex.to_ascii_lowercase())
        );
        assert_eq!(parse_sha256_digest(Some("sha256:short")), None);
        assert_eq!(parse_sha256_digest(Some("md5:0123")), None);
        assert_eq!(parse_sha256_digest(None), None);
    }
}
