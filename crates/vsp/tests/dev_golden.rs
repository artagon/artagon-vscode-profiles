//! Integration tests for `vsp dev golden --check` and `vsp dev golden --write`.
//!
//! Verifies:
//! 1. Untouched checkout passes `--check` (and default no-flag invocation) with exit `0`.
//! 2. `--write` atomically reproduces `v2_1_golden_sha256.json` byte-for-byte on unchanged input.
//! 3. Mutating pack settings (top-level and nested `[language]` keys) or extensions fails
//!    `--check` non-zero and prints exact preset, affected aliases, moved digests, and key paths.
//! 4. `--write --dry-run` reports diffs and planned updates with zero file mutations; `--write`
//!    re-baselines atomically and reverting restores exact original bytes.
//! 5. Verified companion baseline (`v2_1_golden_baseline.json`), SHA-256-verified embedded
//!    fallback when absent, rejection of tampered baselines, and non-canonical formatting detection.
//! 6. Interrupted/failing writes (read-only staging directory, directory collision, symlink refusal)
//!    leave `v2_1_golden_sha256.json` byte-for-byte intact with zero stray temp files.
//! 7. CLI flag conflict guardrails (`--check --write` -> exit `4`), `GoldenAction` validation,
//!    exact `--json` wire keys, and Draft 2020-12 JSON Schema generation on all DTOs.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use schemars::schema_for;
use serde_json::{json, Map, Value};
use tempfile::TempDir;

use vsp::dev_ops::{DevGoldenOptions, DevGoldenReportDto, GoldenAction};
use vsp::exit_codes::ExitCode;
use vsp::resolver::{
    diff_resolved_preset, GoldenAggregateDiff, GoldenBaselineSnapshot, GoldenChangeKind,
    GoldenDigestPair, GoldenOracleCounts, GoldenOracleFixture, GoldenPresetDiff, GoldenSettingDiff,
    ResolvedPresetSnapshot, GOLDEN_BASELINE_REL_PATH, GOLDEN_FIXTURE_REL_PATH,
};

fn vsp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vsp")
}

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("crates/vsp lives two levels below repo root")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {}: {e}", dst.display()));
    for entry in fs::read_dir(src).unwrap_or_else(|e| panic!("readdir {}: {e}", src.display())) {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ty.is_file() {
            fs::copy(entry.path(), &target).unwrap_or_else(|e| {
                panic!(
                    "copy {} -> {}: {e}",
                    entry.path().display(),
                    target.display()
                )
            });
        }
    }
}

/// Copies the canonical v2.2 catalog and golden fixtures into an isolated `TempDir`.
fn stage_temp_repo(include_baseline: bool) -> TempDir {
    let root = repo_root();
    let tmp = TempDir::new().expect("tempdir");

    copy_dir_recursive(&root.join("catalog"), &tmp.path().join("catalog"));
    copy_dir_recursive(&root.join("packs"), &tmp.path().join("packs"));
    for rel in ["presets.jsonc", "vsp.lock.json"] {
        fs::copy(root.join(rel), tmp.path().join(rel))
            .unwrap_or_else(|e| panic!("copy {rel}: {e}"));
    }

    let fixtures_dir = tmp.path().join("crates/vsp/tests/fixtures");
    fs::create_dir_all(&fixtures_dir).expect("mkdir fixtures");
    fs::copy(
        root.join(GOLDEN_FIXTURE_REL_PATH),
        tmp.path().join(GOLDEN_FIXTURE_REL_PATH),
    )
    .expect("copy golden fixture");
    if include_baseline {
        fs::copy(
            root.join(GOLDEN_BASELINE_REL_PATH),
            tmp.path().join(GOLDEN_BASELINE_REL_PATH),
        )
        .expect("copy golden baseline");
    }

    tmp
}

fn hermetic_vsp(sandbox: &Path) -> Command {
    for sub in ["home", "config", "state", "cache"] {
        fs::create_dir_all(sandbox.join(sub)).expect("mkdir sandbox");
    }
    let mut cmd = Command::new(vsp_bin());
    cmd.env("HOME", sandbox.join("home"))
        .env("XDG_CONFIG_HOME", sandbox.join("config"))
        .env("XDG_STATE_HOME", sandbox.join("state"))
        .env("XDG_CACHE_HOME", sandbox.join("cache"))
        .env_remove("VSP_COMPAT_VSPCLI")
        .env_remove("VSPCLI_ROOT")
        .env_remove("XDG_BIN_HOME");
    cmd
}

fn assert_exit(out: &Output, expected: i32, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(expected),
        "{ctx}: expected exit {expected}, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid stdout JSON ({err}):\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        )
    })
}

