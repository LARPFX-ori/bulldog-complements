//! Privacy-preserving, opt-in release update checker for **Bulldog Complements**
//! (`AGENTS.md` §0, Rule 10).
//!
//! - Zero additional crate dependencies and `#![forbid(unsafe_code)]`.
//! - Queries the public GitHub Releases API only when explicitly triggered by the user
//!   (never runs silently inside OpenFX plug-ins loaded by an NLE).
//! - Sends no personal data, tokens, or telemetry — only a versioned `User-Agent` and
//!   `Accept: application/vnd.github+json`.
//! - Strictly validates repository slugs, response byte limits, SemVer strings, and
//!   `https://github.com/` release URLs.

use core::cmp::Ordering;
use core::fmt;
use std::process::Command;

use crate::error::{CoreError, CoreResult};

/// Default upstream GitHub repository checked for new releases.
pub const DEFAULT_UPDATE_REPO: &str = "LARPFX-ori/bulldog-complements";

/// Current compiled package version (`CARGO_PKG_VERSION`).
pub const CURRENT_PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Maximum GitHub Releases JSON payload accepted by the parser (256 KiB, §0.4).
pub const MAX_RELEASE_JSON_BYTES: usize = 256 * 1024;

/// Maximum network wait time in seconds for a single update check.
pub const UPDATE_TIMEOUT_SECS: u32 = 8;

/// Maximum length of the human-readable release notes summary excerpt.
const MAX_SUMMARY_CHARS: usize = 320;

/// Parsed Semantic Versioning 2.0.0 identifier (`major.minor.patch[-prerelease]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre_release: Option<String>,
}

impl SemVer {
    /// Parses a SemVer string such as `"0.1.0"`, `"v0.2.1"`, or `"v1.0.0-rc.1+build.4"`.
    pub fn parse(input: &str) -> CoreResult<Self> {
        let trimmed = input.trim();
        let no_prefix = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        // Strip optional `+build` metadata per SemVer 2.0.0.
        let without_build = no_prefix
            .split_once('+')
            .map(|(head, _)| head)
            .unwrap_or(no_prefix);
        let (core_part, pre_release) = match without_build.split_once('-') {
            Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_owned())),
            Some((c, _)) => {
                return Err(CoreError::InvalidParameter(format!(
                    "empty pre-release identifier in version '{input}' (core '{c}')"
                )));
            }
            None => (without_build, None),
        };

        let mut parts = core_part.split('.');
        let major_s = parts
            .next()
            .ok_or_else(|| CoreError::InvalidParameter(format!("invalid version '{input}'")))?;
        let minor_s = parts
            .next()
            .ok_or_else(|| CoreError::InvalidParameter(format!("invalid version '{input}'")))?;
        let patch_s = parts
            .next()
            .ok_or_else(|| CoreError::InvalidParameter(format!("invalid version '{input}'")))?;
        if parts.next().is_some() {
            return Err(CoreError::InvalidParameter(format!(
                "too many numeric components in version '{input}'"
            )));
        }

        let major = major_s.parse::<u64>().map_err(|_| {
            CoreError::InvalidParameter(format!("invalid major version in '{input}'"))
        })?;
        let minor = minor_s.parse::<u64>().map_err(|_| {
            CoreError::InvalidParameter(format!("invalid minor version in '{input}'"))
        })?;
        let patch = patch_s.parse::<u64>().map_err(|_| {
            CoreError::InvalidParameter(format!("invalid patch version in '{input}'"))
        })?;

        Ok(Self {
            major,
            minor,
            patch,
            pre_release,
        })
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre_release {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.pre_release, &other.pre_release) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Metadata parsed from a published GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Git tag name (e.g. `"v0.2.0"`).
    pub tag_name: String,
    /// Parsed semantic version of [`Self::tag_name`].
    pub version: SemVer,
    /// Human-readable release title.
    pub name: String,
    /// Validated `https://github.com/...` release page URL.
    pub html_url: String,
    /// ISO-8601 publication timestamp (if provided by GitHub).
    pub published_at: String,
    /// Bounded, single-paragraph/short excerpt of the release notes.
    pub notes_summary: String,
}

