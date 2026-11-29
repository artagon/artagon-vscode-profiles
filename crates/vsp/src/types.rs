//! Validated domain newtypes (`nutype` + thin wrappers), secret redaction (`secrecy` + URL
//! userinfo stripping), RFC 3339 timestamps (`time`), and Draft 2020-12 JSON Schema support
//! (`schemars` 1).
//!
//! All 17 validated newtypes enforce parse-don't-validate invariants while preserving exact
//! exit-code precedence:
//! - Security-boundary types ([`ProfileName`], [`SafeRelPath`], [`MarketplaceVsixUrl`],
//!   [`VsixDownloadUrl`]) map failures to [`VspError::SafetyRefusal`] (exit `5`) and NEVER
//!   derive `serde::Deserialize` directly so raw wire DTOs cannot collapse exit `5` into exit
//!   `1` or `4`.
//! - Configuration and identifier types map failures to [`VspError::UsageOrConfig`] (exit `4`).

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::str::FromStr;

use nutype::nutype;
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

pub use secrecy::{ExposeSecret, SecretString};

use crate::exit_codes::{ExitCode, VspError};
use crate::model::is_valid_module_id;
use crate::vscode::MAX_PROFILE_NAME_LEN;

/// Host suffixes of official Visual Studio Marketplace asset CDNs (each requires a non-empty
/// single-label or multi-label prefix without leading/trailing dots).
const MARKETPLACE_CDN_SUFFIXES: &[&str] = &[".gallery.vsassets.io", ".gallerycdn.vsassets.io"];

/// Maximum allowed byte length for a user-defined profile ID in `config.jsonc`.
pub const MAX_USER_PROFILE_ID_LEN: usize = 64;

/// Machine-readable error category returned when constructing a validated domain type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeErrorKind {
    /// Invalid Visual Studio Marketplace extension identifier (`publisher.name`).
    InvalidExtensionId,
    /// Invalid exact two-segment extension identifier (single `.`, no wildcards).
    InvalidExactExtensionId,
    /// Invalid lowercase Marketplace publisher identifier.
    InvalidPublisherId,
    /// Invalid pack or module identifier (`^[a-z0-9][a-z0-9-]*$`, or forbidden on-disk `"default"`).
    InvalidPackId,
    /// Invalid personal user-config profile identifier (`<= 64` bytes, non-`"default"`).
    InvalidUserProfileId,
    /// Unsafe VS Code profile name (argv injection, traversal, control char, or `> 128` bytes; exit `5`).
    UnsafeProfileName,
    /// Invalid VS Code `storage.json` profile location identifier (`^[A-Za-z0-9_-]+$`).
    InvalidProfileLocationId,
    /// Invalid lowercase 64-character hexadecimal SHA-256 digest.
    InvalidSha256Hex,
    /// Unsafe or out-of-root relative snapshot/pack path (exit `5`).
    UnsafeRelPath,
    /// Unsafe VSIX download or Marketplace URL (non-HTTPS, userinfo, off-host, etc.; exit `5`).
    UnsafeVsixUrl,
    /// Invalid semantic version string.
    InvalidSemver,
    /// Invalid VS Code setting override key (must be dotted setting ID or `[language]` block).
    InvalidSettingOverrideKey,
    /// Unrecognized or disallowed target/host platform identifier.
    InvalidPlatform,
    /// Invalid RFC 3339 timestamp string or out-of-range Unix timestamp.
    InvalidTimestamp,
}

/// Structured validation error returned by all validated newtype constructors in [`crate::types`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct TypeError {
    kind: TypeErrorKind,
    message: String,
}

impl TypeError {
    /// Creates a new configuration-class (`exit 4`) [`TypeError`].
    #[must_use]
    pub fn new(kind: TypeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Returns the structured [`TypeErrorKind`] of this failure.
    #[must_use]
    pub const fn kind(&self) -> TypeErrorKind {
        self.kind
    }

    /// Returns the human-readable error message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns `true` when this error is a fail-closed security refusal (exit `5`).
    #[must_use]
    pub const fn is_safety_refusal(&self) -> bool {
        matches!(
            self.kind,
            TypeErrorKind::UnsafeProfileName
                | TypeErrorKind::UnsafeRelPath
                | TypeErrorKind::UnsafeVsixUrl
        )
    }

    /// Maps this error to its canonical [`ExitCode`] (`5` for safety refusals, `4` otherwise).
    #[must_use]
    pub const fn exit_code(&self) -> ExitCode {
        if self.is_safety_refusal() {
            ExitCode::SafetyRefusal
        } else {
            ExitCode::UsageOrConfig
        }
    }

    /// Converts this error into its authoritative [`VspError`] variant.
    #[must_use]
    pub fn into_vsp_error(self) -> VspError {
        if self.is_safety_refusal() {
            VspError::SafetyRefusal(self.message)
        } else {
            VspError::UsageOrConfig(self.message)
        }
    }
}

impl From<TypeError> for VspError {
    fn from(err: TypeError) -> Self {
        err.into_vsp_error()
    }
}

/// Strips any `user:pass@` / `user@` authority userinfo from a URL before logging or error
/// reporting so credentials can never leak into stderr, JSON diagnostics, or logs.
///
/// Uses [`url::Url::parse`] when the input is a syntactically valid URL, and falls back to an
/// authority-prefix scan for malformed URLs (for example URLs containing spaces or backslashes)
/// so unparsable URLs carrying credentials are still redacted safely.
#[must_use]
pub fn redact_url_userinfo(raw: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(raw) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_password(None);
            let _ = parsed.set_username("");
            return parsed.into();
        }
        return raw.to_string();
    }

    // Fallback for malformed URLs (e.g. containing whitespace or backslashes) so `user:pass@`
    // in the authority segment is still stripped before emitting diagnostics.
    if let Some((scheme, after_scheme)) = raw.split_once("://") {
        let authority_end = after_scheme
            .find(['/', '?', '#', '\\'])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            return format!("{scheme}://{}", &after_scheme[at_pos + 1..]);
        }
    }

    raw.to_string()
}

