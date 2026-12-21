//! Typed forward-compatible Visual Studio Marketplace Gallery API request/response DTOs shared
//! by `vsix` pin refresh and `dev compat` engine audits.
//!
//! # Forward-Compatibility & Fail-Closed Contract
//!
//! Microsoft's Marketplace API returns numerous optional metadata fields and may add new fields
//! over time. Response DTOs intentionally do **not** use `#[serde(deny_unknown_fields)]`, and
//! nullable arrays (`properties`, `files`) use `#[serde(default)]` +
//! `#[serde_as(as = "DefaultOnNull")]`. However, any missing required structural evidence
//! (`results`, `results[0].extensions`, `versions`, `version`, or
//! `Microsoft.VisualStudio.Code.Engine`) fails closed with [`VspError::IncompleteObservation`]
//! (exit `7`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, DefaultOnNull};

use crate::exit_codes::{VspError, VspResult};

/// Default Visual Studio Marketplace `extensionquery` API endpoint.
pub const DEFAULT_MARKETPLACE_API_URL: &str =
    "https://marketplace.visualstudio.com/_apis/public/gallery/extensionquery";

/// Default Open VSX Registry REST API base URL.
pub const DEFAULT_OPEN_VSX_API_URL: &str = "https://open-vsx.org/api";

/// Required `Accept` header for the Visual Studio Marketplace Gallery API v3.0 preview.
pub const MARKETPLACE_ACCEPT_HEADER: &str = "application/json;api-version=3.0-preview.1";

/// Marketplace asset type identifying the downloadable VSIX archive.
pub const ASSET_TYPE_VSIX_PACKAGE: &str = "Microsoft.VisualStudio.Services.VSIXPackage";

/// Marketplace asset type identifying the VSIX signature archive (`.sigzip`) verified by `vsce-sign`.
pub const ASSET_TYPE_VSIX_SIGNATURE: &str = "Microsoft.VisualStudio.Services.VsixSignature";

/// Marketplace asset type identifying the extension license text file.
pub const ASSET_TYPE_LICENSE: &str = "Microsoft.VisualStudio.Services.Content.License";

/// Marketplace version property key marking a pre-release build (`"true"`).
pub const PROPERTY_PRE_RELEASE: &str = "Microsoft.VisualStudio.Code.PreRelease";

/// Marketplace version property key declaring the required VS Code `engines.vscode` semver range.
pub const PROPERTY_ENGINE: &str = "Microsoft.VisualStudio.Code.Engine";

/// Marketplace version property key carrying a license link, when published.
pub const PROPERTY_LICENSE_LINK: &str = "Microsoft.VisualStudio.Services.Links.License";

/// Marketplace filter criterion type matching exact extension IDs (`publisher.name`).
pub const FILTER_TYPE_EXTENSION_NAME: u32 = 7;

/// Marketplace query flags used to fetch all versions with asset files and properties (`vsix`).
pub const FLAGS_VSIX_VERSIONS: u32 = 103;

/// Marketplace query flags used to fetch latest version + properties for `dev compat` batches.
pub const FLAGS_COMPAT_LATEST: u32 = 529;

/// Marketplace query flags used for `dev compat` fallback queries to locate stable version history.
pub const FLAGS_COMPAT_ALL_VERSIONS: u32 = 17;

/// Marketplace query flags used for `dev audit` batches: latest version + statistics + properties
/// + asset files (`0x200 | 0x100 | 0x10 | 0x02 | 0x01 = 787`).
pub const FLAGS_AUDIT_LATEST: u32 = 787;

/// Maximum Marketplace JSON response body read into memory (`64 MiB`).
pub const MAX_MARKETPLACE_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// Single criterion entry inside [`ExtensionQueryFilter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionQueryCriterion {
    /// Numeric Marketplace filter type (use [`FILTER_TYPE_EXTENSION_NAME`] = `7`).
    pub filter_type: u32,
    /// Filter target value (for example `"rust-lang.rust-analyzer"`).
    pub value: String,
}

