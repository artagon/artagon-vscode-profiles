//! Compatibility helpers for legacy pin overrides and retired v2 layout detection.
//!
//! The v2 `modules/` + `profiles/` repository layout has been retired in favor of the
//! consolidated `packs/` + `presets.jsonc` + `catalog/` + `vsp.lock.json` layout loaded by
//! [`crate::schema_loader`]. This module retains:
//!
//! - [`is_valid_legacy_root`] and [`is_retired_legacy_catalog_dir`] to detect retired v2
//!   catalog directories passed via `--catalog` / `VSPCLI_ROOT` and fail closed with
//!   [`retired_legacy_layout_error`] (Decision D3).
//! - [`load_pins_state`] to parse explicit `ARTAGON_VSCODE_PINS_FILE` overrides into
//!   [`PinsLoadState`] through strict `#[serde(deny_unknown_fields)]` wire DTO validation.
//! - Re-exports of neutral JSON/JSONC parsing helpers from [`crate::jsonc`].

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, DefaultOnNull};

use crate::exit_codes::{VspError, VspResult};
pub use crate::jsonc::{
    parse_jsonc_settings_object, parse_jsonc_typed, parse_jsonc_value, parse_strict_json_str_typed,
    read_strict_json, read_strict_json_typed, read_strict_json_value,
};
use crate::model::{ExtensionPin, ExtensionPinsManifest, PinVsixUrl, PinsLoadState};
use crate::settings::RuntimeSettings;
use crate::types::{Rfc3339Timestamp, SemverVersion, Sha256Hex};
use crate::validation::{ErrorClass, FieldPath, ValidationAccumulator};

const fn default_legacy_version() -> u32 {
    1
}

/// Strict Phase 1 wire DTO for a single pin entry inside `catalog/extension-pins.json`
/// or an explicit `ARTAGON_VSCODE_PINS_FILE` override.
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLegacyExtensionPinDto {
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    sha256: String,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    version: String,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    vsix_url: String,
    #[serde(default)]
    #[garde(skip)]
    verified_at: Option<String>,
}

/// Strict Phase 1 wire DTO for `catalog/extension-pins.json` or an explicit
/// `ARTAGON_VSCODE_PINS_FILE` override.
#[serde_as]
#[derive(Debug, Clone, Deserialize, Validate, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawLegacyExtensionPinsManifestDto {
    #[serde(default = "default_legacy_version")]
    #[garde(skip)]
    version: u32,
    #[serde(default)]
    #[garde(skip)]
    note: Option<String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(skip)]
    pin_required: bool,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    #[garde(dive)]
    pins: BTreeMap<String, RawLegacyExtensionPinDto>,
}

/// Returns `true` if `dir` looks like a complete retired v2 legacy catalog root containing
/// `catalog/extensions.json`, `modules/`, and `profiles/`.
#[must_use]
pub fn is_valid_legacy_root(dir: &Path) -> bool {
    dir.join("catalog/extensions.json").is_file()
        && dir.join("modules").is_dir()
        && dir.join("profiles").is_dir()
}

/// Returns `true` if `dir` exhibits markers of the retired v2 legacy layout
/// (`modules/`, `profiles/`, or `catalog/extensions.json`) without the required v3 `packs/`
/// layout markers.
#[must_use]
pub fn is_retired_legacy_catalog_dir(dir: &Path) -> bool {
    is_valid_legacy_root(dir)
        || dir.join("modules").is_dir()
        || dir.join("profiles").is_dir()
        || dir.join("catalog/extensions.json").is_file()
}

/// Constructs the fail-closed Decision D3 configuration error (`ExitCode::UsageOrConfig`, exit `4`)
/// emitted when `--catalog` or `VSPCLI_ROOT` points to a retired v2 `modules/` + `profiles/`
/// checkout instead of the consolidated `packs/` layout.
#[must_use]
pub fn retired_legacy_layout_error(dir: &Path) -> VspError {
    VspError::UsageOrConfig(format!(
        "unsupported retired legacy catalog layout at {}: the v2 modules/ + profiles/ layout has been retired; migrate this catalog to the required packs/ layout (packs/, presets.jsonc, catalog/extensions.jsonc, catalog/policy.jsonc, and vsp.lock.json)",
        dir.display()
    ))
}