/// Implements [`schemars::JsonSchema`] (Draft 2020-12) for string-backed domain newtypes without
/// enabling the incompatible `nutype/schemars08` feature.
macro_rules! impl_string_json_schema {
    ($ty:ident, pattern = $pat:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $pat
                })
            }
        }
    };
    ($ty:ident, pattern = $pat:expr, max_length = $max:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $pat,
                    "maxLength": $max
                })
            }
        }
    };
    ($ty:ident, pattern = $pat:expr, min_length = $min:expr, max_length = $max:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $pat,
                    "minLength": $min,
                    "maxLength": $max
                })
            }
        }
    };
    ($ty:ident, min_length = $min:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "minLength": $min
                })
            }
        }
    };
    ($ty:ident, min_length = $min:expr, max_length = $max:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "minLength": $min,
                    "maxLength": $max
                })
            }
        }
    };
    ($ty:ident, format = $fmt:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "format": $fmt
                })
            }
        }
    };
    ($ty:ident, format = $fmt:expr, pattern = $pat:expr) => {
        impl JsonSchema for $ty {
            fn schema_name() -> Cow<'static, str> {
                stringify!($ty).into()
            }

            fn schema_id() -> Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($ty)).into()
            }

            fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "format": $fmt,
                    "pattern": $pat
                })
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Internal validators shared by nutype newtypes
// ---------------------------------------------------------------------------

fn to_ascii_lowercase(s: String) -> String {
    s.to_ascii_lowercase()
}

fn is_valid_ext_segment(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_' || b == b'-'
    })
}

fn is_valid_extension_id_raw(lc: &str) -> bool {
    if lc.contains("..") {
        return false;
    }
    let Some((pub_part, name_part)) = lc.split_once('.') else {
        return false;
    };
    is_valid_ext_segment(pub_part) && is_valid_ext_segment(name_part)
}

fn validate_extension_id(lc: &str) -> Result<(), TypeError> {
    if !is_valid_extension_id_raw(lc) {
        return Err(TypeError::new(
            TypeErrorKind::InvalidExtensionId,
            format!("invalid extension id syntax: '{lc}'"),
        ));
    }
    Ok(())
}

fn validate_exact_extension_id(lc: &str) -> Result<(), TypeError> {
    if !is_valid_extension_id_raw(lc) || lc.matches('.').count() != 1 {
        return Err(TypeError::new(
            TypeErrorKind::InvalidExactExtensionId,
            format!(
                "'{lc}' is not an exact extension ID (expected publisher.name; \
                 wildcards and publisher-wide entries are rejected)"
            ),
        ));
    }
    Ok(())
}

fn validate_publisher_id(raw: &str) -> Result<(), TypeError> {
    let mut bytes = raw.bytes();
    let valid_first = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let valid_rest =
        bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !valid_first || !valid_rest {
        return Err(TypeError::new(
            TypeErrorKind::InvalidPublisherId,
            format!("invalid publisher id '{raw}' (must match ^[a-z0-9][a-z0-9_-]*$)"),
        ));
    }
    Ok(())
}

fn validate_pack_id(raw: &str) -> Result<(), TypeError> {
    if !is_valid_module_id(raw) {
        return Err(TypeError::new(
            TypeErrorKind::InvalidPackId,
            format!("invalid pack identifier '{raw}' (must match ^[a-z0-9][a-z0-9-]*$)"),
        ));
    }
    Ok(())
}

fn validate_user_profile_id(raw: &str) -> Result<(), TypeError> {
    if raw == "default" {
        return Err(TypeError::new(
            TypeErrorKind::InvalidUserProfileId,
            "name collides with reserved profile 'default'",
        ));
    }
    if !is_valid_module_id(raw) || raw.len() > MAX_USER_PROFILE_ID_LEN {
        return Err(TypeError::new(
            TypeErrorKind::InvalidUserProfileId,
            "profile name must match ^[a-z0-9][a-z0-9-]*$ and have at most 64 characters",
        ));
    }
    Ok(())
}

fn validate_profile_name_raw(name: &str) -> Result<(), TypeError> {
    let reason = if name.is_empty() {
        Some("it is empty")
    } else if name.len() > MAX_PROFILE_NAME_LEN {
        Some("it is longer than 128 bytes")
    } else if name.starts_with('-') {
        Some("it starts with '-'")
    } else if name.chars().any(char::is_control) {
        Some("it contains a control character")
    } else if name.contains('/') || name.contains('\\') {
        Some("it contains a path separator")
    } else if name.contains("..") {
        Some("it contains '..'")
    } else {
        None
    };
    match reason {
        None => Ok(()),
        Some(why) => Err(TypeError::new(
            TypeErrorKind::UnsafeProfileName,
            format!("unsafe VS Code profile name {name:?}: {why}"),
        )),
    }
}

