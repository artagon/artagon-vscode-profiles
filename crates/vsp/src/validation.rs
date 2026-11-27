//! Structured multi-error validation diagnostics bridging `serde_path_to_error` and
//! `garde::Report` into `vsp`'s deterministic exit-code precedence.
//!
//! # Exit-Code Precedence
//!
//! Every [`ValidationIssue`] carries an [`ErrorClass`] ordered strictly as:
//! `Safety (exit 5) > Config (exit 4) > Operational (exit 1)`.
//!
//! When converting a [`ValidationError`] into a [`VspError`] via
//! [`ValidationError::into_vsp_error`], the highest-precedence [`ErrorClass`] across all
//! accumulated issues determines the exit code. Callers implementing staged validation run Stage 1
//! structural rules and call [`ValidationAccumulator::checkpoint`] before running Stage 2 policy
//! rules so Stage 1 config errors (`exit 4`) always terminate before Stage 2 deny-list checks
//! (`exit 5`).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::exit_codes::{ExitCode, VspError, VspResult};
use crate::types::{TypeError, TypeErrorKind};

/// One component in a structured [`FieldPath`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PathSegment {
    /// Object property or map key (for example `profiles`, `work`, `editor.fontSize`).
    Key(String),
    /// Zero-based sequence index (for example `0`).
    Index(usize),
}

/// Structured location path within a JSON/JSONC document or domain model.
///
/// Formats as canonical dot/bracket notation (for example `profiles.work.extraExtensions[0]`, or
/// empty string `""` for the document root) and serializes to JSON as that string.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldPath {
    segments: Vec<PathSegment>,
}

impl FieldPath {
    /// Creates an empty [`FieldPath`] referring to the document root.
    #[must_use]
    pub const fn root() -> Self {
        Self {
            segments: Vec::new(),
        }
    }

    /// Creates a [`FieldPath`] from an explicit sequence of [`PathSegment`]s.
    #[must_use]
    pub fn from_segments(segments: impl IntoIterator<Item = PathSegment>) -> Self {
        Self {
            segments: segments.into_iter().collect(),
        }
    }

    /// Creates a single-key [`FieldPath`].
    #[must_use]
    pub fn from_key(key: impl Into<String>) -> Self {
        Self {
            segments: vec![PathSegment::Key(key.into())],
        }
    }

    /// Converts a [`serde_path_to_error::Path`] captured during Phase 1 deserialization into a
    /// [`FieldPath`].
    #[must_use]
    pub fn from_serde_path(path: &serde_path_to_error::Path) -> Self {
        let mut segments = Vec::new();
        for seg in path.iter() {
            match seg {
                serde_path_to_error::Segment::Seq { index } => {
                    segments.push(PathSegment::Index(*index));
                }
                serde_path_to_error::Segment::Map { key } => {
                    segments.push(PathSegment::Key(key.clone()));
                }
                serde_path_to_error::Segment::Enum { variant } => {
                    segments.push(PathSegment::Key(variant.clone()));
                }
                serde_path_to_error::Segment::Unknown => {
                    segments.push(PathSegment::Key("?".to_string()));
                }
            }
        }
        Self { segments }
    }

    /// Converts a [`garde::Path`] emitted by `garde::Validate` into a [`FieldPath`].
    #[must_use]
    pub fn from_garde_path(path: &garde::Path) -> Self {
        if path.is_empty() {
            return Self::root();
        }
        Self::parse_formatted_path(&path.to_string())
    }

    /// Parses a formatted dot/bracket path string (for example `"items[0].name"`) into segments.
    ///
    /// Non-numeric bracket tokens (such as `"[rust]"`) are preserved verbatim as
    /// [`PathSegment::Key`].
    #[must_use]
    pub fn parse_formatted_path(raw: &str) -> Self {
        if raw.is_empty() || raw == "." {
            return Self::root();
        }
        let mut segments = Vec::new();
        for dot_part in raw.split('.') {
            if dot_part.is_empty() {
                continue;
            }
            let mut rest = dot_part;
            while let Some(open) = rest.find('[') {
                let prefix = &rest[..open];
                if !prefix.is_empty() {
                    segments.push(PathSegment::Key(prefix.to_string()));
                }
                let after_open = &rest[open + 1..];
                if let Some(close) = after_open.find(']') {
                    let inside = &after_open[..close];
                    if let Ok(idx) = inside.parse::<usize>() {
                        segments.push(PathSegment::Index(idx));
                    } else {
                        segments.push(PathSegment::Key(format!("[{inside}]")));
                    }
                    rest = &after_open[close + 1..];
                } else {
                    segments.push(PathSegment::Key(rest[open..].to_string()));
                    rest = "";
                    break;
                }
            }
            if !rest.is_empty() {
                segments.push(PathSegment::Key(rest.to_string()));
            }
        }
        Self { segments }
    }