impl ExtensionQueryCriterion {
    /// Constructs an exact extension-ID lookup criterion (`filterType = 7`).
    #[must_use]
    pub fn by_extension_id(id: impl Into<String>) -> Self {
        Self {
            filter_type: FILTER_TYPE_EXTENSION_NAME,
            value: id.into(),
        }
    }
}

/// Filter block inside [`ExtensionQueryRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionQueryFilter {
    /// Lookup criteria evaluated by the Marketplace gallery service.
    pub criteria: Vec<ExtensionQueryCriterion>,
    /// 1-based page number.
    pub page_number: u32,
    /// Maximum number of extension records requested per page.
    pub page_size: u32,
}

/// Typed request body posted to the Visual Studio Marketplace `extensionquery` API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionQueryRequest {
    /// Query filters (normally one filter containing one or more extension-ID criteria).
    pub filters: Vec<ExtensionQueryFilter>,
    /// Asset types requested in version `files[]` lists.
    pub asset_types: Vec<String>,
    /// Bitmask controlling which metadata sections Marketplace returns.
    pub flags: u32,
}

impl ExtensionQueryRequest {
    /// Builds the single-extension VSIX version query used by `vsix` (`flags = 103`,
    /// `assetTypes = [VSIXPackage]`).
    #[must_use]
    pub fn for_vsix_versions(ext_id: &str) -> Self {
        Self {
            filters: vec![ExtensionQueryFilter {
                criteria: vec![ExtensionQueryCriterion::by_extension_id(ext_id)],
                page_number: 1,
                page_size: 1,
            }],
            asset_types: vec![ASSET_TYPE_VSIX_PACKAGE.to_string()],
            flags: FLAGS_VSIX_VERSIONS,
        }
    }

    /// Builds a batch compatibility query for `dev compat` with explicit `flags`
    /// ([`FLAGS_COMPAT_LATEST`] or [`FLAGS_COMPAT_ALL_VERSIONS`]).
    #[must_use]
    pub fn for_compat_batch(ids: &[String], flags: u32) -> Self {
        let criteria = ids
            .iter()
            .map(|id| ExtensionQueryCriterion::by_extension_id(id.clone()))
            .collect();
        Self {
            filters: vec![ExtensionQueryFilter {
                criteria,
                page_number: 1,
                page_size: 100,
            }],
            asset_types: Vec::new(),
            flags,
        }
    }

    /// Builds a batch audit query for `dev audit` using [`FLAGS_AUDIT_LATEST`], requesting
    /// latest version metadata, install statistics, publisher verification, and license/signature
    /// asset links.
    #[must_use]
    pub fn for_audit_batch(ids: &[String]) -> Self {
        let criteria = ids
            .iter()
            .map(|id| ExtensionQueryCriterion::by_extension_id(id.clone()))
            .collect();
        Self {
            filters: vec![ExtensionQueryFilter {
                criteria,
                page_number: 1,
                page_size: 100,
            }],
            asset_types: vec![
                ASSET_TYPE_VSIX_PACKAGE.to_string(),
                ASSET_TYPE_VSIX_SIGNATURE.to_string(),
                ASSET_TYPE_LICENSE.to_string(),
            ],
            flags: FLAGS_AUDIT_LATEST,
        }
    }
}

/// Forward-compatible top-level response returned by Marketplace `extensionquery`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionQueryResponse {
    /// Result buckets; `None` indicates a malformed/incomplete Marketplace response (exit `7`).
    #[serde(default)]
    pub results: Option<Vec<ExtensionQueryResult>>,
}