fn validate_profile_location_id(loc: &str) -> Result<(), TypeError> {
    if loc.is_empty()
        || !loc
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(TypeError::new(
            TypeErrorKind::InvalidProfileLocationId,
            format!("invalid profile location '{loc}' (must match ^[A-Za-z0-9_-]+$)"),
        ));
    }
    Ok(())
}

fn validate_sha256_hex(digest: &str) -> Result<(), TypeError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(TypeError::new(
            TypeErrorKind::InvalidSha256Hex,
            format!("invalid sha256 digest '{digest}' (expected 64 lowercase hex characters)"),
        ));
    }
    Ok(())
}

fn validate_safe_rel_path(rel: &str) -> Result<(), TypeError> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.ends_with('/')
    {
        return Err(TypeError::new(
            TypeErrorKind::UnsafeRelPath,
            format!("rejected unsafe snapshot path: '{rel}'"),
        ));
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(TypeError::new(
                TypeErrorKind::UnsafeRelPath,
                format!("rejected out-of-root or malformed snapshot path: '{rel}'"),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Group A: 9 nutype-backed single-field String newtypes
// ---------------------------------------------------------------------------

/// Normalized lowercase Visual Studio Marketplace extension identifier (`publisher.name`).
///
/// Accepts case-insensitive input on construction and normalizes ASCII letters to lowercase,
/// matching [`crate::vsix::is_valid_extension_id_syntax`]. Use [`ExtensionId::parse_strict_lowercase`]
/// when catalog keys must already be lowercase on disk.
#[nutype(
    sanitize(with = to_ascii_lowercase),
    validate(with = validate_extension_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct ExtensionId(String);

impl ExtensionId {
    /// Parses an extension identifier requiring that the raw input is already ASCII lowercase.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] if the input contains ASCII uppercase characters or fails extension
    /// identifier syntax validation.
    pub fn parse_strict_lowercase(raw: &str) -> Result<Self, TypeError> {
        if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(TypeError::new(
                TypeErrorKind::InvalidExtensionId,
                format!("non-lowercase extension key '{raw}'"),
            ));
        }
        Self::try_new(raw)
    }

    /// Returns the normalized lowercase extension ID as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }

    /// Returns the lowercase publisher prefix before the first `.`.
    #[must_use]
    pub fn publisher(&self) -> &str {
        self.as_str().split_once('.').map_or("", |(p, _)| p)
    }

    /// Returns the extension name suffix after the first `.`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.as_str().split_once('.').map_or("", |(_, n)| n)
    }
}

impl_string_json_schema!(
    ExtensionId,
    pattern = r"^[a-z0-9][a-z0-9_-]*\.[a-z0-9][a-z0-9._-]*$"
);

/// Normalized lowercase exact two-segment extension identifier (`publisher.name` with exactly one `.`).
///
/// Rejects wildcards (`pub.*`, `*`), publisher-wide entries (`pub`), and multi-dot identifiers
/// (`a.b.c`), matching `profiles.<name>.extraExtensions` validation in [`crate::user_config`].
#[nutype(
    sanitize(with = to_ascii_lowercase),
    validate(with = validate_exact_extension_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct ExactExtensionId(String);

impl ExactExtensionId {
    /// Returns the normalized lowercase exact extension ID as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }

    /// Returns the lowercase publisher prefix before `.`.
    #[must_use]
    pub fn publisher(&self) -> &str {
        self.as_str().split_once('.').map_or("", |(p, _)| p)
    }

    /// Returns the lowercase extension name after `.`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.as_str().split_once('.').map_or("", |(_, n)| n)
    }
}

impl_string_json_schema!(
    ExactExtensionId,
    pattern = r"^[a-z0-9][a-z0-9_-]*\.[a-z0-9][a-z0-9_-]*$"
);

/// Validated lowercase Marketplace publisher identifier (`^[a-z0-9][a-z0-9_-]*$`).
#[nutype(
    validate(with = validate_publisher_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct PublisherId(String);

impl PublisherId {
    /// Trims surrounding whitespace, converts ASCII letters to lowercase, and validates as a
    /// [`PublisherId`].
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] if the normalized string does not match `^[a-z0-9][a-z0-9_-]*$`.
    pub fn parse_normalized(raw: &str) -> Result<Self, TypeError> {
        Self::try_new(raw.trim().to_ascii_lowercase())
    }

    /// Returns the publisher identifier as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

impl_string_json_schema!(PublisherId, pattern = r"^[a-z0-9][a-z0-9_-]*$");

/// Validated pack or module identifier (`^[a-z0-9][a-z0-9-]*$`).
#[nutype(
    validate(with = validate_pack_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct PackId(String);

impl PackId {
    /// Parses a pack identifier that corresponds to an on-disk `packs/<id>.jsonc` manifest,
    /// forbidding the virtual `"default"` UX preset name.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] if `raw == "default"` or `raw` fails [`PackId`] syntax validation.
    pub fn parse_on_disk(raw: &str) -> Result<Self, TypeError> {
        if raw == "default" {
            return Err(TypeError::new(
                TypeErrorKind::InvalidPackId,
                "packs/default.jsonc is forbidden: 'default' UX is virtual (no UX pack file)",
            ));
        }
        Self::try_new(raw)
    }

    /// Returns the pack identifier as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

impl_string_json_schema!(PackId, pattern = r"^[a-z0-9][a-z0-9-]*$");

/// Validated personal user-config profile identifier (`^[a-z0-9][a-z0-9-]*$`, `<= 64` bytes,
/// never `"default"`).
#[nutype(
    validate(with = validate_user_profile_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct UserProfileId(String);

impl UserProfileId {
    /// Returns the user profile identifier as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

impl_string_json_schema!(
    UserProfileId,
    pattern = r"^[a-z0-9][a-z0-9-]*$",
    max_length = 64
);

/// Validated VS Code profile display name safe for `--profile=<name>` and `storage.json`.
///
/// Permits spaces (for example `"My Profile"`) and `"default"`, up to [`MAX_PROFILE_NAME_LEN`]
/// (128) bytes. Rejects empty strings, leading `'-'`, control characters, path separators (`/`
/// or `\`), and `..` with [`TypeErrorKind::UnsafeProfileName`] (exit `5`).
///
/// Intentionally does **not** derive `serde::Deserialize` so callers cannot bypass exit-`5`
/// classification during raw DTO parsing.
#[nutype(
    validate(with = validate_profile_name_raw, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct ProfileName(String);

impl ProfileName {
    /// Returns the profile display name as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }

    /// Returns `true` when this profile targets VS Code's built-in `"default"` profile.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.as_str() == "default"
    }
}

impl_string_json_schema!(ProfileName, min_length = 1, max_length = 128);

/// Validated VS Code `storage.json` profile location directory identifier (`^[A-Za-z0-9_-]+$`).
#[nutype(
    validate(with = validate_profile_location_id, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct ProfileLocationId(String);

impl ProfileLocationId {
    /// Returns the location identifier as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

impl_string_json_schema!(ProfileLocationId, pattern = r"^[A-Za-z0-9_-]+$");

/// Validated lowercase 64-character hexadecimal SHA-256 digest (`^[0-9a-f]{64}$`).
#[nutype(
    validate(with = validate_sha256_hex, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    /// Normalizes ASCII hex letters to lowercase and validates as a 64-character SHA-256 digest.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] if the normalized digest is not 64 lowercase hexadecimal characters.
    pub fn parse_normalized(raw: &str) -> Result<Self, TypeError> {
        Self::try_new(raw.to_ascii_lowercase())
    }

    /// Returns the lowercase 64-hex SHA-256 digest as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }
}

impl_string_json_schema!(
    Sha256Hex,
    pattern = r"^[0-9a-f]{64}$",
    min_length = 64,
    max_length = 64
);

/// Validated relative snapshot or pack asset path free of traversal, absolute roots, backslashes,
/// NUL bytes, and empty/`.`/`..` segments.
///
/// Rejects invalid paths with [`TypeErrorKind::UnsafeRelPath`] (exit `5`) and intentionally does
/// **not** derive `serde::Deserialize`.
#[nutype(
    validate(with = validate_safe_rel_path, error = TypeError),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        AsRef,
        Deref,
        Borrow,
        Serialize
    )
)]
pub struct SafeRelPath(String);

impl SafeRelPath {
    /// Returns the relative path as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.as_ref()
    }

    /// Returns the relative path viewed as a [`Path`].
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(self.as_str())
    }
}

impl_string_json_schema!(SafeRelPath, min_length = 1);

// ---------------------------------------------------------------------------
// Group B: 8 thin manual validated newtypes
// ---------------------------------------------------------------------------

fn parse_vsix_url_inner(raw: &str, allow_test_urls: bool) -> Result<url::Url, TypeError> {
    if raw
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        let safe = redact_url_userinfo(raw);
        return Err(TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected URL with whitespace, control character, or backslash: {safe:?}"),
        ));
    }
    let parsed = url::Url::parse(raw).map_err(|err| {
        let safe = redact_url_userinfo(raw);
        TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected unparsable URL {safe}: {err}"),
        )
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let safe = redact_url_userinfo(raw);
        return Err(TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected URL with userinfo: {safe}"),
        ));
    }
    // Authority must end at `/` or end-of-string (reject `https://host?x` or `https://host#x`).
    if raw
        .split_once("://")
        .and_then(|(_, after_scheme)| {
            after_scheme
                .find(['/', '?', '#'])
                .map(|pos| &after_scheme[pos..])
        })
        .is_some_and(|tail| !tail.starts_with('/'))
    {
        return Err(TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected malformed URL authority: {raw}"),
        ));
    }

    if allow_test_urls {
        match parsed.scheme() {
            "file" => {
                return match parsed.host() {
                    None => Ok(parsed),
                    Some(_) => Err(TypeError::new(
                        TypeErrorKind::UnsafeVsixUrl,
                        format!("rejected file:// test URL with a host: {raw}"),
                    )),
                };
            }
            "http" => {
                let is_loopback = match parsed.host() {
                    Some(url::Host::Domain(domain)) => domain == "localhost",
                    Some(url::Host::Ipv4(addr)) => addr == Ipv4Addr::LOCALHOST,
                    Some(url::Host::Ipv6(addr)) => addr == Ipv6Addr::LOCALHOST,
                    None => false,
                };
                return if is_loopback {
                    Ok(parsed)
                } else {
                    Err(TypeError::new(
                        TypeErrorKind::UnsafeVsixUrl,
                        format!(
                            "rejected non-loopback http:// test URL (host must be localhost, 127.0.0.1, or [::1]): {raw}"
                        ),
                    ))
                };
            }
            _ => {}
        }
    }

    if parsed.scheme() != "https" {
        return Err(TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected non-HTTPS URL: {raw}"),
        ));
    }
    let Some(url::Host::Domain(host)) = parsed.host() else {
        return Err(TypeError::new(
            TypeErrorKind::UnsafeVsixUrl,
            format!("rejected URL without a DNS host name: {raw}"),
        ));
    };
    let host_lc = host.to_ascii_lowercase();
    if host_lc == "marketplace.visualstudio.com" {
        return Ok(parsed);
    }
    for suffix in MARKETPLACE_CDN_SUFFIXES {
        if host_lc.strip_suffix(suffix).is_some_and(|prefix| {
            !prefix.is_empty() && !prefix.starts_with('.') && !prefix.ends_with('.')
        }) {
            return Ok(parsed);
        }
    }
    Err(TypeError::new(
        TypeErrorKind::UnsafeVsixUrl,
        format!("rejected off-host URL '{host_lc}' in {raw}"),
    ))
}