    /// Appends a [`PathSegment::Key`] in place.
    pub fn push_key(&mut self, key: impl Into<String>) {
        self.segments.push(PathSegment::Key(key.into()));
    }

    /// Appends a [`PathSegment::Index`] in place.
    pub fn push_index(&mut self, index: usize) {
        self.segments.push(PathSegment::Index(index));
    }

    /// Returns a cloned path with `key` appended.
    #[must_use]
    pub fn with_key(&self, key: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.push_key(key);
        next
    }

    /// Returns a cloned path with `index` appended.
    #[must_use]
    pub fn with_index(&self, index: usize) -> Self {
        let mut next = self.clone();
        next.push_index(index);
        next
    }

    /// Returns a new [`FieldPath`] combining `self` followed by `suffix`.
    #[must_use]
    pub fn join(&self, suffix: &Self) -> Self {
        let mut segments = Vec::with_capacity(self.segments.len() + suffix.segments.len());
        segments.extend(self.segments.iter().cloned());
        segments.extend(suffix.segments.iter().cloned());
        Self { segments }
    }

    /// Returns `true` when this path points to the document root (zero segments).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Returns the number of segments in this path.
    #[must_use]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// Returns the underlying slice of [`PathSegment`]s.
    #[must_use]
    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }

    /// Compares this formatted path against `other` without allocating.
    #[must_use]
    pub fn eq_str(&self, mut other: &str) -> bool {
        for (idx, seg) in self.segments.iter().enumerate() {
            match seg {
                PathSegment::Key(k) => {
                    if idx > 0 {
                        let Some(rest) = other.strip_prefix('.') else {
                            return false;
                        };
                        other = rest;
                    }
                    let Some(rest) = other.strip_prefix(k.as_str()) else {
                        return false;
                    };
                    other = rest;
                }
                PathSegment::Index(i) => {
                    let Some(rest) = other.strip_prefix('[') else {
                        return false;
                    };
                    let Some((digits, tail)) = rest.split_once(']') else {
                        return false;
                    };
                    let mut buf = [0u8; 24];
                    let mut n = *i;
                    let mut pos = buf.len();
                    if n == 0 {
                        pos -= 1;
                        buf[pos] = b'0';
                    } else {
                        while n > 0 {
                            pos -= 1;
                            buf[pos] = b'0' + u8::try_from(n % 10).unwrap_or(0);
                            n /= 10;
                        }
                    }
                    if digits.as_bytes() != &buf[pos..] {
                        return false;
                    }
                    other = tail;
                }
            }
        }
        other.is_empty()
    }
}

impl fmt::Display for FieldPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, seg) in self.segments.iter().enumerate() {
            match seg {
                PathSegment::Key(k) => {
                    if idx > 0 {
                        f.write_str(".")?;
                    }
                    f.write_str(k)?;
                }
                PathSegment::Index(i) => {
                    write!(f, "[{i}]")?;
                }
            }
        }
        Ok(())
    }
}

impl PartialEq<&str> for FieldPath {
    fn eq(&self, other: &&str) -> bool {
        self.eq_str(other)
    }
}

impl PartialEq<str> for FieldPath {
    fn eq(&self, other: &str) -> bool {
        self.eq_str(other)
    }
}

impl Serialize for FieldPath {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for FieldPath {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse_formatted_path(&raw))
    }
}

impl JsonSchema for FieldPath {
    fn schema_name() -> Cow<'static, str> {
        "FieldPath".into()
    }

    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::FieldPath").into()
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string"
        })
    }
}