/// Result of comparing the locally running version against the latest published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Local version matches the latest published release.
    UpToDate {
        current: SemVer,
        latest: ReleaseInfo,
    },
    /// A newer version is published upstream.
    UpdateAvailable {
        current: SemVer,
        latest: ReleaseInfo,
    },
    /// Local build is newer than the latest published release (e.g. `main` development build).
    AheadOfLatest {
        current: SemVer,
        latest: ReleaseInfo,
    },
}

impl UpdateStatus {
    /// Returns `true` when a strictly newer upstream release is available.
    #[must_use]
    pub const fn is_update_available(&self) -> bool {
        matches!(self, Self::UpdateAvailable { .. })
    }

    /// Returns the locally running parsed version.
    #[must_use]
    pub const fn current(&self) -> &SemVer {
        match self {
            Self::UpToDate { current, .. }
            | Self::UpdateAvailable { current, .. }
            | Self::AheadOfLatest { current, .. } => current,
        }
    }

    /// Returns metadata for the latest published upstream release.
    #[must_use]
    pub const fn latest(&self) -> &ReleaseInfo {
        match self {
            Self::UpToDate { latest, .. }
            | Self::UpdateAvailable { latest, .. }
            | Self::AheadOfLatest { latest, .. } => latest,
        }
    }

    /// Concise, user-friendly status summary suitable for UI banners and CLI output.
    #[must_use]
    pub fn summary_line(&self) -> String {
        match self {
            Self::UpToDate { current, latest } => {
                format!("Up to date (v{current}, latest {})", latest.tag_name)
            }
            Self::UpdateAvailable { current, latest } => format!(
                "Update available: {} (current v{current}) — {}",
                latest.tag_name, latest.html_url
            ),
            Self::AheadOfLatest { current, latest } => format!(
                "Development build v{current} is ahead of latest release {}",
                latest.tag_name
            ),
        }
    }
}

/// Strictly validates a GitHub `owner/repo` slug against safe ASCII identifier characters.
pub fn validate_repo_slug(repo: &str) -> CoreResult<(&str, &str)> {
    let trimmed = repo.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return Err(CoreError::InvalidParameter(format!(
            "invalid GitHub repo slug '{repo}' (expected owner/name)"
        )));
    };
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && !s.contains("..")
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err(CoreError::InvalidParameter(format!(
            "unsafe characters in GitHub repo slug '{repo}'"
        )));
    }
    Ok((owner, name))
}

/// Builds the validated GitHub Releases API URL for `owner/name`.
pub fn releases_latest_api_url(repo: &str) -> CoreResult<String> {
    let (owner, name) = validate_repo_slug(repo)?;
    Ok(format!(
        "https://api.github.com/repos/{owner}/{name}/releases/latest"
    ))
}