/// Validated official Visual Studio Marketplace HTTPS VSIX download URL (`allow_test_urls = false`).
///
/// Stores both the parsed [`url::Url`] and the original raw string for lossless canonical
/// serialization. Rejects non-HTTPS schemes, userinfo (always redacted via [`redact_url_userinfo`]
/// before formatting errors), control characters, backslashes, and off-host domains with
/// [`TypeErrorKind::UnsafeVsixUrl`] (exit `5`).
///
/// Intentionally does **not** derive `serde::Deserialize`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MarketplaceVsixUrl {
    raw: String,
    parsed: url::Url,
}

impl MarketplaceVsixUrl {
    /// Parses and validates an official HTTPS Marketplace VSIX URL.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 5`) when the URL violates Marketplace HTTPS/host/userinfo rules.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let parsed = parse_vsix_url_inner(raw, false)?;
        Ok(Self {
            raw: raw.to_string(),
            parsed,
        })
    }

    /// Alias for [`Self::parse`] matching `nutype`'s `try_new` convention.
    ///
    /// # Errors
    ///
    /// Same as [`Self::parse`].
    pub fn try_new(raw: impl AsRef<str>) -> Result<Self, TypeError> {
        Self::parse(raw.as_ref())
    }

    /// Returns the original validated URL string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the parsed [`url::Url`].
    #[must_use]
    pub const fn as_url(&self) -> &url::Url {
        &self.parsed
    }

    /// Consumes the wrapper and returns the original validated URL string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.raw
    }
}