impl ExtensionQueryResponse {
    /// Returns the `results[0].extensions` slice, failing closed with
    /// [`VspError::IncompleteObservation`] (exit `7`) if `results` or `extensions` is missing.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::IncompleteObservation`] (exit `7`) when `results`, `results[0]`, or
    /// `results[0].extensions` is absent.
    pub fn first_result_extensions(&self) -> VspResult<&[MarketplaceExtension]> {
        let results = self.results.as_deref().ok_or_else(|| {
            VspError::IncompleteObservation(
                "Marketplace API response missing results array".to_string(),
            )
        })?;
        let first = results.first().ok_or_else(|| {
            VspError::IncompleteObservation(
                "Marketplace API response has no results[0].extensions array (verification incomplete)"
                    .to_string(),
            )
        })?;
        first.extensions.as_deref().ok_or_else(|| {
            VspError::IncompleteObservation(
                "Marketplace API response has no results[0].extensions array (verification incomplete)"
                    .to_string(),
            )
        })
    }

    /// Returns `results[0].extensions[0].versions` for single-extension queries, failing closed
    /// with [`VspError::IncompleteObservation`] (exit `7`) if the versions array is absent.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::IncompleteObservation`] (exit `7`) when any required parent container
    /// or `versions` array is absent.
    pub fn first_extension_versions(&self, ext_id: &str) -> VspResult<&[MarketplaceVersion]> {
        let extensions = self.first_result_extensions().map_err(|_| {
            VspError::IncompleteObservation(format!(
                "Marketplace response missing versions array for '{ext_id}'"
            ))
        })?;
        let first_ext = extensions.first().ok_or_else(|| {
            VspError::IncompleteObservation(format!(
                "Marketplace response missing versions array for '{ext_id}'"
            ))
        })?;
        first_ext.versions.as_deref().ok_or_else(|| {
            VspError::IncompleteObservation(format!(
                "Marketplace response missing versions array for '{ext_id}'"
            ))
        })
    }

    /// Looks up an extension by case-insensitive `publisher.extensionName` in
    /// `results[0].extensions`.
    ///
    /// # Errors
    ///
    /// Returns [`VspError::IncompleteObservation`] (exit `7`) if `results[0].extensions` is missing.
    pub fn find_extension(&self, ext_id: &str) -> VspResult<Option<&MarketplaceExtension>> {
        let extensions = self.first_result_extensions()?;
        Ok(extensions.iter().find(|ext| ext.matches_id(ext_id)))
    }
}

/// Single result page inside [`ExtensionQueryResponse::results`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionQueryResult {
    /// Extensions returned for this filter; `None` signals missing structure (exit `7`).
    #[serde(default)]
    pub extensions: Option<Vec<MarketplaceExtension>>,
}

/// Publisher object nested under [`MarketplaceExtension`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePublisher {
    /// Marketplace publisher identifier (e.g. `"rust-lang"`).
    #[serde(default)]
    pub publisher_name: String,
    /// Human-readable publisher display name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Publisher domain claimed in Marketplace metadata.
    #[serde(default)]
    pub domain: Option<String>,
    /// Whether Microsoft has verified domain ownership for this publisher.
    #[serde(default)]
    pub is_domain_verified: Option<bool>,
}

/// Numeric statistic entry inside [`MarketplaceExtension::statistics`] (e.g. `"install"`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceStatistic {
    /// Statistic key name (such as `"install"`, `"updateCount"`, or `"averagerating"`).
    #[serde(default)]
    pub statistic_name: String,
    /// Numeric value reported by Marketplace.
    pub value: serde_json::Number,
}

/// Forward-compatible extension record returned by Marketplace `extensionquery`.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceExtension {
    /// Publisher metadata carrying `publisherName` and domain verification status.
    #[serde(default)]
    pub publisher: Option<MarketplacePublisher>,
    /// Extension name (suffix after `.`).
    #[serde(default)]
    pub extension_name: Option<String>,
    /// Available extension versions; `None` signals missing structure.
    #[serde(default)]
    pub versions: Option<Vec<MarketplaceVersion>>,
    /// Marketplace usage statistics (`install`, `updateCount`, etc.).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    pub statistics: Vec<MarketplaceStatistic>,
    /// RFC 3339 timestamp when the extension was last updated on Marketplace.
    #[serde(default)]
    pub last_updated: Option<String>,
    /// RFC 3339 initial release timestamp on Marketplace.
    #[serde(default)]
    pub release_date: Option<String>,
}