/// Validates that a URL is a safe HTTPS GitHub URL before exposing or opening it.
#[must_use]
pub fn is_safe_github_release_url(url: &str) -> bool {
    url.starts_with("https://github.com/")
        && url.len() <= 512
        && url.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`' | b'|' | b'&' | b';')
        })
}

/// Compares `current_version` against a parsed [`ReleaseInfo`].
pub fn compare_release(current_version: &str, release: ReleaseInfo) -> CoreResult<UpdateStatus> {
    let current = SemVer::parse(current_version)?;
    let status = match current.cmp(&release.version) {
        Ordering::Less => UpdateStatus::UpdateAvailable {
            current,
            latest: release,
        },
        Ordering::Equal => UpdateStatus::UpToDate {
            current,
            latest: release,
        },
        Ordering::Greater => UpdateStatus::AheadOfLatest {
            current,
            latest: release,
        },
    };
    Ok(status)
}

/// Parses a GitHub `/releases/latest` JSON payload safely without external crates or panics.
pub fn parse_github_release_json(json: &str) -> CoreResult<ReleaseInfo> {
    if json.len() > MAX_RELEASE_JSON_BYTES {
        return Err(CoreError::InvalidParameter(format!(
            "release payload size {} exceeds limit {MAX_RELEASE_JSON_BYTES}",
            json.len()
        )));
    }
    let bytes = json.as_bytes();
    let mut idx = 0usize;
    skip_ws(bytes, &mut idx);
    if bytes.get(idx) != Some(&b'{') {
        return Err(CoreError::InvalidParameter(
            "release response is not a JSON object".to_owned(),
        ));
    }
    idx += 1;

    let mut tag_name: Option<String> = None;
    let mut name: Option<String> = None;
    let mut html_url: Option<String> = None;
    let mut published_at = String::new();
    let mut body = String::new();
    let mut api_message: Option<String> = None;

    loop {
        skip_ws(bytes, &mut idx);
        match bytes.get(idx) {
            Some(&b'}') => break,
            Some(&b'"') => {
                let key = parse_json_string(bytes, &mut idx)?;
                skip_ws(bytes, &mut idx);
                if bytes.get(idx) != Some(&b':') {
                    return Err(CoreError::InvalidParameter(
                        "expected ':' in release JSON object".to_owned(),
                    ));
                }
                idx += 1;
                skip_ws(bytes, &mut idx);

                match key.as_str() {
                    "tag_name" if bytes.get(idx) == Some(&b'"') => {
                        tag_name = Some(parse_json_string(bytes, &mut idx)?);
                    }
                    "name" if bytes.get(idx) == Some(&b'"') => {
                        name = Some(parse_json_string(bytes, &mut idx)?);
                    }
                    "html_url" if bytes.get(idx) == Some(&b'"') => {
                        html_url = Some(parse_json_string(bytes, &mut idx)?);
                    }
                    "published_at" if bytes.get(idx) == Some(&b'"') => {
                        published_at = parse_json_string(bytes, &mut idx)?;
                    }
                    "body" if bytes.get(idx) == Some(&b'"') => {
                        body = parse_json_string(bytes, &mut idx)?;
                    }
                    "message" if bytes.get(idx) == Some(&b'"') => {
                        api_message = Some(parse_json_string(bytes, &mut idx)?);
                    }
                    _ => {
                        skip_json_value(bytes, &mut idx)?;
                    }
                }

                skip_ws(bytes, &mut idx);
                if bytes.get(idx) == Some(&b',') {
                    idx += 1;
                }
            }
            _ => {
                return Err(CoreError::InvalidParameter(
                    "malformed release JSON object".to_owned(),
                ));
            }
        }
    }

    let Some(tag) = tag_name.filter(|s| !s.trim().is_empty()) else {
        if let Some(msg) = api_message {
            if msg.eq_ignore_ascii_case("Not Found") {
                return Err(CoreError::InvalidParameter(
                    "no published GitHub release found yet".to_owned(),
                ));
            }
            return Err(CoreError::Internal(format!("GitHub API error: {msg}")));
        }
        return Err(CoreError::InvalidParameter(
            "release JSON missing required 'tag_name'".to_owned(),
        ));
    };

    let version = SemVer::parse(&tag)?;
    let url = html_url.unwrap_or_default();
    if !is_safe_github_release_url(&url) {
        return Err(CoreError::InvalidParameter(format!(
            "release JSON contains invalid or non-GitHub html_url '{url}'"
        )));
    }

    let display_name = name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| tag.clone());

    Ok(ReleaseInfo {
        tag_name: tag,
        version,
        name: display_name,
        html_url: url,
        published_at,
        notes_summary: summarize_release_body(&body),
    })
}

/// Checks GitHub Releases for a newer version of `repo` compared to `current_version`.
///
/// Uses the operating system's native `curl` binary over HTTPS with strict timeouts and
/// response-size caps so zero extra TLS/HTTP dependencies or telemetry are introduced.
pub fn check_for_updates(repo: &str, current_version: &str) -> CoreResult<UpdateStatus> {
    let url = releases_latest_api_url(repo)?;
    let current_semver = SemVer::parse(current_version)?;
    let user_agent = format!("Bulldog-Complements/{current_semver}");
    let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };

    let output = Command::new(curl_bin)
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            &UPDATE_TIMEOUT_SECS.to_string(),
            "--max-filesize",
            &MAX_RELEASE_JSON_BYTES.to_string(),
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {user_agent}"),
            &url,
        ])
        .output()
        .map_err(|err| {
            CoreError::Internal(format!(
                "update check unavailable (could not invoke '{curl_bin}'): {err}"
            ))
        })?;

    if output.stdout.len() > MAX_RELEASE_JSON_BYTES {
        return Err(CoreError::InvalidParameter(format!(
            "update response size {} exceeds safety cap {MAX_RELEASE_JSON_BYTES}",
            output.stdout.len()
        )));
    }

    let body = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() && body.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CoreError::Internal(format!(
            "update check failed: {}",
            stderr.trim()
        )));
    }

    let release = parse_github_release_json(&body)?;
    compare_release(current_version, release)
}

/// Convenience wrapper checking the official **Bulldog Complements** repository against
/// the currently compiled package version.
pub fn check_default_updates() -> CoreResult<UpdateStatus> {
    check_for_updates(DEFAULT_UPDATE_REPO, CURRENT_PACKAGE_VERSION)
}

/// Opens a validated `https://github.com/...` release URL in the user's default browser.
pub fn open_release_url(url: &str) -> CoreResult<()> {
    if !is_safe_github_release_url(url) {
        return Err(CoreError::InvalidParameter(format!(
            "refusing to open non-GitHub or unsafe URL '{url}'"
        )));
    }
    let spawn_res = if cfg!(target_os = "windows") {
        Command::new("explorer.exe").arg(url).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    spawn_res
        .map(|_| ())
        .map_err(|err| CoreError::Internal(format!("failed to open release URL in browser: {err}")))
}

fn summarize_release_body(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let cleaned = line.trim().trim_start_matches('#').trim();
        if cleaned.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(" | ");
        }
        for ch in cleaned.chars() {
            if out.chars().count() >= MAX_SUMMARY_CHARS {
                out.push_str("...");
                return out;
            }
            out.push(ch);
        }
    }
    out
}