impl fmt::Display for MarketplaceVsixUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl AsRef<str> for MarketplaceVsixUrl {
    fn as_ref(&self) -> &str {
        &self.raw
    }
}

impl Borrow<str> for MarketplaceVsixUrl {
    fn borrow(&self) -> &str {
        &self.raw
    }
}

impl Serialize for MarketplaceVsixUrl {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl_string_json_schema!(MarketplaceVsixUrl, format = "uri", pattern = r"^https://");

/// Validated runtime VSIX download URL supporting optional offline test fixtures
/// (`http://localhost`, `http://127.0.0.1`, `http://[::1]`, and hostless `file://`) when
/// `allow_test_urls` is `true`.
///
/// Rejects invalid URLs with [`TypeErrorKind::UnsafeVsixUrl`] (exit `5`) and always redacts
/// userinfo via [`redact_url_userinfo`] in error diagnostics. Intentionally does **not** derive
/// `serde::Deserialize`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VsixDownloadUrl {
    raw: String,
    parsed: url::Url,
}

impl VsixDownloadUrl {
    /// Parses and validates a VSIX download URL under the requested `allow_test_urls` policy.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 5`) when the URL violates VSIX URL security policy.
    pub fn parse(raw: &str, allow_test_urls: bool) -> Result<Self, TypeError> {
        let parsed = parse_vsix_url_inner(raw, allow_test_urls)?;
        Ok(Self {
            raw: raw.to_string(),
            parsed,
        })
    }

    /// Returns the original validated URL string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the parsed [`url::Url`].
    #[must_use]
    pub const fn as_url(&self) -> &url::Url {
        &self.parsed
    }

    /// Returns `true` when this download URL uses the local `file://` fixture scheme.
    #[must_use]
    pub fn is_file_scheme(&self) -> bool {
        self.parsed.scheme() == "file"
    }

    /// Returns the raw filesystem path following `file://` when [`Self::is_file_scheme`] is `true`.
    #[must_use]
    pub fn file_path_str(&self) -> Option<&str> {
        self.raw.strip_prefix("file://")
    }

    /// Consumes the wrapper and returns the validated URL string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.raw
    }
}

impl From<MarketplaceVsixUrl> for VsixDownloadUrl {
    fn from(url: MarketplaceVsixUrl) -> Self {
        Self {
            raw: url.raw,
            parsed: url.parsed,
        }
    }
}

impl fmt::Display for VsixDownloadUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl AsRef<str> for VsixDownloadUrl {
    fn as_ref(&self) -> &str {
        &self.raw
    }
}

impl Borrow<str> for VsixDownloadUrl {
    fn borrow(&self) -> &str {
        &self.raw
    }
}

