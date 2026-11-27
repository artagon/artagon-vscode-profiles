//! Neutral JSONC and strict JSON parsing helpers shared across v2.2 and legacy loaders,
//! lossless CST merging, validation, and CLI commands.
//!
//! Typed deserialization helpers ([`parse_jsonc_typed`], [`parse_jsonc_bytes`],
//! [`read_strict_json_typed`], [`parse_strict_json_bytes_typed`]) use `serde_path_to_error`
//! to attach exact JSON/JSONC field paths while preserving per-loader exit-code mapping
//! (`Operational` exit `1` for I/O and syntax errors vs `UsageOrConfig` exit `4` for schema
//! errors).

use std::fs;
use std::path::Path;

use jsonc_parser::ParseOptions;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::exit_codes::{VspError, VspResult};
use crate::validation::{ErrorClass, FieldPath};

/// Returns the canonical `jsonc-parser` options used across `vsp`:
/// allows `//` and `/* */` comments and trailing commas while rejecting unquoted property names.
#[must_use]
pub const fn default_parse_options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
    }
}

/// Parses a JSONC string strictly as a single JSON value.
///
/// Allows `//` and `/* */` comments and trailing commas while rejecting empty
/// documents, trailing tokens, and syntax errors.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if the input fails JSONC parsing or contains no value.
pub fn parse_jsonc_value(input: &str, label: &str) -> VspResult<Value> {
    let options = default_parse_options();
    let parsed = jsonc_parser::parse_to_serde_value(input, &options)
        .map_err(|err| VspError::Operational(format!("{label}: JSONC parse error: {err}")))?;
    parsed.ok_or_else(|| {
        VspError::Operational(format!("{label}: empty JSONC document (expected a value)"))
    })
}

/// Parses a JSONC string into a strongly typed `T` with exact `serde_path_to_error` field paths.
///
/// # Errors
///
/// - [`VspError::Operational`] (exit `1`): JSONC syntax error or empty document.
/// - [`VspError::UsageOrConfig`] (exit `4`): schema, type, missing-field, or unknown-field error.
pub fn parse_jsonc_typed<T: DeserializeOwned>(text: &str, label: &str) -> VspResult<T> {
    let val = parse_jsonc_value(text, label)?;
    deserialize_value_with_path(val, label, ErrorClass::Config)
}

/// Parses a UTF-8 JSONC byte slice into a strongly typed `T` with exact `serde_path_to_error`
/// field paths.
///
/// # Errors
///
/// Returns [`VspError::Operational`] on invalid UTF-8 or JSONC syntax errors, or
/// [`VspError::UsageOrConfig`] if the parsed document fails schema deserialization into `T`.
pub fn parse_jsonc_bytes<T: DeserializeOwned>(bytes: &[u8], label: &str) -> VspResult<T> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| VspError::Operational(format!("{label}: invalid UTF-8: {err}")))?;
    parse_jsonc_typed(text, label)
}

/// Parses a JSONC file strictly as a single JSON object and strips `$schema` and `@extends`.
///
/// Matches `compiler_parse_jsonc_object` in `scripts/lib/compiler.sh`.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if the file cannot be read, fails JSONC parsing,
/// or does not have an object root.
pub fn parse_jsonc_settings_object(path: &Path) -> VspResult<Map<String, Value>> {
    let raw = fs::read_to_string(path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", path.display()))
    })?;
    let Value::Object(mut map) = parse_jsonc_value(&raw, &path.display().to_string())? else {
        return Err(VspError::Operational(format!(
            "{}: expected a single JSON object",
            path.display()
        )));
    };
    map.remove("$schema");
    map.remove("@extends");
    Ok(map)
}

/// Parses a strict JSON string (comments, trailing commas, and trailing tokens disallowed) into
/// a typed value `T` with exact `serde_path_to_error` field paths.
///
/// Syntax errors always return [`VspError::Operational`] (exit `1`); schema/type errors map
/// through `schema_class` (`Config` -> exit `4`, `Operational` -> exit `1`, `Safety` -> exit `5`).
///
/// # Errors
///
/// Returns [`VspError::Operational`] on JSON syntax errors or `schema_class` on schema mismatch.
pub fn parse_strict_json_str_typed<T: DeserializeOwned>(
    raw: &str,
    label: &str,
    schema_class: ErrorClass,
) -> VspResult<T> {
    let val: Value = serde_json::from_str(raw).map_err(|err| {
        VspError::Operational(format!("failed to parse strict JSON {label}: {err}"))
    })?;
    deserialize_value_with_path(val, label, schema_class)
}