/// Selected version + `engines.vscode` metadata extracted for `vsp dev compat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedCompatVersion {
    /// Selected extension version string.
    pub version: String,
    /// Non-empty `Microsoft.VisualStudio.Code.Engine` semver range string.
    pub engine: String,
    /// `true` when only a pre-release version was available in this response.
    pub prerelease: bool,
}

impl MarketplaceExtension {
    /// Returns the combined `publisherName.extensionName` identifier when both fields are non-empty.
    #[must_use]
    pub fn full_id(&self) -> Option<String> {
        let publisher = self
            .publisher
            .as_ref()
            .map(|p| p.publisher_name.as_str())
            .filter(|s| !s.is_empty())?;
        let name = self.extension_name.as_deref().filter(|s| !s.is_empty())?;
        Some(format!("{publisher}.{name}"))
    }

    /// Returns `true` when this extension matches `ext_id` (`publisher.name`, ASCII
    /// case-insensitive).
    #[must_use]
    pub fn matches_id(&self, ext_id: &str) -> bool {
        let publisher = self
            .publisher
            .as_ref()
            .map_or("", |p| p.publisher_name.as_str());
        let name = self.extension_name.as_deref().unwrap_or("");
        format!("{publisher}.{name}").eq_ignore_ascii_case(ext_id)
    }

    /// Returns the reported `"install"` statistic rounded to a non-negative integer, when present.
    #[must_use]
    pub fn install_count(&self) -> Option<u64> {
        self.statistics
            .iter()
            .find(|s| s.statistic_name.eq_ignore_ascii_case("install"))
            .and_then(|s| {
                s.value.as_u64().or_else(|| {
                    s.value
                        .as_f64()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| {
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let n = v.round() as u64;
                            n
                        })
                })
            })
    }

    /// Returns whether the publisher is domain-verified on Visual Studio Marketplace, if reported.
    #[must_use]
    pub fn is_verified_publisher(&self) -> Option<bool> {
        self.publisher.as_ref().and_then(|p| p.is_domain_verified)
    }

    /// Returns the most recent release timestamp from `versions[0].last_updated` or `last_updated`.
    #[must_use]
    pub fn latest_release_date(&self) -> Option<&str> {
        self.versions
            .as_deref()
            .and_then(|vs| vs.first())
            .and_then(|v| v.last_updated.as_deref())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.last_updated
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                self.release_date
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    /// Selects the latest stable version (or newest pre-release fallback) and verifies that both
    /// `version` and non-empty `Microsoft.VisualStudio.Code.Engine` are present.
    ///
    /// Returns `Ok(None)` when `versions` is absent or empty (matching `NOT_FOUND` semantics in
    /// `dev_ops`).
    ///
    /// # Errors
    ///
    /// Returns [`VspError::IncompleteObservation`] (exit `7`) if the selected version entry lacks
    /// a `version` string or a non-empty `Microsoft.VisualStudio.Code.Engine` property.
    pub fn pick_compat_version(&self, ext_id: &str) -> VspResult<Option<SelectedCompatVersion>> {
        let Some(versions) = self.versions.as_deref() else {
            return Ok(None);
        };
        let Some(first) = versions.first() else {
            return Ok(None);
        };
        let (chosen, prerelease) = match versions.iter().find(|v| !v.is_prerelease()) {
            Some(stable) => (stable, false),
            None => (first, true),
        };
        let version = chosen
            .version
            .as_deref()
            .ok_or_else(|| {
                VspError::IncompleteObservation(format!(
                    "compat: verification unavailable for '{ext_id}' (version entry has no version string)"
                ))
            })?
            .to_string();
        let engine = chosen
            .engine_range()
            .ok_or_else(|| {
                VspError::IncompleteObservation(format!(
                    "compat: verification unavailable for '{ext_id}' (version {version} has no {PROPERTY_ENGINE} property)"
                ))
            })?
            .to_string();
        Ok(Some(SelectedCompatVersion {
            version,
            engine,
            prerelease,
        }))
    }
}