fn skip_ws(bytes: &[u8], idx: &mut usize) {
    while let Some(&b) = bytes.get(*idx) {
        if b.is_ascii_whitespace() {
            *idx += 1;
        } else {
            break;
        }
    }
}

fn parse_json_string(bytes: &[u8], idx: &mut usize) -> CoreResult<String> {
    if bytes.get(*idx) != Some(&b'"') {
        return Err(CoreError::InvalidParameter(
            "expected '\"' starting JSON string".to_owned(),
        ));
    }
    *idx += 1;
    let mut out = String::new();
    while let Some(&b) = bytes.get(*idx) {
        *idx += 1;
        match b {
            b'"' => return Ok(out),
            b'\\' => {
                let Some(&esc) = bytes.get(*idx) else {
                    return Err(CoreError::InvalidParameter(
                        "unterminated JSON escape sequence".to_owned(),
                    ));
                };
                *idx += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'u' => {
                        let hex_slice =
                            bytes.get(*idx..idx.saturating_add(4)).ok_or_else(|| {
                                CoreError::InvalidParameter("truncated \\u escape".to_owned())
                            })?;
                        *idx = idx.saturating_add(4);
                        if let Ok(hex_str) = std::str::from_utf8(hex_slice) {
                            if let Ok(code) = u32::from_str_radix(hex_str, 16) {
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                }
                            }
                        }
                    }
                    other => out.push(other as char),
                }
            }
            other if other < 0x80 => out.push(other as char),
            _ => {
                // Collect multi-byte UTF-8 sequence starting at (*idx - 1).
                let start = idx.saturating_sub(1);
                let mut end = *idx;
                while let Some(&cont) = bytes.get(end) {
                    if (cont & 0xC0) == 0x80 {
                        end += 1;
                    } else {
                        break;
                    }
                }
                if let Some(utf8_bytes) = bytes.get(start..end) {
                    out.push_str(&String::from_utf8_lossy(utf8_bytes));
                }
                *idx = end;
            }
        }
    }
    Err(CoreError::InvalidParameter(
        "unterminated JSON string".to_owned(),
    ))
}