/// Parses a UTF-8 strict JSON byte slice into a typed value `T` with exact
/// `serde_path_to_error` field paths.
///
/// # Errors
///
/// Returns [`VspError::Operational`] on invalid UTF-8 or JSON syntax errors, or `schema_class`
/// on schema deserialization errors.
pub fn parse_strict_json_bytes_typed<T: DeserializeOwned>(
    bytes: &[u8],
    label: &str,
    schema_class: ErrorClass,
) -> VspResult<T> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|err| VspError::Operational(format!("{label}: invalid UTF-8: {err}")))?;
    parse_strict_json_str_typed(raw, label, schema_class)
}

/// Parses a strict `.json` file (comments and trailing commas disallowed) into a typed value
/// with exact `serde_path_to_error` field paths.
///
/// Preserves the legacy operational exit-code contract (exit `1` on read, syntax, or schema
/// errors); use [`read_strict_json_typed`] when schema errors should exit `4` (`UsageOrConfig`).
///
/// # Errors
///
/// Returns [`VspError::Operational`] if reading or JSON deserialization fails.
pub fn read_strict_json<T: DeserializeOwned>(path: &Path) -> VspResult<T> {
    let raw = fs::read_to_string(path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", path.display()))
    })?;
    parse_strict_json_str_typed(&raw, &path.display().to_string(), ErrorClass::Operational)
}

/// Parses a strict `.json` file (comments and trailing commas disallowed) into a typed value
/// with exact `serde_path_to_error` field paths.
///
/// - I/O and strict JSON syntax errors return [`VspError::Operational`] (exit `1`).
/// - Schema, type, missing-field, and unknown-field errors return [`VspError::UsageOrConfig`]
///   (exit `4`) with the exact JSON field path.
///
/// # Errors
///
/// Returns [`VspError::Operational`] on I/O or syntax failure, or [`VspError::UsageOrConfig`] on
/// schema mismatch.
pub fn read_strict_json_typed<T: DeserializeOwned>(path: &Path) -> VspResult<T> {
    let raw = fs::read_to_string(path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", path.display()))
    })?;
    parse_strict_json_str_typed(&raw, &path.display().to_string(), ErrorClass::Config)
}

/// Parses a strict `.json` file into a raw [`Value`], verifying the expected root type.
///
/// # Errors
///
/// Returns [`VspError::Operational`] if reading fails, JSON parsing fails, or the root
/// type does not match `expect_array`.
pub fn read_strict_json_value(path: &Path, expect_array: bool) -> VspResult<Value> {
    let raw = fs::read_to_string(path).map_err(|err| {
        VspError::Operational(format!("failed to read {}: {err}", path.display()))
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|err| {
        VspError::Operational(format!(
            "failed to parse strict JSON {}: {err}",
            path.display()
        ))
    })?;
    if expect_array && !val.is_array() {
        return Err(VspError::Operational(format!(
            "{}: expected single JSON array",
            path.display()
        )));
    }
    if !expect_array && !val.is_object() {
        return Err(VspError::Operational(format!(
            "{}: expected single JSON object",
            path.display()
        )));
    }
    Ok(val)
}

fn deserialize_value_with_path<T: DeserializeOwned>(
    val: Value,
    label: &str,
    schema_class: ErrorClass,
) -> VspResult<T> {
    serde_path_to_error::deserialize(val).map_err(|err| {
        let path = FieldPath::from_serde_path(err.path());
        let inner = err.into_inner();
        let message = if path.is_empty() {
            format!("{label}: schema error: {inner}")
        } else {
            format!("{label}: schema error at `{path}`: {inner}")
        };
        schema_class.into_vsp_error(message)
    })
}