/// Forward-compatible version entry inside [`MarketplaceExtension::versions`].
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceVersion {
    /// Extension version string (e.g. `"1.2.3"`).
    #[serde(default)]
    pub version: Option<String>,
    /// RFC 3339 timestamp when this specific version was published/updated.
    #[serde(default)]
    pub last_updated: Option<String>,
    /// Optional Marketplace target platform (e.g. `"darwin-arm64"`, `"universal"`, or omitted).
    #[serde(default)]
    pub target_platform: Option<String>,
    /// Key-value metadata properties (tolerates omitted or explicit JSON `null`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    pub properties: Vec<MarketplaceProperty>,
    /// Downloadable asset descriptors (tolerates omitted or explicit JSON `null`).
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    pub files: Vec<MarketplaceAssetFile>,
}

impl MarketplaceVersion {
    /// Returns `true` when `Microsoft.VisualStudio.Code.PreRelease == "true"`.
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        self.properties
            .iter()
            .any(|p| p.key == PROPERTY_PRE_RELEASE && p.value.as_deref() == Some("true"))
    }

    /// Returns the non-empty `Microsoft.VisualStudio.Code.Engine` range value, if present.
    #[must_use]
    pub fn engine_range(&self) -> Option<&str> {
        self.properties
            .iter()
            .find(|p| p.key == PROPERTY_ENGINE)
            .and_then(|p| p.value.as_deref())
            .filter(|range| !range.trim().is_empty())
    }

    /// Returns the trimmed non-empty `VSIXPackage` download URL from `files[]`, if present.
    #[must_use]
    pub fn vsix_package_url(&self) -> Option<&str> {
        self.files
            .iter()
            .find(|f| f.asset_type == ASSET_TYPE_VSIX_PACKAGE)
            .and_then(|f| f.source.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the trimmed non-empty `VsixSignature` archive download URL from `files[]`, if present.
    #[must_use]
    pub fn vsix_signature_url(&self) -> Option<&str> {
        self.files
            .iter()
            .find(|f| f.asset_type == ASSET_TYPE_VSIX_SIGNATURE)
            .and_then(|f| f.source.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the trimmed non-empty license asset or property link, if present.
    #[must_use]
    pub fn license_link(&self) -> Option<&str> {
        self.files
            .iter()
            .find(|f| f.asset_type == ASSET_TYPE_LICENSE)
            .and_then(|f| f.source.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.properties
                    .iter()
                    .find(|p| p.key == PROPERTY_LICENSE_LINK)
                    .and_then(|p| p.value.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    /// Returns the trimmed non-empty version string, if present.
    #[must_use]
    pub fn trimmed_version(&self) -> Option<&str> {
        self.version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the trimmed non-empty `targetPlatform` string, if present.
    #[must_use]
    pub fn trimmed_target_platform(&self) -> Option<&str> {
        self.target_platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// Key-value property entry inside [`MarketplaceVersion::properties`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceProperty {
    /// Property key (for example [`PROPERTY_ENGINE`] or [`PROPERTY_PRE_RELEASE`]).
    #[serde(default)]
    pub key: String,
    /// Optional property value (`Option<String>` tolerates explicit JSON `null`).
    #[serde(default)]
    pub value: Option<String>,
}

/// Asset file descriptor inside [`MarketplaceVersion::files`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceAssetFile {
    /// Asset type identifier (for example [`ASSET_TYPE_VSIX_PACKAGE`]).
    #[serde(default)]
    pub asset_type: String,
    /// Download source URL (`Option<String>` tolerates explicit JSON `null`).
    #[serde(default)]
    pub source: Option<String>,
}

/// Executes a typed Visual Studio Marketplace `extensionquery` HTTP POST request, reading up to
/// [`MAX_MARKETPLACE_RESPONSE_BYTES`] (`64 MiB`) and verifying that `results` is present.
///
/// # Errors
///
/// Returns [`VspError::IncompleteObservation`] (exit `7`) if the HTTP request fails, the body is
/// malformed JSON, or the top-level `results` array is absent.
pub fn post_extension_query(
    agent: &ureq::Agent,
    api_url: &str,
    request: &ExtensionQueryRequest,
    context: &str,
) -> VspResult<ExtensionQueryResponse> {
    let mut resp = agent
        .post(api_url)
        .header("Content-Type", "application/json")
        .header("Accept", MARKETPLACE_ACCEPT_HEADER)
        .send_json(request)
        .map_err(|err| {
            VspError::IncompleteObservation(format!(
                "Marketplace API request failed for {context}: {err}"
            ))
        })?;

    let parsed: ExtensionQueryResponse = resp
        .body_mut()
        .with_config()
        .limit(MAX_MARKETPLACE_RESPONSE_BYTES)
        .read_json()
        .map_err(|err| {
            VspError::IncompleteObservation(format!(
                "malformed Marketplace JSON for {context}: {err}"
            ))
        })?;

    if parsed.results.is_none() {
        return Err(VspError::IncompleteObservation(format!(
            "Marketplace API response missing results array for {context}"
        )));
    }

    Ok(parsed)
}

/// Forward-compatible response returned by the Open VSX `/api/<namespace>/<name>` endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenVsxExtensionResponse {
    /// Publisher namespace on Open VSX.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Extension name on Open VSX.
    #[serde(default)]
    pub name: Option<String>,
    /// Latest extension version published on Open VSX.
    #[serde(default)]
    pub version: Option<String>,
    /// RFC 3339 publication timestamp of the latest Open VSX release.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// SPDX license string reported by Open VSX (for example `"MIT"` or `"Apache-2.0"`).
    #[serde(default)]
    pub license: Option<String>,
    /// Total download count reported by Open VSX.
    #[serde(default)]
    pub download_count: Option<u64>,
    /// Whether the Open VSX publisher namespace is verified.
    #[serde(default)]
    pub verified: Option<bool>,
    /// Open VSX namespace access mode (`"restricted"` indicates a claimed/verified namespace).
    #[serde(default)]
    pub namespace_access: Option<String>,
}

impl OpenVsxExtensionResponse {
    /// Returns `true` when Open VSX reports a verified/restricted publisher namespace.
    #[must_use]
    pub fn is_namespace_verified(&self) -> bool {
        self.verified == Some(true)
            || self
                .namespace_access
                .as_deref()
                .is_some_and(|access| access.eq_ignore_ascii_case("restricted"))
    }
}

/// Queries the Open VSX Registry REST API (`/api/<publisher>/<name>`) for a single extension.
///
/// Returns `Ok(None)` when the registry responds with HTTP `404` (extension absent on Open VSX).
/// Any transport failure, timeout, non-2xx/non-404 status, or malformed JSON body fails closed
/// with [`VspError::IncompleteObservation`] (exit `7`).
///
/// # Errors
///
/// Returns [`VspError::UsageOrConfig`] if `ext_id` lacks a `publisher.name` separator, or
/// [`VspError::IncompleteObservation`] (exit `7`) if the Open VSX registry is unreachable or
/// returns malformed JSON.
pub fn fetch_open_vsx_extension(
    agent: &ureq::Agent,
    api_base_url: &str,
    ext_id: &str,
) -> VspResult<Option<OpenVsxExtensionResponse>> {
    let Some((publisher, name)) = ext_id.split_once('.') else {
        return Err(VspError::UsageOrConfig(format!(
            "invalid extension id '{ext_id}' (expected publisher.name)"
        )));
    };
    let base = api_base_url.trim_end_matches('/');
    let url = format!("{base}/{publisher}/{name}");
    let mut resp = match agent.get(&url).call() {
        Ok(resp) => resp,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(err) => {
            return Err(VspError::IncompleteObservation(format!(
                "Open VSX API request failed for '{ext_id}': {err}"
            )));
        }
    };
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(VspError::IncompleteObservation(format!(
            "Open VSX API returned HTTP {status} for '{ext_id}'"
        )));
    }
    let parsed: OpenVsxExtensionResponse = resp
        .body_mut()
        .with_config()
        .limit(MAX_MARKETPLACE_RESPONSE_BYTES)
        .read_json()
        .map_err(|err| {
            VspError::IncompleteObservation(format!(
                "malformed Open VSX JSON for '{ext_id}': {err}"
            ))
        })?;
    Ok(Some(parsed))
}

/// Canonical upstream extension registry identifier recorded during pinning and auditing.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum RegistrySource {
    /// Microsoft Visual Studio Marketplace (`marketplace.visualstudio.com`).
    Marketplace,
    /// Eclipse Open VSX Registry (`open-vsx.org`).
    OpenVsx,
}

impl RegistrySource {
    /// Returns the canonical kebab-case wire string (`"marketplace"` or `"open-vsx"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Marketplace => "marketplace",
            Self::OpenVsx => "open-vsx",
        }
    }
}

/// Outcome of evaluating registry preference across Visual Studio Marketplace and Open VSX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RegistryPreferenceDecision {
    /// Selected registry source, or `None` when the extension was unavailable on both registries.
    pub selected: Option<RegistrySource>,
    /// Human-readable justification for the registry selection.
    pub reason: String,
}

/// Applies the registry preference rule when an extension is observed on one or both registries:
///
/// - When available on both Visual Studio Marketplace and Open VSX, selects
///   [`RegistrySource::Marketplace`] unless `prefer_open_vsx_when_verified` is `true` **and**
///   `open_vsx_namespace_verified` is `true`. An unverified Open VSX namespace NEVER overrides
///   Visual Studio Marketplace.
/// - When available only on Visual Studio Marketplace, selects [`RegistrySource::Marketplace`].
/// - When available only on Open VSX, selects [`RegistrySource::OpenVsx`] only when its namespace
///   is verified (or discloses unverified Open VSX-only availability).
#[must_use]
pub fn select_preferred_registry(
    marketplace_available: bool,
    open_vsx_available: bool,
    open_vsx_namespace_verified: bool,
    prefer_open_vsx_when_verified: bool,
) -> RegistryPreferenceDecision {
    match (marketplace_available, open_vsx_available) {
        (true, true) => {
            if prefer_open_vsx_when_verified && open_vsx_namespace_verified {
                RegistryPreferenceDecision {
                    selected: Some(RegistrySource::OpenVsx),
                    reason: "available on both registries; Open VSX selected because publisher namespace is verified".to_string(),
                }
            } else if open_vsx_namespace_verified {
                RegistryPreferenceDecision {
                    selected: Some(RegistrySource::Marketplace),
                    reason: "available on both registries; Visual Studio Marketplace selected as primary default".to_string(),
                }
            } else {
                RegistryPreferenceDecision {
                    selected: Some(RegistrySource::Marketplace),
                    reason: "available on both registries; Visual Studio Marketplace required because Open VSX namespace is unverified".to_string(),
                }
            }
        }
        (true, false) => RegistryPreferenceDecision {
            selected: Some(RegistrySource::Marketplace),
            reason: "available only on Visual Studio Marketplace".to_string(),
        },
        (false, true) => {
            if open_vsx_namespace_verified {
                RegistryPreferenceDecision {
                    selected: Some(RegistrySource::OpenVsx),
                    reason: "available only on Open VSX (verified publisher namespace)".to_string(),
                }
            } else {
                RegistryPreferenceDecision {
                    selected: Some(RegistrySource::OpenVsx),
                    reason:
                        "available only on Open VSX (warning: publisher namespace is unverified)"
                            .to_string(),
                }
            }
        }
        (false, false) => RegistryPreferenceDecision {
            selected: None,
            reason: "unavailable on both Visual Studio Marketplace and Open VSX".to_string(),
        },
    }
}