fn skip_json_value(bytes: &[u8], idx: &mut usize) -> CoreResult<()> {
    skip_ws(bytes, idx);
    let Some(&b) = bytes.get(*idx) else {
        return Err(CoreError::InvalidParameter(
            "unexpected EOF in JSON value".to_owned(),
        ));
    };
    match b {
        b'"' => {
            let _ = parse_json_string(bytes, idx)?;
            Ok(())
        }
        b'{' | b'[' => {
            let mut depth = 0usize;
            while let Some(&cur) = bytes.get(*idx) {
                match cur {
                    b'"' => {
                        let _ = parse_json_string(bytes, idx)?;
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        *idx += 1;
                    }
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        *idx += 1;
                        if depth == 0 {
                            return Ok(());
                        }
                    }
                    _ => *idx += 1,
                }
            }
            Err(CoreError::InvalidParameter(
                "unterminated nested JSON container".to_owned(),
            ))
        }
        _ => {
            while let Some(&cur) = bytes.get(*idx) {
                if matches!(cur, b',' | b'}' | b']') || cur.is_ascii_whitespace() {
                    break;
                }
                *idx += 1;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering_follow_semver_2() {
        let v010 = SemVer::parse("0.1.0").expect("0.1.0");
        let v020_rc1 = SemVer::parse("v0.2.0-rc.1").expect("rc.1");
        let v020_rc2 = SemVer::parse("v0.2.0-rc.2+meta").expect("rc.2");
        let v020 = SemVer::parse("v0.2.0").expect("0.2.0");
        let v100 = SemVer::parse("1.0.0").expect("1.0.0");

        assert!(v010 < v020_rc1);
        assert!(v020_rc1 < v020_rc2);
        assert!(v020_rc2 < v020);
        assert!(v020 < v100);
        assert_eq!(v020.to_string(), "0.2.0");

        assert!(SemVer::parse("").is_err());
        assert!(SemVer::parse("0.1").is_err());
        assert!(SemVer::parse("0.1.0.4").is_err());
        assert!(SemVer::parse("0.1.abc").is_err());
        assert!(SemVer::parse("0.1.0-").is_err());
    }

    #[test]
    fn github_release_json_parses_and_compares_all_states() {
        let sample = r###"{
            "url": "https://api.github.com/repos/LARPFX-ori/bulldog-complements/releases/1",
            "html_url": "https://github.com/LARPFX-ori/bulldog-complements/releases/tag/v0.2.0",
            "tag_name": "v0.2.0",
            "name": "Bulldog Complements v0.2.0",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-10T12:00:00Z",
            "assets": [{"name": "bundle.zip", "size": 12345}],
            "body": "## Highlights\r\n- 154 OpenFX plugins\r\n- Native Bulldog Studio"
        }"###;

        let info = parse_github_release_json(sample).expect("parse release");
        assert_eq!(info.tag_name, "v0.2.0");
        assert_eq!(info.version, SemVer::parse("0.2.0").expect("0.2.0"));
        assert!(info.notes_summary.contains("154 OpenFX plugins"));

        let avail = compare_release("0.1.0", info.clone()).expect("compare");
        assert!(avail.is_update_available());
        assert!(avail.summary_line().contains("Update available: v0.2.0"));

        let same = compare_release("0.2.0", info.clone()).expect("compare");
        assert!(matches!(same, UpdateStatus::UpToDate { .. }));
        assert!(!same.is_update_available());

        let ahead = compare_release("0.3.0", info).expect("compare");
        assert!(matches!(ahead, UpdateStatus::AheadOfLatest { .. }));
    }

    #[test]
    fn hostile_repo_slugs_and_urls_are_rejected() {
        assert!(validate_repo_slug("LARPFX-ori/bulldog-complements").is_ok());
        assert!(validate_repo_slug("../evil/repo").is_err());
        assert!(validate_repo_slug("owner/repo;rm -rf /").is_err());
        assert!(validate_repo_slug("no-slash").is_err());

        let bad_url = r#"{"tag_name":"v1.0.0","html_url":"https://evil.example/payload"}"#;
        assert!(parse_github_release_json(bad_url).is_err());

        let not_found = r#"{"message":"Not Found","documentation_url":"https://docs.github.com"}"#;
        let err = parse_github_release_json(not_found).expect_err("404 must fail cleanly");
        assert!(err.to_string().contains("no published GitHub release"));

        let huge = " ".repeat(MAX_RELEASE_JSON_BYTES + 16);
        assert!(parse_github_release_json(&huge).is_err());
    }
}