impl Serialize for VsixDownloadUrl {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl_string_json_schema!(VsixDownloadUrl, format = "uri");

/// Validated strict semantic version (`semver::Version`) retaining its exact raw string form.
#[derive(Debug, Clone)]
pub struct SemverVersion {
    raw: String,
    parsed: semver::Version,
}

impl SemverVersion {
    /// Parses a non-empty strict semver string (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`).
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) when `raw` is empty or fails [`semver::Version::parse`].
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        if raw.is_empty() {
            return Err(TypeError::new(
                TypeErrorKind::InvalidSemver,
                "semver version must not be empty",
            ));
        }
        let parsed = semver::Version::parse(raw).map_err(|_| {
            TypeError::new(
                TypeErrorKind::InvalidSemver,
                format!("invalid semver version: '{raw}'"),
            )
        })?;
        Ok(Self {
            raw: raw.to_string(),
            parsed,
        })
    }

    /// Returns the raw validated semver string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the parsed [`semver::Version`].
    #[must_use]
    pub const fn as_semver(&self) -> &semver::Version {
        &self.parsed
    }

    /// Consumes the wrapper and returns the raw semver string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.raw
    }
}

impl PartialEq for SemverVersion {
    fn eq(&self, other: &Self) -> bool {
        self.parsed == other.parsed
    }
}

impl Eq for SemverVersion {}

impl PartialOrd for SemverVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemverVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parsed.cmp(&other.parsed)
    }
}

impl std::hash::Hash for SemverVersion {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parsed.hash(state);
    }
}

impl fmt::Display for SemverVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl AsRef<str> for SemverVersion {
    fn as_ref(&self) -> &str {
        &self.raw
    }
}

impl Borrow<str> for SemverVersion {
    fn borrow(&self) -> &str {
        &self.raw
    }
}

impl FromStr for SemverVersion {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for SemverVersion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl JsonSchema for SemverVersion {
    fn schema_name() -> Cow<'static, str> {
        "SemverVersion".into()
    }

    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::SemverVersion").into()
    }

    fn json_schema(gen: &mut SchemaGenerator) -> Schema {
        semver::Version::json_schema(gen)
    }
}

/// Normalized `MAJOR.MINOR.PATCH` VS Code version parsed from raw strings such as `"1.147.0"`
/// or `"v1.147.0-insider"`.
///
/// Implements [`FromStr`] for safe use as a `clap` `value_parser` on
/// `vsp dev compat --vscode-version` (exit `4`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CleanSemver(semver::Version);

impl CleanSemver {
    /// Parses `raw` by trimming whitespace, stripping leading `'v'`, dropping any `-prerelease`
    /// suffix, parsing strict semver, and normalizing to `major.minor.patch`.
    ///
    /// Matches `dev_ops::parse_clean_semver`.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) with `"invalid VS Code semver version: '<raw>'"` on
    /// malformed input.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let base = raw
            .trim()
            .trim_start_matches('v')
            .split('-')
            .next()
            .unwrap_or("");
        let parsed = semver::Version::parse(base).map_err(|_| {
            TypeError::new(
                TypeErrorKind::InvalidSemver,
                format!("invalid VS Code semver version: '{raw}'"),
            )
        })?;
        Ok(Self(semver::Version::new(
            parsed.major,
            parsed.minor,
            parsed.patch,
        )))
    }

    /// Returns the normalized [`semver::Version`] (`major.minor.patch`).
    #[must_use]
    pub const fn as_semver(&self) -> &semver::Version {
        &self.0
    }

    /// Returns the major version component.
    #[must_use]
    pub const fn major(&self) -> u64 {
        self.0.major
    }

    /// Returns the minor version component.
    #[must_use]
    pub const fn minor(&self) -> u64 {
        self.0.minor
    }

    /// Returns the patch version component.
    #[must_use]
    pub const fn patch(&self) -> u64 {
        self.0.patch
    }
}

impl fmt::Display for CleanSemver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0.major, self.0.minor, self.0.patch)
    }
}

impl FromStr for CleanSemver {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for CleanSemver {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl_string_json_schema!(CleanSemver, pattern = r"^[0-9]+\.[0-9]+\.[0-9]+$");

/// Validated VS Code `settings.json` override key accepted in `config.jsonc` `overrides`.
///
/// Rejects bare single-segment keys (for example `"chat"`) so nested object smuggling fails
/// Stage 1 structural validation (exit `4`) before Stage 2 deny-list checks (exit `5`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SettingOverrideKey {
    /// Literal dotted VS Code setting ID (for example `editor.fontSize`).
    Dotted(String),
    /// Language-scoped override block header (for example `[rust]`).
    LanguageBlock(String),
}

impl SettingOverrideKey {
    const REJECT_MSG: &'static str = "override keys must be literal VS Code setting IDs that \
        contain '.' (for example \"editor.fontSize\") or \"[language]\" blocks; bare \
        single-segment keys are rejected";

    /// Returns `true` when `key` is a non-empty `[language]` block header (e.g. `[rust]`).
    #[must_use]
    pub fn is_language_block_syntax(key: &str) -> bool {
        key.len() > 2 && key.starts_with('[') && key.ends_with(']')
    }

    /// Returns `true` when `key` is a literal dotted VS Code setting ID (e.g. `editor.fontSize`).
    #[must_use]
    pub fn is_dotted_syntax(key: &str) -> bool {
        key.contains('.')
            && !key.chars().any(char::is_whitespace)
            && key.split('.').all(|segment| !segment.is_empty())
    }