/// Stable machine-readable validation error code emitted in structured diagnostics.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ValidationCode {
    /// JSON or JSONC syntax parse error.
    SyntaxError,
    /// Deserialization type or structural schema mismatch.
    SchemaType,
    /// Unrecognized field rejected by strict schema rules.
    UnknownField,
    /// Disallowed publisher-trust key (`trust`, `publishers`, `trustedPublishers`) in user config.
    ForbiddenTrustKey,
    /// Unsupported schema format `version` integer.
    UnsupportedVersion,
    /// Required field, manifest, or catalog entry is missing.
    MissingRequired,
    /// Invalid pack, profile, extension, publisher, or location identifier syntax.
    InvalidIdentifier,
    /// Invalid SHA-256 digest, semver, timestamp, override key, or platform format.
    InvalidFormat,
    /// Field value violates a range, length, emptiness, or enum constraint.
    ValueConstraint,
    /// Cross-field or model-level invariant conflict (e.g. `with`/`without` overlap or Astra A16).
    CrossFieldConflict,
    /// Unsafe VS Code profile name rejected before CLI/storage invocation (exit `5`).
    UnsafeProfileName,
    /// Path traversal, absolute path, or symlink escape rejected before IO (exit `5`).
    UnsafePath,
    /// Non-HTTPS, userinfo-bearing, or off-host VSIX URL rejected (exit `5`).
    UnsafeUrl,
    /// Autonomy or execution-override deny-list violation (exit `5`).
    AutonomyPolicy,
    /// Compromised, removed, or blocked publisher/extension refusal (exit `5`).
    BlockedPublisher,
    /// General repository or catalog policy violation.
    PolicyViolation,
}

impl ValidationCode {
    /// Returns the canonical `snake_case` string representation of this code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SyntaxError => "syntax_error",
            Self::SchemaType => "schema_type",
            Self::UnknownField => "unknown_field",
            Self::ForbiddenTrustKey => "forbidden_trust_key",
            Self::UnsupportedVersion => "unsupported_version",
            Self::MissingRequired => "missing_required",
            Self::InvalidIdentifier => "invalid_identifier",
            Self::InvalidFormat => "invalid_format",
            Self::ValueConstraint => "value_constraint",
            Self::CrossFieldConflict => "cross_field_conflict",
            Self::UnsafeProfileName => "unsafe_profile_name",
            Self::UnsafePath => "unsafe_path",
            Self::UnsafeUrl => "unsafe_url",
            Self::AutonomyPolicy => "autonomy_policy",
            Self::BlockedPublisher => "blocked_publisher",
            Self::PolicyViolation => "policy_violation",
        }
    }

    /// Maps a [`TypeErrorKind`] to its matching [`ValidationCode`].
    #[must_use]
    pub const fn from_type_error_kind(kind: TypeErrorKind) -> Self {
        match kind {
            TypeErrorKind::InvalidExtensionId
            | TypeErrorKind::InvalidExactExtensionId
            | TypeErrorKind::InvalidPublisherId
            | TypeErrorKind::InvalidPackId
            | TypeErrorKind::InvalidUserProfileId
            | TypeErrorKind::InvalidProfileLocationId => Self::InvalidIdentifier,
            TypeErrorKind::UnsafeProfileName => Self::UnsafeProfileName,
            TypeErrorKind::UnsafeRelPath => Self::UnsafePath,
            TypeErrorKind::UnsafeVsixUrl => Self::UnsafeUrl,
            TypeErrorKind::InvalidSha256Hex
            | TypeErrorKind::InvalidSemver
            | TypeErrorKind::InvalidSettingOverrideKey
            | TypeErrorKind::InvalidPlatform
            | TypeErrorKind::InvalidTimestamp => Self::InvalidFormat,
        }
    }
}

impl fmt::Display for ValidationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Exit-code severity class for a [`ValidationIssue`].
///
/// Ordered strictly by precedence: `Safety (exit 5) > Config (exit 4) > Operational (exit 1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// Operational, IO, or general validation failure (exit `1`, lowest precedence).
    Operational,
    /// Schema, configuration, selector, or composition error (exit `4`, middle precedence).
    Config,
    /// Fail-closed security or safety guard refusal (exit `5`, highest precedence).
    Safety,
}

impl ErrorClass {
    /// Returns the numeric precedence rank (`Operational(1) < Config(2) < Safety(3)`).
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Operational => 1,
            Self::Config => 2,
            Self::Safety => 3,
        }
    }

    /// Maps this severity class to its authoritative [`ExitCode`].
    #[must_use]
    pub const fn exit_code(self) -> ExitCode {
        match self {
            Self::Operational => ExitCode::Operational,
            Self::Config => ExitCode::UsageOrConfig,
            Self::Safety => ExitCode::SafetyRefusal,
        }
    }

    /// Maps a [`TypeError`] to its corresponding [`ErrorClass`].
    #[must_use]
    pub const fn from_type_error(err: &TypeError) -> Self {
        if err.is_safety_refusal() {
            Self::Safety
        } else {
            Self::Config
        }
    }

    /// Wraps `message` in the [`VspError`] variant matching this [`ErrorClass`].
    #[must_use]
    pub fn into_vsp_error(self, message: String) -> VspError {
        match self {
            Self::Operational => VspError::Operational(message),
            Self::Config => VspError::UsageOrConfig(message),
            Self::Safety => VspError::SafetyRefusal(message),
        }
    }
}