fn assert_exact_keys(val: &Value, expected: &[&str], label: &str) {
    let obj = val
        .as_object()
        .unwrap_or_else(|| panic!("{label}: expected JSON object, got {val}"));
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(
        actual, expected_set,
        "{label}: wire JSON key mismatch\nactual:   {actual:?}\nexpected: {expected_set:?}\npayload:  {val}"
    );
}

#[test]
fn dev_golden_check_passes_on_untouched_checkout_default_and_explicit_and_json() {
    let sb = TempDir::new().expect("sandbox");
    let root = repo_root();
    let root_str = root.to_str().expect("utf8");

    // Explicit --check
    let explicit = hermetic_vsp(sb.path())
        .args(["--catalog", root_str, "dev", "golden", "--check"])
        .output()
        .expect("dev golden --check");
    assert_exit(&explicit, 0, "dev golden --check");
    let stdout = String::from_utf8_lossy(&explicit.stdout);
    assert!(
        stdout.contains("ok: golden fixture is in sync")
            && stdout.contains("15 canonical presets")
            && stdout.contains("22 legacy aliases")
            && stdout.contains("37 dist digests"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        explicit.stderr.is_empty(),
        "stderr must be empty on clean check"
    );

    // Default (no --check or --write flag) behaves as --check
    let default_mode = hermetic_vsp(sb.path())
        .args(["--catalog", root_str, "dev", "golden"])
        .output()
        .expect("dev golden default");
    assert_exit(&default_mode, 0, "dev golden default");
    assert_eq!(default_mode.stdout, explicit.stdout);

    // --json envelope wire keys
    let json_out = hermetic_vsp(sb.path())
        .args(["--catalog", root_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("dev golden --check --json");
    assert_exit(&json_out, 0, "dev golden --check --json");
    let val = stdout_json(&json_out);
    assert_exact_keys(
        &val,
        &[
            "aggregateDiffs",
            "baselinePath",
            "drifts",
            "dryRun",
            "fixturePath",
            "inSync",
            "mode",
            "presetDiffs",
            "updated",
        ],
        "DevGoldenReportDto",
    );
    assert_eq!(val["inSync"], true);
    assert_eq!(val["mode"], "check");
    assert_eq!(val["dryRun"], false);
    assert_eq!(val["fixturePath"], GOLDEN_FIXTURE_REL_PATH);
    assert_eq!(val["baselinePath"], GOLDEN_BASELINE_REL_PATH);
    assert_eq!(val["presetDiffs"], json!([]));
    assert_eq!(val["aggregateDiffs"], json!([]));
    assert_eq!(val["drifts"], json!([]));
    assert_eq!(val["updated"], json!([]));
}

#[test]
fn dev_golden_write_reproduces_fixture_byte_for_byte_on_unchanged_input() {
    let sb = TempDir::new().expect("sandbox");
    let repo = stage_temp_repo(true);
    let repo_str = repo.path().to_str().expect("utf8");

    let fixture_path = repo.path().join(GOLDEN_FIXTURE_REL_PATH);
    let baseline_path = repo.path().join(GOLDEN_BASELINE_REL_PATH);
    let orig_fixture = fs::read(&fixture_path).expect("read original fixture");
    let orig_baseline = fs::read(&baseline_path).expect("read original baseline");

    let write_out = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--write", "--json"])
        .output()
        .expect("dev golden --write");
    assert_exit(&write_out, 0, "dev golden --write on unchanged");
    let val = stdout_json(&write_out);
    assert_eq!(val["inSync"], true);
    assert_eq!(val["mode"], "write");
    assert_eq!(val["updated"], json!([]));

    assert_eq!(
        fs::read(&fixture_path).expect("read rewritten fixture"),
        orig_fixture,
        "vsp dev golden --write must reproduce v2_1_golden_sha256.json byte-for-byte"
    );
    assert_eq!(
        fs::read(&baseline_path).expect("read rewritten baseline"),
        orig_baseline,
        "vsp dev golden --write must reproduce v2_1_golden_baseline.json byte-for-byte"
    );

    // Removing the companion baseline and running --write recreates it byte-for-byte while
    // keeping v2_1_golden_sha256.json byte-identical.
    fs::remove_file(&baseline_path).expect("remove baseline");
    let recreate = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--write", "--json"])
        .output()
        .expect("dev golden --write recreate baseline");
    assert_exit(&recreate, 0, "dev golden --write recreate baseline");
    let recreate_val = stdout_json(&recreate);
    assert_eq!(recreate_val["updated"], json!([GOLDEN_BASELINE_REL_PATH]));
    assert_eq!(
        fs::read(&fixture_path).expect("read fixture after recreate"),
        orig_fixture
    );
    assert_eq!(
        fs::read(&baseline_path).expect("read recreated baseline"),
        orig_baseline
    );
}

#[test]
fn dev_golden_mutating_pack_key_reports_exact_preset_and_key_path_and_roundtrips() {
    let sb = TempDir::new().expect("sandbox");
    let repo = stage_temp_repo(true);
    let repo_str = repo.path().to_str().expect("utf8");

    let fixture_path = repo.path().join(GOLDEN_FIXTURE_REL_PATH);
    let orig_fixture = fs::read(&fixture_path).expect("orig fixture");

    // Mutate packs/rust.jsonc:
    //  1) flip top-level setting key `rust-analyzer.inlayHints.closureCaptureHints.enable` true -> false
    //  2) add nested language-block key `[rust].editor.insertSpaces = true`
    //  3) add an extension `example.synthetic-rust-tool`
    let rust_pack_path = repo.path().join("packs/rust.jsonc");
    let orig_rust_pack = fs::read_to_string(&rust_pack_path).expect("read rust pack");
    assert!(
        orig_rust_pack.contains("\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true"),
        "expected closureCaptureHints key in packs/rust.jsonc"
    );
    let mutated = orig_rust_pack
        .replace(
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true",
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": false",
        )
        .replace(
            "\"[rust]\": {",
            "\"[rust]\": {\n        \"editor.insertSpaces\": true,",
        )
        .replace(
            "\"rust-lang.rust-analyzer\",\n      \"vadimcn.vscode-lldb\"",
            "\"rust-lang.rust-analyzer\",\n      \"example.synthetic-rust-tool\",\n      \"vadimcn.vscode-lldb\"",
        );
    assert_ne!(mutated, orig_rust_pack);
    fs::write(&rust_pack_path, &mutated).expect("write mutated rust pack");

    // 1. Human `--check` fails with exit 1 and names preset, aliases, digests, and exact key paths.
    let check_human = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--check"])
        .output()
        .expect("dev golden --check human");
    assert_exit(&check_human, 1, "dev golden --check mutated human");
    let stderr = String::from_utf8_lossy(&check_human.stderr);
    for needle in [
        "drift: preset 'rust'",
        "rust-profile-crisp.code-profile",
        "rust-profile-retina.code-profile",
        "merged_settings:",
        "profile_extensions:",
        "canonical_bundle:",
        "+ [rust].editor.insertSpaces: true",
        "~ rust-analyzer.inlayHints.closureCaptureHints.enable: true -> false",
        "+ example.synthetic-rust-tool",
        "exports_sha256sums_15_sha256",
        "dist_sha256sums_sha256",
    ] {
        assert!(
            stderr.contains(needle),
            "expected stderr to contain {needle:?}, got:\n{stderr}"
        );
    }

    // 2. JSON `--check` reports structured per-preset key diffs and exact wire keys.
    let check_json = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("dev golden --check json");
    assert_exit(&check_json, 1, "dev golden --check mutated json");
    let val = stdout_json(&check_json);
    assert_eq!(val["inSync"], false);
    assert_eq!(val["mode"], "check");

    let preset_diffs = val["presetDiffs"].as_array().expect("presetDiffs array");
    assert_eq!(
        preset_diffs.len(),
        1,
        "only the rust preset should move: {val}"
    );
    let rust_diff = &preset_diffs[0];
    assert_exact_keys(
        rust_diff,
        &[
            "affectedAliases",
            "baselineVerified",
            "bundleDigest",
            "extensionsAdded",
            "extensionsDigest",
            "extensionsRemoved",
            "extensionsReordered",
            "preset",
            "settingDiffs",
            "settingsDigest",
        ],
        "GoldenPresetDiff",
    );
    assert_eq!(rust_diff["preset"], "rust");
    assert_eq!(rust_diff["baselineVerified"], true);
    assert_eq!(
        rust_diff["affectedAliases"],
        json!([
            "rust-profile-crisp.code-profile",
            "rust-profile-retina.code-profile"
        ])
    );
    assert_eq!(
        rust_diff["extensionsAdded"],
        json!(["example.synthetic-rust-tool"])
    );
    assert_eq!(rust_diff["extensionsRemoved"], json!([]));
    assert_eq!(rust_diff["extensionsReordered"], false);

    let setting_diffs = rust_diff["settingDiffs"].as_array().expect("settingDiffs");
    assert_eq!(
        setting_diffs.len(),
        2,
        "expected 2 setting diffs: {rust_diff}"
    );
    assert_eq!(
        setting_diffs[0],
        json!({
            "after": true,
            "key": "[rust].editor.insertSpaces",
            "kind": "added"
        })
    );
    assert_eq!(
        setting_diffs[1],
        json!({
            "after": false,
            "before": true,
            "key": "rust-analyzer.inlayHints.closureCaptureHints.enable",
            "kind": "changed"
        })
    );

    let agg_diffs = val["aggregateDiffs"].as_array().expect("aggregateDiffs");
    assert_eq!(agg_diffs.len(), 2);
    assert_exact_keys(
        &agg_diffs[0],
        &["actual", "expected", "name"],
        "GoldenAggregateDiff",
    );

    // 3. `--write --dry-run` performs ZERO writes while reporting exact planned updates & diffs.
    let dry_run = hermetic_vsp(sb.path())
        .args([
            "--catalog",
            repo_str,
            "--dry-run",
            "dev",
            "golden",
            "--write",
            "--json",
        ])
        .output()
        .expect("dev golden --write --dry-run");
    assert_exit(&dry_run, 0, "dev golden --write --dry-run");
    let dry_val = stdout_json(&dry_run);
    assert_eq!(dry_val["dryRun"], true);
    assert_eq!(dry_val["mode"], "dry_run");
    assert_eq!(dry_val["inSync"], false);
    assert_eq!(
        dry_val["updated"],
        json!([GOLDEN_FIXTURE_REL_PATH, GOLDEN_BASELINE_REL_PATH])
    );
    assert_eq!(
        fs::read(&fixture_path).expect("fixture after dry-run"),
        orig_fixture,
        "--write --dry-run must not modify v2_1_golden_sha256.json"
    );

    // 4. Real `--write` prints the per-preset diff, atomically re-baselines, and passes `--check`.
    let wrote = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--write"])
        .output()
        .expect("dev golden --write");
    assert_exit(&wrote, 0, "dev golden --write mutated");
    let write_stdout = String::from_utf8_lossy(&wrote.stdout);
    assert!(
        write_stdout.contains("re-baselined: preset 'rust'")
            && write_stdout.contains("rust-analyzer.inlayHints.closureCaptureHints.enable")
            && write_stdout.contains("[rust].editor.insertSpaces")
            && write_stdout.contains("updated:"),
        "expected diff summary during --write, got:\n{write_stdout}"
    );
    assert_ne!(
        fs::read(&fixture_path).expect("fixture after write"),
        orig_fixture
    );

    let recheck = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--check"])
        .output()
        .expect("dev golden --check after write");
    assert_exit(&recheck, 0, "dev golden --check after re-baseline");

    // 5. Reverting the pack edit and running `--write` restores v2_1_golden_sha256.json byte-for-byte.
    fs::write(&rust_pack_path, &orig_rust_pack).expect("restore rust pack");
    let reverted = hermetic_vsp(sb.path())
        .args(["--catalog", repo_str, "dev", "golden", "--write"])
        .output()
        .expect("dev golden --write revert");
    assert_exit(&reverted, 0, "dev golden --write revert");
    assert_eq!(
        fs::read(&fixture_path).expect("fixture after revert"),
        orig_fixture,
        "reverting pack edit and running --write must restore v2_1_golden_sha256.json byte-for-byte"
    );
}

#[test]
fn dev_golden_embedded_fallback_tampered_baseline_and_formatting_drift() {
    let sb = TempDir::new().expect("sandbox");

    // Case A: companion baseline absent -> SHA-256-verified embedded fallback still computes key diffs.
    let no_baseline_repo = stage_temp_repo(false);
    let nb_str = no_baseline_repo.path().to_str().expect("utf8");
    let rust_pack = no_baseline_repo.path().join("packs/rust.jsonc");
    let raw = fs::read_to_string(&rust_pack).expect("read rust pack");
    fs::write(
        &rust_pack,
        raw.replace(
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true",
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": false",
        ),
    )
    .expect("mutate rust pack");

    let fallback_out = hermetic_vsp(sb.path())
        .args(["--catalog", nb_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("fallback check");
    assert_exit(&fallback_out, 1, "embedded fallback check");
    let fb_val = stdout_json(&fallback_out);
    assert_eq!(fb_val["presetDiffs"][0]["preset"], "rust");
    assert_eq!(fb_val["presetDiffs"][0]["baselineVerified"], true);
    assert_eq!(
        fb_val["presetDiffs"][0]["settingDiffs"][0]["key"],
        "rust-analyzer.inlayHints.closureCaptureHints.enable"
    );

    // Case B: tampered companion baseline -> refuses to trust unverified baseline (baselineVerified=false).
    let tampered_repo = stage_temp_repo(true);
    let tr_str = tampered_repo.path().to_str().expect("utf8");
    let baseline_path = tampered_repo.path().join(GOLDEN_BASELINE_REL_PATH);
    let mut baseline_doc: Value =
        serde_json::from_str(&fs::read_to_string(&baseline_path).expect("read baseline"))
            .expect("parse baseline");
    baseline_doc["presets"]["rust"]["settings"]["forged.setting"] = json!(true);
    fs::write(
        &baseline_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&baseline_doc).expect("ser")
        ),
    )
    .expect("write tampered baseline");

    // Even with unmutated packs, a tampered baseline fails --check!
    let tampered_unmutated = hermetic_vsp(sb.path())
        .args(["--catalog", tr_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("tampered unmutated check");
    assert_exit(
        &tampered_unmutated,
        1,
        "tampered baseline on unmutated tree",
    );
    let tu_val = stdout_json(&tampered_unmutated);
    assert!(
        tu_val["drifts"]
            .as_array()
            .expect("drifts")
            .iter()
            .any(|d| d.as_str().is_some_and(|s| s.contains("out of sync"))),
        "expected baseline sync drift, got: {tu_val}"
    );

    // With a mutated pack + tampered baseline, refuses to emit forged diffs.
    let tr_rust = tampered_repo.path().join("packs/rust.jsonc");
    let tr_raw = fs::read_to_string(&tr_rust).expect("read tr rust");
    fs::write(
        &tr_rust,
        tr_raw.replace(
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true",
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": false",
        ),
    )
    .expect("mutate tr rust");
    let tampered_mutated = hermetic_vsp(sb.path())
        .args(["--catalog", tr_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("tampered mutated check");
    assert_exit(&tampered_mutated, 1, "tampered baseline on mutated tree");
    let tm_val = stdout_json(&tampered_mutated);
    assert_eq!(tm_val["presetDiffs"][0]["preset"], "rust");
    assert_eq!(tm_val["presetDiffs"][0]["baselineVerified"], false);
    assert_eq!(tm_val["presetDiffs"][0]["settingDiffs"], json!([]));

    // Case C: non-canonical formatting (minified fixture with matching digests) fails --check.
    let fmt_repo = stage_temp_repo(true);
    let fr_str = fmt_repo.path().to_str().expect("utf8");
    let fixture_path = fmt_repo.path().join(GOLDEN_FIXTURE_REL_PATH);
    let parsed: Value =
        serde_json::from_str(&fs::read_to_string(&fixture_path).expect("read fixture"))
            .expect("parse fixture");
    fs::write(
        &fixture_path,
        serde_json::to_string(&parsed).expect("minify"),
    )
    .expect("write minified fixture");

    let fmt_out = hermetic_vsp(sb.path())
        .args(["--catalog", fr_str, "dev", "golden", "--check", "--json"])
        .output()
        .expect("non-canonical formatting check");
    assert_exit(&fmt_out, 1, "non-canonical formatting check");
    let fmt_val = stdout_json(&fmt_out);
    assert!(
        fmt_val["drifts"]
            .as_array()
            .expect("drifts")
            .iter()
            .any(|d| d.as_str().is_some_and(|s| s.contains("non-canonical"))),
        "expected non-canonical formatting drift, got: {fmt_val}"
    );
}

#[test]
fn dev_golden_interrupted_and_unsafe_writes_leave_fixture_intact() {
    let sb = TempDir::new().expect("sandbox");

    // Case A: directory collision at companion baseline fails BEFORE touching v2_1_golden_sha256.json.
    let dir_collision_repo = stage_temp_repo(true);
    let dc_str = dir_collision_repo.path().to_str().expect("utf8");
    let fixture_path = dir_collision_repo.path().join(GOLDEN_FIXTURE_REL_PATH);
    let baseline_path = dir_collision_repo.path().join(GOLDEN_BASELINE_REL_PATH);
    let orig_fixture = fs::read(&fixture_path).expect("orig fixture");

    fs::remove_file(&baseline_path).expect("remove baseline file");
    fs::create_dir(&baseline_path).expect("create colliding baseline dir");

    let rust_pack = dir_collision_repo.path().join("packs/rust.jsonc");
    let raw = fs::read_to_string(&rust_pack).expect("read rust pack");
    fs::write(
        &rust_pack,
        raw.replace(
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true",
            "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": false",
        ),
    )
    .expect("mutate rust pack");

    let dc_out = hermetic_vsp(sb.path())
        .args(["--catalog", dc_str, "dev", "golden", "--write"])
        .output()
        .expect("dir collision write");
    assert_exit(&dc_out, 1, "dir collision write");
    assert_eq!(
        fs::read(&fixture_path).expect("fixture after dir collision"),
        orig_fixture,
        "failed baseline write must leave v2_1_golden_sha256.json byte-for-byte intact"
    );

    // Case B (Unix): symlink at fixture path is refused with exit 5 (SafetyRefusal), target untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_repo = stage_temp_repo(true);
        let sr_str = sym_repo.path().to_str().expect("utf8");
        let sym_fixture = sym_repo.path().join(GOLDEN_FIXTURE_REL_PATH);
        let outside = sb.path().join("outside-target.json");
        fs::write(&outside, &orig_fixture).expect("write outside target");
        fs::remove_file(&sym_fixture).expect("remove fixture");
        symlink(&outside, &sym_fixture).expect("symlink fixture");

        let sym_out = hermetic_vsp(sb.path())
            .args(["--catalog", sr_str, "dev", "golden", "--write"])
            .output()
            .expect("symlink write");
        assert_exit(&sym_out, 5, "symlink fixture write refusal");
        assert_eq!(
            fs::read(&outside).expect("outside target"),
            orig_fixture,
            "symlink target must remain untouched"
        );
    }

    // Case C (Unix non-root): read-only fixtures dir fails atomic staging, leaving fixture intact
    // with zero stray `.vsp.tmp.*` files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro_repo = stage_temp_repo(true);
        let ro_str = ro_repo.path().to_str().expect("utf8");
        let ro_fixture = ro_repo.path().join(GOLDEN_FIXTURE_REL_PATH);
        let ro_dir = ro_fixture.parent().expect("fixtures dir").to_path_buf();
        let ro_orig = fs::read(&ro_fixture).expect("read orig");

        let ro_rust = ro_repo.path().join("packs/rust.jsonc");
        let ro_raw = fs::read_to_string(&ro_rust).expect("read rust");
        fs::write(
            &ro_rust,
            ro_raw.replace(
                "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": true",
                "\"rust-analyzer.inlayHints.closureCaptureHints.enable\": false",
            ),
        )
        .expect("mutate rust");

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");
        let ro_out = hermetic_vsp(sb.path())
            .args(["--catalog", ro_str, "dev", "golden", "--write"])
            .output()
            .expect("read-only dir write");
        // Restore permissions immediately so TempDir cleanup always succeeds.
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).expect("chmod 0755");

        // Skip strict exit assertion only if running as root (uid 0 ignores 0555).
        if rustix::process::geteuid().as_raw() != 0 {
            assert_exit(&ro_out, 1, "read-only fixtures dir write");
            assert_eq!(
                fs::read(&ro_fixture).expect("fixture after failed atomic staging"),
                ro_orig,
                "interrupted/failed staging write must leave v2_1_golden_sha256.json intact"
            );
            let stray_tmps: Vec<String> = fs::read_dir(&ro_dir)
                .expect("ls fixtures dir")
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(".vsp.tmp."))
                .collect();
            assert!(
                stray_tmps.is_empty(),
                "failed write must not leave stray temp files: {stray_tmps:?}"
            );
        }
    }
}

#[test]
fn dev_golden_cli_guardrails_diff_unit_matrix_and_draft_2020_12_json_schemas() {
    let sb = TempDir::new().expect("sandbox");
    let root = repo_root();
    let root_str = root.to_str().expect("utf8");

    // 1. Conflicting --check and --write exits 4 (both CLI and library).
    let conflict = hermetic_vsp(sb.path())
        .args([
            "--catalog",
            root_str,
            "--json",
            "dev",
            "golden",
            "--check",
            "--write",
        ])
        .output()
        .expect("conflict");
    assert_exit(&conflict, 4, "dev golden --check --write");
    let err_json: Value = serde_json::from_slice(&conflict.stderr).expect("error json");
    assert_eq!(err_json["error"]["code"], 4);
    assert_eq!(err_json["error"]["kind"], "usage_or_config");

    assert_eq!(
        GoldenAction::try_from(DevGoldenOptions::default()).expect("default"),
        GoldenAction::Check
    );
    assert_eq!(
        GoldenAction::try_from(&DevGoldenOptions {
            check: false,
            write: true,
            dry_run: true,
            json: false,
            quiet: true,
        })
        .expect("dry write"),
        GoldenAction::Write { dry_run: true }
    );
    assert_eq!(
        DevGoldenOptions {
            check: true,
            write: true,
            ..DevGoldenOptions::default()
        }
        .action()
        .expect_err("conflict")
        .exit_code(),
        ExitCode::UsageOrConfig
    );

    // 2. Unit matrix for diff_resolved_preset (add, remove, change, nested object, reorder).
    let mut before_settings = Map::new();
    before_settings.insert("keep.same".to_string(), json!(1));
    before_settings.insert("remove.me".to_string(), json!("old"));
    before_settings.insert("change.scalar".to_string(), json!(false));
    before_settings.insert(
        "[rust]".to_string(),
        json!({"editor.tabSize": 4, "editor.formatOnSave": true}),
    );
    let before = ResolvedPresetSnapshot {
        settings: before_settings,
        extensions: vec![
            "a.first".to_string(),
            "b.second".to_string(),
            "c.removed".to_string(),
        ],
        keybindings: Vec::new(),
    };

    let mut after_settings = Map::new();
    after_settings.insert("keep.same".to_string(), json!(1));
    after_settings.insert("add.me".to_string(), json!("new"));
    after_settings.insert("change.scalar".to_string(), json!(true));
    after_settings.insert(
        "[rust]".to_string(),
        json!({"editor.tabSize": 2, "editor.formatOnSave": true, "editor.rulers": [100]}),
    );
    let after = ResolvedPresetSnapshot {
        settings: after_settings,
        extensions: vec![
            "b.second".to_string(),
            "a.first".to_string(),
            "d.added".to_string(),
        ],
        keybindings: Vec::new(),
    };

    let (setting_diffs, ext_added, ext_removed, ext_reordered) =
        diff_resolved_preset(&before, &after);
    assert_eq!(ext_added, vec!["d.added"]);
    assert_eq!(ext_removed, vec!["c.removed"]);
    assert!(
        ext_reordered,
        "swapping surviving common extensions a.first/b.second must set extensions_reordered"
    );
    assert_eq!(
        setting_diffs,
        vec![
            GoldenSettingDiff {
                after: Some(json!([100])),
                before: None,
                key: "[rust].editor.rulers".to_string(),
                kind: GoldenChangeKind::Added,
            },
            GoldenSettingDiff {
                after: Some(json!(2)),
                before: Some(json!(4)),
                key: "[rust].editor.tabSize".to_string(),
                kind: GoldenChangeKind::Changed,
            },
            GoldenSettingDiff {
                after: Some(json!("new")),
                before: None,
                key: "add.me".to_string(),
                kind: GoldenChangeKind::Added,
            },
            GoldenSettingDiff {
                after: Some(json!(true)),
                before: Some(json!(false)),
                key: "change.scalar".to_string(),
                kind: GoldenChangeKind::Changed,
            },
            GoldenSettingDiff {
                after: None,
                before: Some(json!("old")),
                key: "remove.me".to_string(),
                kind: GoldenChangeKind::Removed,
            },
        ]
    );

    // 3. Draft 2020-12 JSON Schema verification for every golden DTO.
    fn assert_schema_props(schema_val: &Value, expected_props: &[&str], label: &str) {
        assert_eq!(
            schema_val["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "{label} must emit Draft 2020-12 schema"
        );
        let props = schema_val["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{label}: missing schema properties in {schema_val}"));
        let actual: BTreeSet<&str> = props.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = expected_props.iter().copied().collect();
        assert_eq!(actual, expected, "{label}: schema property mismatch");
    }

    assert_schema_props(
        &serde_json::to_value(schema_for!(DevGoldenReportDto)).expect("ser"),
        &[
            "aggregateDiffs",
            "baselinePath",
            "drifts",
            "dryRun",
            "fixturePath",
            "inSync",
            "mode",
            "presetDiffs",
            "updated",
        ],
        "DevGoldenReportDto",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenPresetDiff)).expect("ser"),
        &[
            "affectedAliases",
            "baselineVerified",
            "bundleDigest",
            "extensionsAdded",
            "extensionsDigest",
            "extensionsRemoved",
            "extensionsReordered",
            "preset",
            "settingDiffs",
            "settingsDigest",
        ],
        "GoldenPresetDiff",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenSettingDiff)).expect("ser"),
        &["after", "before", "key", "kind"],
        "GoldenSettingDiff",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenDigestPair)).expect("ser"),
        &["actual", "expected"],
        "GoldenDigestPair",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenAggregateDiff)).expect("ser"),
        &["actual", "expected", "name"],
        "GoldenAggregateDiff",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenOracleCounts)).expect("ser"),
        &[
            "canonical_bundles",
            "dist_sha256sums",
            "legacy_aliases",
            "merged_settings",
            "profile_extensions",
        ],
        "GoldenOracleCounts",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenOracleFixture)).expect("ser"),
        &[
            "canonical_bundles",
            "counts",
            "dist_sha256sums",
            "dist_sha256sums_sha256",
            "exports_sha256sums_15_sha256",
            "legacy_aliases",
            "merged_settings",
            "note",
            "profile_extensions",
            "source_commit",
            "version",
        ],
        "GoldenOracleFixture",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(GoldenBaselineSnapshot)).expect("ser"),
        &["presets", "version"],
        "GoldenBaselineSnapshot",
    );
    assert_schema_props(
        &serde_json::to_value(schema_for!(ResolvedPresetSnapshot)).expect("ser"),
        &["extensions", "keybindings", "settings"],
        "ResolvedPresetSnapshot",
    );
    let change_kind_schema = serde_json::to_value(schema_for!(GoldenChangeKind)).expect("ser");
    assert_eq!(
        change_kind_schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let enum_values: BTreeSet<&str> = if let Some(arr) = change_kind_schema["enum"].as_array() {
        arr.iter().filter_map(Value::as_str).collect()
    } else {
        change_kind_schema["oneOf"]
            .as_array()
            .expect("oneOf array on documented enum")
            .iter()
            .filter_map(|v| v["const"].as_str())
            .collect()
    };
    assert_eq!(enum_values, BTreeSet::from(["added", "changed", "removed"]));
}