    /// Parses a top-level override key allowing either a dotted setting ID or a `[language]` block.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is neither a valid dotted key nor a `[language]` block.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        if Self::is_language_block_syntax(raw) {
            Ok(Self::LanguageBlock(raw.to_string()))
        } else if Self::is_dotted_syntax(raw) {
            Ok(Self::Dotted(raw.to_string()))
        } else {
            Err(TypeError::new(
                TypeErrorKind::InvalidSettingOverrideKey,
                Self::REJECT_MSG,
            ))
        }
    }

    /// Parses a key inside a `[language]` block where nested `[language]` blocks are disallowed.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is not a valid literal dotted setting ID.
    pub fn parse_dotted_only(raw: &str) -> Result<Self, TypeError> {
        if Self::is_dotted_syntax(raw) {
            Ok(Self::Dotted(raw.to_string()))
        } else {
            Err(TypeError::new(
                TypeErrorKind::InvalidSettingOverrideKey,
                Self::REJECT_MSG,
            ))
        }
    }

    /// Returns the underlying setting key string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Dotted(s) | Self::LanguageBlock(s) => s.as_str(),
        }
    }

    /// Returns `true` for [`Self::LanguageBlock`].
    #[must_use]
    pub const fn is_language_block(&self) -> bool {
        matches!(self, Self::LanguageBlock(_))
    }

    /// Returns `true` for [`Self::Dotted`].
    #[must_use]
    pub const fn is_dotted(&self) -> bool {
        matches!(self, Self::Dotted(_))
    }
}

impl fmt::Display for SettingOverrideKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for SettingOverrideKey {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for SettingOverrideKey {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl Serialize for SettingOverrideKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl_string_json_schema!(
    SettingOverrideKey,
    pattern = r"^(\[.+\]|[^\s.]+(\.[^\s.]+)+)$"
);

/// Concrete host-architecture VSIX target platform (excludes `"universal"` by construction).
///
/// Enforces Astra A16 at the type level: platform-specific Tier 1 lockfile entries keyed by
/// [`HostPlatform`] can never contain a `"universal"` target.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HostPlatform {
    /// macOS Apple Silicon (`darwin-arm64`).
    DarwinArm64,
    /// macOS Intel x86_64 (`darwin-x64`).
    DarwinX64,
    /// Linux ARM64 (`linux-arm64`).
    LinuxArm64,
    /// Linux x86_64 (`linux-x64`).
    LinuxX64,
    /// Windows x86_64 (`win32-x64`).
    Win32X64,
}

impl HostPlatform {
    /// All 5 supported concrete host platforms in deterministic `LC_ALL=C` order.
    pub const ALL: [Self; 5] = [
        Self::DarwinArm64,
        Self::DarwinX64,
        Self::LinuxArm64,
        Self::LinuxX64,
        Self::Win32X64,
    ];

    /// Returns the canonical kebab-case Marketplace / lockfile platform key.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::LinuxX64 => "linux-x64",
            Self::Win32X64 => "win32-x64",
        }
    }

    /// Returns the concrete [`HostPlatform`] for the running OS/architecture, or `None` on
    /// targets that fall back to `"universal"`.
    #[must_use]
    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Some(Self::DarwinArm64),
            ("macos", "x86_64") => Some(Self::DarwinX64),
            ("linux", "x86_64") => Some(Self::LinuxX64),
            ("linux", "aarch64") => Some(Self::LinuxArm64),
            ("windows", "x86_64") => Some(Self::Win32X64),
            _ => None,
        }
    }

    /// Parses an exact lowercase kebab-case host platform identifier (rejecting `"universal"`).
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is `"universal"` or not a recognized host platform.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        match raw {
            "darwin-arm64" => Ok(Self::DarwinArm64),
            "darwin-x64" => Ok(Self::DarwinX64),
            "linux-arm64" => Ok(Self::LinuxArm64),
            "linux-x64" => Ok(Self::LinuxX64),
            "win32-x64" => Ok(Self::Win32X64),
            "universal" => Err(TypeError::new(
                TypeErrorKind::InvalidPlatform,
                "platform-only target must not be 'universal'",
            )),
            _ => Err(TypeError::new(
                TypeErrorKind::InvalidPlatform,
                format!("unsupported host platform '{raw}'"),
            )),
        }
    }

    /// Parses a host platform identifier case-insensitively (rejecting `"universal"`).
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is `"universal"` or unrecognized.
    pub fn parse_ascii_ci(raw: &str) -> Result<Self, TypeError> {
        Self::parse(&raw.to_ascii_lowercase())
    }
}

impl fmt::Display for HostPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for HostPlatform {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl FromStr for HostPlatform {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// VSIX target platform covering both `"universal"` and the 5 concrete [`HostPlatform`] values.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum TargetPlatform {
    /// macOS Apple Silicon (`darwin-arm64`).
    DarwinArm64,
    /// macOS Intel x86_64 (`darwin-x64`).
    DarwinX64,
    /// Linux ARM64 (`linux-arm64`).
    LinuxArm64,
    /// Linux x86_64 (`linux-x64`).
    LinuxX64,
    /// Platform-independent universal VSIX (`universal`).
    Universal,
    /// Windows x86_64 (`win32-x64`).
    Win32X64,
}

impl TargetPlatform {
    /// All 6 supported VSIX target platforms in deterministic `LC_ALL=C` order.
    pub const ALL: [Self; 6] = [
        Self::DarwinArm64,
        Self::DarwinX64,
        Self::LinuxArm64,
        Self::LinuxX64,
        Self::Universal,
        Self::Win32X64,
    ];