impl PartialOrd for ErrorClass {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ErrorClass {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank().cmp(&other.rank())
    }
}

/// Single structured validation diagnostic with source label, field path, machine code,
/// severity class, and human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationIssue {
    /// File path or logical source label (for example `catalog/extensions.jsonc`).
    pub source: String,
    /// Location path where the issue occurred (empty when at document root).
    pub path: FieldPath,
    /// Stable machine-readable validation code.
    pub code: ValidationCode,
    /// Exit-code severity class (`Safety(5) > Config(4) > Operational(1)`).
    pub class: ErrorClass,
    /// Human-readable error message.
    pub message: String,
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.source.is_empty(), self.path.is_empty()) {
            (true, true) => f.write_str(&self.message),
            (false, true) => write!(f, "{}: {}", self.source, self.message),
            (true, false) => write!(f, "{}: {}", self.path, self.message),
            (false, false) => write!(f, "{}: {}: {}", self.source, self.path, self.message),
        }
    }
}

/// Multi-issue validation error preserving all accumulated [`ValidationIssue`] entries and
/// computing deterministic exit-code precedence (`Safety(5) > Config(4) > Operational(1)`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct ValidationError {
    issues: Vec<ValidationIssue>,
}

impl ValidationError {
    /// Creates a [`ValidationError`] from a list of issues.
    #[must_use]
    pub fn new(issues: Vec<ValidationIssue>) -> Self {
        Self { issues }
    }

    /// Creates a [`ValidationError`] containing a single [`ValidationIssue`].
    #[must_use]
    pub fn single(issue: ValidationIssue) -> Self {
        Self {
            issues: vec![issue],
        }
    }

    /// Returns all accumulated [`ValidationIssue`]s in insertion order.
    #[must_use]
    pub fn issues(&self) -> &[ValidationIssue] {
        &self.issues
    }

    /// Consumes the error and returns the underlying vector of [`ValidationIssue`]s.
    #[must_use]
    pub fn into_issues(self) -> Vec<ValidationIssue> {
        self.issues
    }

    /// Returns the highest-precedence [`ErrorClass`] across all issues
    /// (`Safety(5) > Config(4) > Operational(1)`), defaulting to [`ErrorClass::Config`] if empty.
    #[must_use]
    pub fn highest_class(&self) -> ErrorClass {
        self.issues
            .iter()
            .map(|issue| issue.class)
            .max()
            .unwrap_or(ErrorClass::Config)
    }

    /// Returns the authoritative [`ExitCode`] derived from [`Self::highest_class`].
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        self.highest_class().exit_code()
    }

    /// Converts this multi-issue [`ValidationError`] into a [`VspError`] using
    /// `Safety(5) > Config(4) > Operational(1)` precedence.
    #[must_use]
    pub fn into_vsp_error(self) -> VspError {
        let class = self.highest_class();
        let message = self.to_string();
        class.into_vsp_error(message)
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, issue) in self.issues.iter().enumerate() {
            if idx > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{issue}")?;
        }
        Ok(())
    }
}

impl From<ValidationError> for VspError {
    fn from(err: ValidationError) -> Self {
        err.into_vsp_error()
    }
}

/// Stateful collector aggregating Phase 2 structural (`garde`) and semantic validation issues
/// for a single logical source before emitting a [`ValidationError`].
#[derive(Debug, Clone)]
pub struct ValidationAccumulator {
    source: String,
    issues: Vec<ValidationIssue>,
}