#[cfg(unix)]
#[test]
fn shared_stdout_writer_handles_closed_pipe_and_propagates_non_pipe_errors() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let sb = TempDir::new().expect("sandbox");
    let root = repo_root();
    let root_str = root.to_str().expect("utf8");

    // 1. Real closed peer stdout (kernel EPIPE / BrokenPipe) exits 0 with empty stderr across
    //    dev_ops (`dev golden`, `dev docs`), `open --dry-run`, and `compat_vspcli` (`--help`).
    //    Must use `spawn()` + `wait_with_output()` because `Command::output()` overrides `.stdout()`.
    for args in [
        vec!["--catalog", root_str, "dev", "golden", "--check"],
        vec!["--catalog", root_str, "dev", "docs", "--check"],
        vec!["open", "--dry-run", "-p", "rust"],
        vec!["compat-vspcli", "--help"],
    ] {
        let (writer, reader) = UnixStream::pair().expect("unix stream pair");
        drop(reader);
        let child = hermetic_vsp(sb.path())
            .args(&args)
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {args:?} on closed pipe: {e}"));
        let out = child
            .wait_with_output()
            .unwrap_or_else(|e| panic!("wait {args:?} on closed pipe: {e}"));
        assert_eq!(
            out.status.code(),
            Some(0),
            "closed stdout pipe for {args:?} must exit 0, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "closed stdout pipe for {args:?} must leave stderr empty, got: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Library-level verification: non-BrokenPipe write/flush errors propagate as ExitCode::Operational,
    //    while genuine OS BrokenPipe returns Ok(()).
    {
        use std::io;
        use vsp::exit_codes::{write_bytes_broken_pipe_safe, write_line_broken_pipe_safe};

        struct ErrWriter(io::ErrorKind);
        impl io::Write for ErrWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, "injected write error"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (mut closed_writer, reader) = UnixStream::pair().expect("unix stream pair");
        drop(reader);
        write_bytes_broken_pipe_safe(&mut closed_writer, b"probe")
            .expect("OS BrokenPipe bytes must return Ok");
        write_line_broken_pipe_safe(&mut closed_writer, "probe")
            .expect("OS BrokenPipe line must return Ok");

        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::WriteZero,
            io::ErrorKind::Other,
        ] {
            let mut w = ErrWriter(kind);
            let err = write_bytes_broken_pipe_safe(&mut w, b"probe")
                .expect_err("non-BrokenPipe write error must propagate");
            assert_eq!(err.exit_code(), ExitCode::Operational);
            assert!(err.to_string().contains("failed to write to stdout"));

            let line_err = write_line_broken_pipe_safe(&mut w, "probe")
                .expect_err("non-BrokenPipe line error must propagate");
            assert_eq!(line_err.exit_code(), ExitCode::Operational);
        }
    }

    // 3. On Linux/hosts providing `/dev/full`, verify kernel ENOSPC on stdout propagates as exit 1.
    //    (Note: Rust's Unix `std::io::Stdout` intentionally ignores `EBADF` on closed/O_RDONLY fd 1,
    //    whereas `ENOSPC` surfaces to `write_stdout` and must propagate.)
    if Path::new("/dev/full").exists() {
        for args in [
            vec!["--catalog", root_str, "dev", "golden", "--check"],
            vec!["--catalog", root_str, "dev", "docs", "--check"],
            vec!["open", "--dry-run", "-p", "rust"],
            vec!["compat-vspcli", "--help"],
        ] {
            let dev_full = fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .expect("open /dev/full");
            let child = hermetic_vsp(sb.path())
                .args(&args)
                .stdout(Stdio::from(dev_full))
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("spawn {args:?} on /dev/full: {e}"));
            let out = child
                .wait_with_output()
                .unwrap_or_else(|e| panic!("wait {args:?} on /dev/full: {e}"));
            assert_eq!(
                out.status.code(),
                Some(1),
                "ENOSPC stdout failure for {args:?} must propagate as exit 1, stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("failed to write to stdout"),
                "expected operational stdout write error on stderr for {args:?}, got: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