    /// Returns the canonical kebab-case Marketplace / lockfile target key.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::LinuxX64 => "linux-x64",
            Self::Universal => "universal",
            Self::Win32X64 => "win32-x64",
        }
    }

    /// Returns `true` when this target is [`Self::Universal`].
    #[must_use]
    pub const fn is_universal(self) -> bool {
        matches!(self, Self::Universal)
    }

    /// Returns the [`TargetPlatform`] for the running host, falling back to [`Self::Universal`]
    /// on unrecognized OS/architecture pairs (matching [`crate::vsix::current_lock_platform`]).
    #[must_use]
    pub fn current() -> Self {
        HostPlatform::current().map_or(Self::Universal, Self::from)
    }

    /// Parses an exact lowercase kebab-case target platform identifier.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is not a recognized target platform.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        match raw {
            "universal" => Ok(Self::Universal),
            other => HostPlatform::parse(other).map(Self::from).map_err(|_| {
                TypeError::new(
                    TypeErrorKind::InvalidPlatform,
                    format!("unsupported target platform '{raw}'"),
                )
            }),
        }
    }

    /// Parses a target platform identifier case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is not a recognized target platform.
    pub fn parse_ascii_ci(raw: &str) -> Result<Self, TypeError> {
        Self::parse(&raw.to_ascii_lowercase())
    }
}

impl From<HostPlatform> for TargetPlatform {
    fn from(host: HostPlatform) -> Self {
        match host {
            HostPlatform::DarwinArm64 => Self::DarwinArm64,
            HostPlatform::DarwinX64 => Self::DarwinX64,
            HostPlatform::LinuxArm64 => Self::LinuxArm64,
            HostPlatform::LinuxX64 => Self::LinuxX64,
            HostPlatform::Win32X64 => Self::Win32X64,
        }
    }
}

impl TryFrom<TargetPlatform> for HostPlatform {
    type Error = TypeError;

    fn try_from(target: TargetPlatform) -> Result<Self, Self::Error> {
        match target {
            TargetPlatform::DarwinArm64 => Ok(Self::DarwinArm64),
            TargetPlatform::DarwinX64 => Ok(Self::DarwinX64),
            TargetPlatform::LinuxArm64 => Ok(Self::LinuxArm64),
            TargetPlatform::LinuxX64 => Ok(Self::LinuxX64),
            TargetPlatform::Win32X64 => Ok(Self::Win32X64),
            TargetPlatform::Universal => Err(TypeError::new(
                TypeErrorKind::InvalidPlatform,
                "cannot convert 'universal' target platform to a concrete HostPlatform",
            )),
        }
    }
}

impl fmt::Display for TargetPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for TargetPlatform {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl FromStr for TargetPlatform {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Validated RFC 3339 timestamp formatting canonically as UTC `YYYY-MM-DDTHH:MM:SSZ`.
///
/// Backed by [`time::OffsetDateTime`] with zero IANA TZDB dependency, retiring hand-rolled
/// civil-date arithmetic while preserving exact byte parity with `vsp.lock.json` and provenance
/// manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rfc3339Timestamp(OffsetDateTime);

impl Rfc3339Timestamp {
    /// Returns the current UTC timestamp truncated to whole seconds.
    #[must_use]
    pub fn now_utc() -> Self {
        let now = OffsetDateTime::now_utc();
        let whole = now.replace_nanosecond(0).unwrap_or(now);
        Self(whole)
    }

    /// Constructs a UTC timestamp from whole Unix epoch seconds.
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `secs` is outside `time::OffsetDateTime`'s range.
    pub fn from_unix_secs(secs: i64) -> Result<Self, TypeError> {
        let dt = OffsetDateTime::from_unix_timestamp(secs).map_err(|err| {
            TypeError::new(
                TypeErrorKind::InvalidTimestamp,
                format!("invalid Unix timestamp {secs}: {err}"),
            )
        })?;
        Ok(Self(dt))
    }

    /// Parses an RFC 3339 timestamp string via [`time::format_description::well_known::Rfc3339`].
    ///
    /// # Errors
    ///
    /// Returns [`TypeError`] (`exit 4`) if `raw` is not a valid RFC 3339 date-time string.
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let parsed = OffsetDateTime::parse(raw, &Rfc3339).map_err(|err| {
            TypeError::new(
                TypeErrorKind::InvalidTimestamp,
                format!("invalid RFC 3339 timestamp '{raw}': {err}"),
            )
        })?;
        Ok(Self(parsed))
    }

    /// Formats the timestamp as canonical UTC `YYYY-MM-DDTHH:MM:SSZ` (exact byte parity with
    /// `vsp.lock.json` and [`crate::provenance::now_rfc3339_utc`]).
    #[must_use]
    pub fn to_rfc3339_utc_secs(&self) -> String {
        let utc = self.0.to_offset(UtcOffset::UTC);
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            utc.year(),
            u8::from(utc.month()),
            utc.day(),
            utc.hour(),
            utc.minute(),
            utc.second(),
        )
    }

    /// Returns the underlying [`time::OffsetDateTime`].
    #[must_use]
    pub const fn as_offset_date_time(&self) -> OffsetDateTime {
        self.0
    }
}

impl fmt::Display for Rfc3339Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339_utc_secs())
    }
}

impl FromStr for Rfc3339Timestamp {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for Rfc3339Timestamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339_utc_secs())
    }
}

impl_string_json_schema!(Rfc3339Timestamp, format = "date-time");