impl ValidationAccumulator {
    /// Creates an empty accumulator bound to `source` (for example a file path).
    #[must_use]
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            issues: Vec::new(),
        }
    }

    /// Returns the logical source label associated with this accumulator.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns `true` when zero issues have been recorded so far.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }

    /// Returns the number of issues currently recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.issues.len()
    }

    /// Returns the slice of recorded [`ValidationIssue`]s.
    #[must_use]
    pub fn issues(&self) -> &[ValidationIssue] {
        &self.issues
    }

    /// Appends a new [`ValidationIssue`] tagged with this accumulator's source label.
    pub fn push(
        &mut self,
        path: FieldPath,
        code: ValidationCode,
        class: ErrorClass,
        message: impl Into<String>,
    ) {
        self.issues.push(ValidationIssue {
            source: self.source.clone(),
            path,
            code,
            class,
            message: message.into(),
        });
    }

    /// Appends a pre-built [`ValidationIssue`] verbatim.
    pub fn push_issue(&mut self, issue: ValidationIssue) {
        self.issues.push(issue);
    }

    /// Records a [`TypeError`] at `path`, automatically preserving its [`ValidationCode`] and
    /// [`ErrorClass`] (`Safety` for exit-5 security newtypes, `Config` for exit-4 types).
    pub fn push_type_error(&mut self, path: FieldPath, err: TypeError) {
        let code = ValidationCode::from_type_error_kind(err.kind());
        let class = ErrorClass::from_type_error(&err);
        self.push(path, code, class, err.message().to_string());
    }

    /// Absorbs every `(path, error)` entry from a [`garde::Report`] with the given
    /// [`ValidationCode`] and [`ErrorClass`].
    pub fn extend_garde(
        &mut self,
        report: garde::Report,
        default_code: ValidationCode,
        class: ErrorClass,
    ) {
        for (path, err) in report.iter() {
            self.issues.push(ValidationIssue {
                source: self.source.clone(),
                path: FieldPath::from_garde_path(path),
                code: default_code,
                class,
                message: err.message().to_string(),
            });
        }
    }

    /// Absorbs every `(path, error)` entry from a [`garde::Report`] under a parent `prefix` path.
    pub fn extend_garde_at(
        &mut self,
        prefix: &FieldPath,
        report: garde::Report,
        default_code: ValidationCode,
        class: ErrorClass,
    ) {
        for (path, err) in report.iter() {
            let child = FieldPath::from_garde_path(path);
            let combined = if prefix.is_empty() {
                child
            } else if child.is_empty() {
                prefix.clone()
            } else {
                prefix.join(&child)
            };
            self.issues.push(ValidationIssue {
                source: self.source.clone(),
                path: combined,
                code: default_code,
                class,
                message: err.message().to_string(),
            });
        }
    }

    /// Appends an iterator of pre-built [`ValidationIssue`]s.
    pub fn extend_issues(&mut self, issues: impl IntoIterator<Item = ValidationIssue>) {
        self.issues.extend(issues);
    }

    /// Non-consuming stage gate: returns `Ok(())` when no issues have been recorded yet, or
    /// `Err(ValidationError)` containing all issues accumulated so far.
    ///
    /// Use this between Stage 1 (structural/newtype checks) and Stage 2 (policy/deny-list checks)
    /// so Stage 1 config errors (`exit 4`) always short-circuit before Stage 2 (`exit 5`).
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] if one or more issues have been accumulated.
    pub fn checkpoint(&self) -> Result<(), ValidationError> {
        if self.issues.is_empty() {
            Ok(())
        } else {
            Err(ValidationError::new(self.issues.clone()))
        }
    }

    /// Same as [`Self::checkpoint`], mapping directly into [`VspError`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError`] with precedence `Safety(5) > Config(4) > Operational(1)`.
    pub fn checkpoint_vsp(&self) -> VspResult<()> {
        self.checkpoint().map_err(ValidationError::into_vsp_error)
    }

    /// Consumes the accumulator, returning `Ok(())` if empty or `Err(ValidationError)` otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] if one or more issues were recorded.
    pub fn finish(self) -> Result<(), ValidationError> {
        if self.issues.is_empty() {
            Ok(())
        } else {
            Err(ValidationError::new(self.issues))
        }
    }

    /// Consumes the accumulator, mapping any accumulated issues directly into [`VspError`].
    ///
    /// # Errors
    ///
    /// Returns [`VspError`] with precedence `Safety(5) > Config(4) > Operational(1)`.
    pub fn finish_vsp(self) -> VspResult<()> {
        self.finish().map_err(ValidationError::into_vsp_error)
    }
}

/// Deserializes `T` via `serde_path_to_error::deserialize`, converting any schema or type error
/// into a path-indexed [`ValidationError`].
///
/// # Errors
///
/// Returns [`ValidationError`] carrying the exact [`FieldPath`] reported by
/// `serde_path_to_error`.
pub fn deserialize_with_path<'de, T, D>(
    deserializer: D,
    source: &str,
    class: ErrorClass,
) -> Result<T, ValidationError>
where
    T: DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    serde_path_to_error::deserialize(deserializer).map_err(|err| {
        let path = FieldPath::from_serde_path(err.path());
        let inner = err.into_inner();
        let message = inner.to_string();
        let code = if message.contains("unknown field") {
            ValidationCode::UnknownField
        } else if message.contains("missing field") {
            ValidationCode::MissingRequired
        } else {
            ValidationCode::SchemaType
        };
        ValidationError::single(ValidationIssue {
            source: source.to_string(),
            path,
            code,
            class,
            message,
        })
    })
}