/// Loads `extension-pins.json` (or an explicit `ARTAGON_VSCODE_PINS_FILE` override) into a
/// [`PinsLoadState`] without silently ignoring errors.
#[must_use]
pub fn load_pins_state(path: &Path) -> PinsLoadState {
    if !path.is_file() {
        return PinsLoadState::Missing(path.to_path_buf());
    }
    let allow_test_urls = RuntimeSettings::from_env().allow_test_pin_urls;
    let raw_str = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            return PinsLoadState::Invalid {
                path: path.to_path_buf(),
                error: err.to_string(),
            };
        }
    };
    let label = path.display().to_string();
    let raw: RawLegacyExtensionPinsManifestDto =
        match parse_strict_json_str_typed(&raw_str, &label, ErrorClass::Config) {
            Ok(dto) => dto,
            Err(err) => {
                return PinsLoadState::Invalid {
                    path: path.to_path_buf(),
                    error: err.to_string(),
                };
            }
        };

    match convert_raw_extension_pins(raw, &label, allow_test_urls) {
        Ok(manifest) => PinsLoadState::Loaded(manifest),
        Err(err) => PinsLoadState::Invalid {
            path: path.to_path_buf(),
            error: err.to_string(),
        },
    }
}

fn convert_raw_extension_pins(
    raw: RawLegacyExtensionPinsManifestDto,
    label: &str,
    allow_test_urls: bool,
) -> VspResult<ExtensionPinsManifest> {
    let mut acc = ValidationAccumulator::new(label);
    let pins_root = FieldPath::from_key("pins");
    let mut pins = BTreeMap::new();

    for (ext_id, raw_pin) in raw.pins {
        let pin_path = pins_root.with_key(&ext_id);
        let before = acc.len();

        let version = match SemverVersion::parse(&raw_pin.version) {
            Ok(v) => Some(v),
            Err(err) => {
                acc.push_type_error(pin_path.with_key("version"), err);
                None
            }
        };

        let sha256 = if raw_pin.sha256.is_empty() {
            None
        } else {
            match Sha256Hex::try_new(&raw_pin.sha256) {
                Ok(s) => Some(s),
                Err(err) => {
                    acc.push_type_error(pin_path.with_key("sha256"), err);
                    None
                }
            }
        };

        let vsix_url = if raw_pin.vsix_url.is_empty() {
            None
        } else {
            match PinVsixUrl::parse(&raw_pin.vsix_url, allow_test_urls) {
                Ok(u) => Some(u),
                Err(err) => {
                    acc.push_type_error(pin_path.with_key("vsix_url"), err);
                    None
                }
            }
        };

        let verified_at = match raw_pin.verified_at.as_deref() {
            None => None,
            Some(ts) => match Rfc3339Timestamp::parse(ts) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    acc.push_type_error(pin_path.with_key("verified_at"), err);
                    None
                }
            },
        };

        if acc.len() == before {
            if let Some(version) = version {
                pins.insert(
                    ext_id,
                    ExtensionPin {
                        sha256,
                        version,
                        vsix_url,
                        verified_at,
                    },
                );
            }
        }
    }

    acc.finish_vsp()?;

    Ok(ExtensionPinsManifest {
        version: raw.version,
        note: raw.note,
        pin_required: raw.pin_required,
        pins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit_codes::ExitCode;
    use tempfile::TempDir;

    #[test]
    fn retired_legacy_layout_detection_and_error_message() {
        let tmp = TempDir::new().expect("tmp");
        assert!(!is_valid_legacy_root(tmp.path()));
        assert!(!is_retired_legacy_catalog_dir(tmp.path()));

        fs::create_dir_all(tmp.path().join("catalog")).expect("mkdir catalog");
        fs::create_dir_all(tmp.path().join("modules/capabilities/demo")).expect("mkdir modules");
        fs::create_dir_all(tmp.path().join("profiles/demo")).expect("mkdir profiles");
        fs::write(
            tmp.path().join("catalog/extensions.json"),
            r#"{"version":1,"extensions":{}}"#,
        )
        .expect("write extensions");

        assert!(is_valid_legacy_root(tmp.path()));
        assert!(is_retired_legacy_catalog_dir(tmp.path()));

        let err = retired_legacy_layout_error(tmp.path());
        assert_eq!(err.exit_code(), ExitCode::UsageOrConfig);
        let msg = err.to_string();
        assert!(msg.contains("retired legacy catalog layout"), "{msg}");
        assert!(msg.contains("packs/"), "{msg}");
        assert!(msg.contains("presets.jsonc"), "{msg}");
    }
}
