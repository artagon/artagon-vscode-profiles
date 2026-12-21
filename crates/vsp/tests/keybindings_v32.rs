//! Comprehensive integration tests for Wave 4.1 (`T4.1` / `adopt-*` Group 8:
//! Lossless CST Declarative Keybindings Management — Tasks 8.1–8.7):
//! - 8.1: `keybindings.profile` pack schema validation & toolchain `when` language-scoping
//! - 8.2: Default-keybindings snapshot (`editor.action.revealDefinition`) & extension
//!   `contributes.keybindings` (`key`/`mac`/`linux`/`win`/`when`) extraction
//! - 8.3: Lossless CST `keybindings.json` merge preserving user entries, comments, escapes,
//!   reformatted files, dropped managed entries, target-profile isolation, explicit removal
//!   entries, external XDG provenance ownership, and rollback on write failure
//! - 8.4: Keybinding changes & conflicts in `vsp diff` and `vsp sync --dry-run` (against VS Code
//!   defaults, locked extension manifests, and user-written entries), `--strict` exit `1`
//!   refusal with zero mutations, and zero-override protection for user bindings
//! - 8.5: Exported `.code-profile` bundle keybindings & `vsp sync --from` round-trip
//! - 8.6: Initial Rust keybinding set (6 unbound commands) & manifest-bound command prohibition
//! - 8.7: Documented `README.md` example extracts cleanly and syncs on a fixture profile.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};
use tempfile::TempDir;

use vsp::cst_merge::merge_keybindings_jsonc;
use vsp::dev_ops::build_settings_inventory;
use vsp::keybindings::{
    compile_profile_keybindings, detect_keybinding_conflicts, diff_profile_keybindings,
    filter_user_conflicting_entries, parse_existing_keybindings_array,
    validate_toolchain_when_scope,
};
use vsp::model::{KeybindingEntry, KeybindingIdentity};
use vsp::policy::validate_repository;
use vsp::provenance::ProfileProvenance;
use vsp::resolver::{compile_code_profile_bundle, export_profiles};
use vsp::schema_loader::{
    embedded_snapshot_files, load_embedded, load_from_dir, load_from_snapshot,
    InventoryKeybindingEntry, SETTINGS_INVENTORY_REL_PATH,
};
use vsp::sync::{run_sync, RawBundleImportDto, SyncOptions};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/vsp sits two levels below repository root")
        .to_path_buf()
}

fn vsp_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_vsp"))
}

fn clone_embedded_map() -> BTreeMap<String, Vec<u8>> {
    embedded_snapshot_files()
        .iter()
        .map(|&(path, bytes)| (path.to_string(), bytes.to_vec()))
        .collect()
}

fn strip_jsonc_to_value(bytes: &[u8]) -> Value {
    let raw = std::str::from_utf8(bytes).expect("utf8");
    vsp::jsonc::parse_jsonc_value(raw, "<test>").expect("jsonc")
}

fn load_mutated_snapshot(
    files: &BTreeMap<String, Vec<u8>>,
) -> vsp::exit_codes::VspResult<vsp::model::WorkspaceCatalog> {
    load_from_snapshot(PathBuf::from("<test>"), files).map(|loaded| loaded.catalog)
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create target dir");
    for entry in fs::read_dir(src).expect("read source dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

fn copy_v2_catalog_to_temp() -> TempDir {
    let tmp = TempDir::new().expect("create temp catalog");
    let src = repo_root();
    copy_dir_recursive(&src.join("catalog"), &tmp.path().join("catalog"));
    copy_dir_recursive(&src.join("packs"), &tmp.path().join("packs"));
    fs::copy(src.join("presets.jsonc"), tmp.path().join("presets.jsonc")).expect("copy presets");
    fs::copy(src.join("vsp.lock.json"), tmp.path().join("vsp.lock.json")).expect("copy lockfile");
    tmp
}

struct CliSandbox {
    dir: TempDir,
    data_dir: PathBuf,
    xdg_config: PathBuf,
    xdg_state: PathBuf,
    bin_dir: PathBuf,
}

impl CliSandbox {
    fn new() -> Self {
        let dir = TempDir::new().expect("sandbox tempdir");
        let data_dir = dir.path().join("vscode-data");
        let xdg_config = dir.path().join("xdg-config");
        let xdg_state = dir.path().join("xdg-state");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(data_dir.join("User/globalStorage")).expect("mkdir globalStorage");
        fs::create_dir_all(&xdg_config).expect("mkdir xdg-config");
        fs::create_dir_all(&xdg_state).expect("mkdir xdg-state");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");

        // Pre-seed storage.json with registered `rust` and `rust-roundtrip` profiles so
        // hermetic offline tests observe the stub `code --list-extensions` without network I/O.
        fs::write(
            data_dir.join("User/globalStorage/storage.json"),
            serde_json::to_string_pretty(&json!({
                "userDataProfiles": [
                    {"name": "rust", "location": "rust0001"},
                    {"name": "rust-roundtrip", "location": "rt000001"}
                ]
            }))
            .expect("ser storage"),
        )
        .expect("write storage.json");
        fs::create_dir_all(data_dir.join("User/profiles/rust0001")).expect("mkdir rust0001");
        fs::create_dir_all(data_dir.join("User/profiles/rt000001")).expect("mkdir rt000001");

        // Hermetic offline stub `code` CLI: reports all locked catalog extensions as already
        // installed at their locked versions so `vsp sync` performs zero Marketplace downloads.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let catalog = load_embedded().expect("embedded catalog for stub");
            let mut installed_lines = String::new();
            for (ext_id, entry) in &catalog.lockfile.as_ref().expect("lockfile").extensions {
                let ver = entry
                    .version()
                    .map_or("1.0.0", vsp::types::SemverVersion::as_str);
                installed_lines.push_str(&format!("{ext_id}@{ver}\n"));
            }
            let list_file = bin_dir.join("installed.txt");
            fs::write(&list_file, installed_lines).expect("write installed list");
            let stub = bin_dir.join("code");
            fs::write(
                &stub,
                format!(
                    "#!/bin/sh\n\
                     case \"$*\" in\n\
                       *--list-extensions*) cat '{}' ; exit 0 ;;\n\
                       *) exit 0 ;;\n\
                     esac\n",
                    list_file.display()
                ),
            )
            .expect("write stub code");
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod +x");
        }

        Self {
            dir,
            data_dir,
            xdg_config,
            xdg_state,
            bin_dir,
        }
    }

    fn rust_profile_dir(&self) -> PathBuf {
        self.data_dir.join("User/profiles/rust0001")
    }

    fn default_user_dir(&self) -> PathBuf {
        self.data_dir.join("User")
    }

    fn provenance_path(&self, profile_name: &str) -> PathBuf {
        let key = format!("{}|{profile_name}", self.default_user_dir().display());
        let hash = vsp::resolver::sha256_hex(key.as_bytes());
        self.xdg_state
            .join("vsp/profiles")
            .join(format!("{hash}.json"))
    }

    fn run_vsp(&self, catalog_dir: Option<&Path>, args: &[&str]) -> Output {
        let mut cmd = Command::new(vsp_bin());
        let orig_path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{orig_path}", self.bin_dir.display()));
        cmd.env("XDG_CONFIG_HOME", &self.xdg_config);
        cmd.env("XDG_STATE_HOME", &self.xdg_state);
        cmd.env("XDG_DATA_HOME", &self.xdg_state);
        cmd.env("XDG_CACHE_HOME", self.dir.path().join("xdg-cache"));
        cmd.env("HOME", self.dir.path());
        cmd.env("VSP_NO_COLOR", "1");
        if let Some(cat) = catalog_dir {
            cmd.args(["--catalog", cat.to_str().expect("utf8")]);
        }
        cmd.args(["--vscode-data-dir", self.data_dir.to_str().expect("utf8")]);
        cmd.args(args);
        cmd.output().expect("execute vsp")
    }
}

fn assert_exit(out: &Output, expected: i32, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(expected),
        "{ctx}: expected exit {expected}, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn task_8_1_pack_schema_validation_and_toolchain_when_scope() {
    let catalog = load_embedded().expect("embedded catalog");
    let rust_kbs = catalog.keybindings_for_pack("rust");
    assert_eq!(
        rust_kbs.len(),
        6,
        "shipped rust pack must declare 6 initial keybindings"
    );

    let report = validate_repository(&catalog);
    assert!(
        report.is_ok(),
        "shipped catalog must pass validate_repository; violations: {:?}",
        report.violations
    );

    // 1. Direct toolchain language-scope helper verifies OR branches and language clauses.
    assert!(validate_toolchain_when_scope(
        "rust",
        "editorTextFocus && editorLangId == rust"
    ));
    assert!(validate_toolchain_when_scope(
        "rust",
        "editorTextFocus && editorLangId == 'rust' || editorTextFocus && resourceExtname == .rs"
    ));
    assert!(!validate_toolchain_when_scope("rust", "editorTextFocus"));
    assert!(!validate_toolchain_when_scope(
        "rust",
        "editorTextFocus && editorLangId == rust || editorTextFocus"
    ));

    // 2. Schema rejects empty key / command / when / mac, implicit `-command` without `remove: true`,
    //    `remove: true` on non-`-` command, and duplicate `(key, command, when)` identities (exit 4).
    let invalid_cases: Vec<(&str, Value, &str)> = vec![
        (
            "empty key",
            json!([{"key": "   ", "command": "rust-analyzer.expandMacro", "when": "editorLangId == rust"}]),
            "non-empty 'key'",
        ),
        (
            "empty command",
            json!([{"key": "ctrl+alt+r e", "command": "", "when": "editorLangId == rust"}]),
            "non-empty 'command'",
        ),
        (
            "empty when",
            json!([{"key": "ctrl+alt+r e", "command": "rust-analyzer.expandMacro", "when": " "}]),
            "non-empty 'when'",
        ),
        (
            "empty mac override",
            json!([{"key": "ctrl+alt+r e", "mac": "", "command": "rust-analyzer.expandMacro", "when": "editorLangId == rust"}]),
            "keybinding 'mac' override must be non-empty",
        ),
        (
            "implicit unbind without remove: true",
            json!([{"key": "f12", "command": "-editor.action.revealDefinition", "when": "editorLangId == rust"}]),
            "\"remove\": true",
        ),
        (
            "remove: true on non-removal command",
            json!([{"key": "ctrl+alt+r e", "command": "rust-analyzer.expandMacro", "when": "editorLangId == rust", "remove": true}]),
            "must prefix command",
        ),
        (
            "duplicate identity in same pack",
            json!([
                {"key": "ctrl+alt+r e", "command": "rust-analyzer.expandMacro", "when": "editorTextFocus && editorLangId == rust"},
                {"key": "CTRL+ALT+R E", "command": "rust-analyzer.expandMacro", "when": "editorTextFocus  &&  editorLangId == rust"}
            ]),
            "duplicate keybinding entry",
        ),
    ];

    for (label, entries, expected_substr) in invalid_cases {
        let mut files = clone_embedded_map();
        let mut rust_doc = strip_jsonc_to_value(&files["packs/rust.jsonc"]);
        rust_doc["keybindings"] = json!({ "profile": entries });
        files.insert(
            "packs/rust.jsonc".to_string(),
            serde_json::to_vec_pretty(&rust_doc).expect("ser"),
        );
        let err = load_mutated_snapshot(&files)
            .expect_err(&format!("case '{label}' must fail schema validation"));
        assert_eq!(err.exit_code().as_i32(), 4, "case '{label}' exit code");
        assert!(
            err.to_string().contains(expected_substr),
            "case '{label}' expected '{expected_substr}' in error: {err}"
        );
    }

    // 3. Unscoped Rust toolchain binding fails `validate_repository` and names the entry.
    let mut unscoped_files = clone_embedded_map();
    let mut rust_doc = strip_jsonc_to_value(&unscoped_files["packs/rust.jsonc"]);
    rust_doc["keybindings"] = json!({
        "profile": [{
            "key": "ctrl+alt+f12",
            "mac": "ctrl+f12",
            "command": "editor.action.goToTypeDefinition",
            "when": "editorTextFocus"
        }]
    });
    unscoped_files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser"),
    );
    let unscoped_cat = load_mutated_snapshot(&unscoped_files).expect("schema parse ok");
    let unscoped_report = validate_repository(&unscoped_cat);
    assert!(
        !unscoped_report.is_ok(),
        "unscoped rust keybinding must fail validate_repository"
    );
    assert!(
        unscoped_report.violations.iter().any(|v| {
            v.source.contains("packs/rust.jsonc")
                && v.message.contains("editor.action.goToTypeDefinition")
                && v.message.contains("language-scoped")
        }),
        "violation must name pack and entry: {:?}",
        unscoped_report.violations
    );
}

#[test]
fn task_8_2_inventory_default_keybindings_and_extension_contributes_keybindings() {
    let catalog = load_embedded().expect("embedded catalog");
    let inv = catalog
        .settings_inventory
        .as_ref()
        .expect("embedded settings inventory");

    // 1. Tracked snapshot includes Go to Definition (`editor.action.revealDefinition` -> `f12`).
    let goto_def = inv
        .default_keybindings
        .iter()
        .find(|kb| kb.command == "editor.action.revealDefinition")
        .expect("default_keybindings must contain editor.action.revealDefinition");
    assert_eq!(goto_def.key.as_deref(), Some("f12"));

    // 2. Tracked inventory records rust-analyzer's bound commands (`parentModule`, `joinLines`).
    let ra_rec = inv
        .extensions
        .get("rust-lang.rust-analyzer")
        .expect("rust-analyzer in inventory");
    assert!(
        ra_rec
            .keybinding_commands
            .iter()
            .any(|c| c == "rust-analyzer.parentModule"),
        "rust-analyzer keybindingCommands must include parentModule"
    );
    assert!(
        ra_rec
            .keybinding_commands
            .iter()
            .any(|c| c == "rust-analyzer.joinLines"),
        "rust-analyzer keybindingCommands must include joinLines"
    );

    // 3. `build_settings_inventory` extracts full `contributes.keybindings` (key/mac/linux/win/when)
    //    from locked extension manifests as well as VS Code core `defaultKeybindings`.
    let tmp = TempDir::new().expect("tempdir");
    let app_dir = tmp.path().join("fake-vscode-app");
    fs::create_dir_all(app_dir.join("out/vs/workbench")).expect("mkdir workbench");
    fs::create_dir_all(app_dir.join("extensions/diff")).expect("mkdir diff");
    fs::write(app_dir.join("package.json"), r#"{"version":"1.151.0"}"#).expect("pkg");
    fs::write(app_dir.join("product.json"), r#"{"commit":"abcdef123456"}"#).expect("product");
    fs::write(
        app_dir.join("out/vs/workbench/workbench.desktop.main.js"),
        r#"registerConfiguration({properties:{"editor.stickyScroll.enabled":{type:"boolean",default:!0,scope:6}}});"editor.action.revealDefinition";"#,
    )
    .expect("workbench js");
    fs::write(
        app_dir.join("extensions/diff/package.json"),
        r#"{"contributes":{"languages":[{"id":"diff"}],"keybindings":[{"command":"diff.open","key":"f7"}]}}"#,
    )
    .expect("diff ext");

    let ext_dir = tmp.path().join("fake-exts");
    let ra_dir = ext_dir.join("rust-lang.rust-analyzer-0.4.3134");
    fs::create_dir_all(&ra_dir).expect("mkdir ra");
    fs::write(
        ra_dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "publisher": "rust-lang",
            "name": "rust-analyzer",
            "version": "0.4.3134",
            "contributes": {
                "configuration": {
                    "properties": {
                        "rust-analyzer.cargo.features": {"default": []}
                    }
                },
                "keybindings": [
                    {
                        "command": "rust-analyzer.parentModule",
                        "key": "ctrl+shift+u",
                        "mac": "cmd+shift+u",
                        "linux": "ctrl+shift+u",
                        "win": "ctrl+shift+u",
                        "when": "editorTextFocus && editorLangId == rust"
                    },
                    {
                        "command": "rust-analyzer.joinLines",
                        "key": "ctrl+shift+j",
                        "when": "editorTextFocus && editorLangId == rust"
                    }
                ]
            }
        }))
        .expect("ser ra pkg"),
    )
    .expect("write ra pkg");

    let built = build_settings_inventory(
        &catalog,
        Some(&app_dir),
        Some(&ext_dir),
        Some(&tmp.path().join("empty-cache")),
        false,
    )
    .expect("build_settings_inventory");

    assert!(
        built
            .default_keybindings
            .iter()
            .any(|kb| kb.command == "editor.action.revealDefinition"
                && kb.key.as_deref() == Some("f12")),
        "built inventory must capture Go to Definition default binding"
    );

    let built_ra = built
        .extensions
        .get("rust-lang.rust-analyzer")
        .expect("rust-analyzer extracted");
    assert_eq!(built_ra.keybindings.len(), 2);
    let parent_mod = built_ra
        .keybindings
        .iter()
        .find(|kb| kb.command == "rust-analyzer.parentModule")
        .expect("parentModule entry");
    assert_eq!(parent_mod.key.as_deref(), Some("ctrl+shift+u"));
    assert_eq!(parent_mod.mac.as_deref(), Some("cmd+shift+u"));
    assert_eq!(parent_mod.linux.as_deref(), Some("ctrl+shift+u"));
    assert_eq!(parent_mod.win.as_deref(), Some("ctrl+shift+u"));
    assert_eq!(
        parent_mod.when.as_deref(),
        Some("editorTextFocus && editorLangId == rust")
    );
    assert_eq!(parent_mod.source, "extension:rust-lang.rust-analyzer");
}

#[test]
fn task_8_3_lossless_cst_merge_ownership_reformat_target_isolation_and_removals() {
    let sb = CliSandbox::new();
    let rust_kb_path = sb.rust_profile_dir().join("keybindings.json");
    let default_kb_path = sb.default_user_dir().join("keybindings.json");

    // Pre-seed Default profile's keybindings.json to prove named-profile sync NEVER touches it.
    let default_sentinel = "// default-profile-must-stay-untouched\n[]\n";
    fs::write(&default_kb_path, default_sentinel).expect("write default keybindings");

    // Pre-seed `rust` profile's keybindings.json with user comments, block comments, and special escapes.
    let user_seed = concat!(
        "// Leading user banner comment\n",
        "[\n",
        "  /* Block comment above user shortcut */\n",
        "  {\n",
        "    \"key\": \"ctrl+alt+u\", // inline user comment\n",
        "    \"command\": \"workbench.action.terminal.sendSequence\",\n",
        "    \"when\": \"terminalFocus\",\n",
        "    \"args\": { \"text\": \"echo \\\"quoted\\\" \\\\ slash\\n\" }\n",
        "  }\n",
        "  // Trailing comment inside array\n",
        "]\n",
        "// Footer comment\n"
    );
    fs::write(&rust_kb_path, user_seed).expect("write user seed keybindings");

    // 1. Sync named profile `rust`.
    let out = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
    assert_exit(&out, 0, "sync -p rust");

    // Target file isolation: Default profile's keybindings.json is byte-for-byte unchanged.
    assert_eq!(
        fs::read_to_string(&default_kb_path).expect("read default kb"),
        default_sentinel,
        "named profile sync must NEVER touch Default profile keybindings.json"
    );

    // Lossless preservation: user comments, user entry, and escaped string survive byte-for-byte.
    let synced_text = fs::read_to_string(&rust_kb_path).expect("read rust keybindings");
    assert!(synced_text.contains("// Leading user banner comment"));
    assert!(synced_text.contains("/* Block comment above user shortcut */"));
    assert!(synced_text.contains("// inline user comment"));
    assert!(synced_text.contains("// Trailing comment inside array"));
    assert!(synced_text.contains("// Footer comment"));
    assert!(synced_text.contains(r#""text": "echo \"quoted\" \\ slash\n""#));
    assert!(
        !synced_text.contains("vsp-managed") && !synced_text.contains("provenance"),
        "ownership must be stored outside keybindings.json, never as inline markers"
    );

    let parsed: Value =
        vsp::jsonc::parse_jsonc_value(&synced_text, "rust/keybindings.json").expect("valid jsonc");
    let arr = parsed.as_array().expect("keybindings array");
    assert_eq!(arr.len(), 7, "1 user entry + 6 managed Rust entries");

    // Single entry carries both default `key` and macOS `mac` key.
    let goto_type = arr
        .iter()
        .find(|e| e["command"] == "editor.action.goToTypeDefinition")
        .expect("goToTypeDefinition present");
    assert_eq!(goto_type["key"], "ctrl+alt+f12");
    assert_eq!(goto_type["mac"], "ctrl+f12");
    assert_eq!(goto_type["when"], "editorTextFocus && editorLangId == rust");

    // No unbinding entries (`-command`) written when packs declare no removals.
    assert!(
        arr.iter()
            .all(|e| !e["command"].as_str().unwrap_or("").starts_with('-')),
        "no unbinding entries may be written when pack declares no removals"
    );

    // Provenance records all 6 managed identities externally under XDG state.
    let prov_path = sb.provenance_path("rust");
    let prov: ProfileProvenance =
        serde_json::from_str(&fs::read_to_string(&prov_path).expect("read provenance"))
            .expect("parse provenance");
    assert_eq!(prov.managed_keybindings.len(), 6);

    // 2. User reformats the file (reordered keys, uppercase chord, tabs, extra whitespace in `when`,
    //    added comment) -> re-sync recognizes all 6 owned entries with ZERO duplicates!
    let mut reformatted = String::from("// User reformatted file!\n[\n");
    reformatted.push_str(
        "\t{\n\t\t\"when\": \"terminalFocus\",\n\t\t\"command\": \"workbench.action.terminal.sendSequence\",\n\t\t\"key\": \"CTRL+ALT+U\",\n\t\t\"args\": { \"text\": \"echo \\\"quoted\\\" \\\\ slash\\n\" }\n\t},\n",
    );
    let rust_entries = load_embedded()
        .expect("embedded")
        .keybindings_for_pack("rust")
        .to_vec();
    for (i, kb) in rust_entries.iter().enumerate() {
        let comma = if i + 1 < rust_entries.len() { "," } else { "" };
        let mac_line = kb.mac.as_deref().map_or_else(String::new, |m| {
            format!("\t\t\"mac\": \"{}\",\n", m.to_uppercase())
        });
        let reformatted_when = kb.when.as_deref().unwrap_or("").replace(" && ", "   &&   ");
        reformatted.push_str(&format!(
            "\t{{\n\t\t\"when\": \"{reformatted_when}\",\n{mac_line}\t\t\"command\": \"{}\",\n\t\t\"key\": \"{}\"\n\t}}{comma}\n",
            kb.command,
            kb.key.to_uppercase()
        ));
    }
    reformatted.push_str("]\n");
    fs::write(&rust_kb_path, &reformatted).expect("write reformatted");

    let resync = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
    assert_exit(&resync, 0, "re-sync after user reformat");
    assert_eq!(
        fs::read_to_string(&rust_kb_path).expect("re-read reformatted"),
        reformatted,
        "re-sync on user-reformatted file must recognize all managed entries and avoid duplicating or reformatting"
    );

    // 3. Pack drops one entry (`rust-analyzer.peekTests`) -> ONLY that entry is removed.
    let dropped_cat = copy_v2_catalog_to_temp();
    let rust_pack_path = dropped_cat.path().join("packs/rust.jsonc");
    let mut rust_doc = strip_jsonc_to_value(&fs::read(&rust_pack_path).expect("read rust pack"));
    let filtered: Vec<Value> = rust_doc["keybindings"]["profile"]
        .as_array()
        .expect("profile array")
        .iter()
        .filter(|e| e["command"] != "rust-analyzer.peekTests")
        .cloned()
        .collect();
    assert_eq!(filtered.len(), 5);
    rust_doc["keybindings"]["profile"] = Value::Array(filtered);
    fs::write(
        &rust_pack_path,
        serde_json::to_string_pretty(&rust_doc).expect("ser"),
    )
    .expect("write dropped rust pack");

    let drop_out = sb.run_vsp(
        Some(dropped_cat.path()),
        &["sync", "-p", "rust", "--allow-unlocked"],
    );
    assert_exit(&drop_out, 0, "sync after dropping peekTests");

    let after_drop = fs::read_to_string(&rust_kb_path).expect("read after drop");
    assert!(
        after_drop.contains("// User reformatted file!"),
        "user comment must survive managed entry removal"
    );
    let parsed_drop: Value =
        vsp::jsonc::parse_jsonc_value(&after_drop, "after_drop").expect("valid jsonc");
    let drop_arr = parsed_drop.as_array().expect("array");
    assert_eq!(
        drop_arr.len(),
        6,
        "1 user entry + 5 remaining managed entries"
    );
    assert!(
        !drop_arr
            .iter()
            .any(|e| e["command"] == "rust-analyzer.peekTests"),
        "dropped managed entry must be removed"
    );
    assert!(
        drop_arr
            .iter()
            .any(|e| e["command"] == "workbench.action.terminal.sendSequence"),
        "user entry must remain untouched"
    );

    // 4. Explicit removal entry (`remove: true`) writes `-command` without leaking `"remove"`.
    let removal_entry = KeybindingEntry {
        key: "f12".to_string(),
        command: "-editor.action.revealDefinition".to_string(),
        when: Some("editorTextFocus && editorLangId == rust".to_string()),
        mac: None,
        linux: None,
        win: None,
        args: None,
        remove: true,
    };
    let merged_removal =
        merge_keybindings_jsonc("[]\n", &[removal_entry], &[]).expect("merge removal");
    assert!(merged_removal.changed);
    let rem_val: Value =
        vsp::jsonc::parse_jsonc_value(&merged_removal.content, "removal").expect("valid jsonc");
    let rem_obj = rem_val.as_array().expect("arr")[0]
        .as_object()
        .expect("obj");
    assert_eq!(rem_obj["command"], "-editor.action.revealDefinition");
    assert!(
        !rem_obj.contains_key("remove"),
        "internal pack `remove` marker must not leak into VS Code keybindings.json"
    );

    // 5. Explicit `--user` sync writes Default profile's keybindings.json.
    let user_out = sb.run_vsp(
        None,
        &["sync", "--user", "--preset", "rust", "--allow-unlocked"],
    );
    assert_exit(&user_out, 0, "sync --user --preset rust");
    let default_after = fs::read_to_string(&default_kb_path).expect("read default after --user");
    assert!(default_after.contains("// default-profile-must-stay-untouched"));
    let default_parsed: Value =
        vsp::jsonc::parse_jsonc_value(&default_after, "default").expect("valid jsonc");
    assert_eq!(default_parsed.as_array().expect("arr").len(), 6);
}

#[test]
fn task_8_3_rollback_and_safety_refusal_on_keybindings_write_failure() {
    let sb = CliSandbox::new();
    let rust_dir = sb.rust_profile_dir();
    let settings_path = rust_dir.join("settings.json");
    let kb_path = rust_dir.join("keybindings.json");

    let prior_settings = "// keep prior settings intact\n{\n  \"user.keep\": 42\n}\n";
    fs::write(&settings_path, prior_settings).expect("write prior settings");

    // 1. Uncontained symlink at keybindings.json -> safety refusal (exit 5), zero mutations.
    #[cfg(unix)]
    {
        let outside = TempDir::new().expect("outside dir");
        let outside_file = outside.path().join("escaped.json");
        fs::write(&outside_file, "[]\n").expect("write outside");
        std::os::unix::fs::symlink(&outside_file, &kb_path).expect("create symlink");

        let out = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
        assert_exit(&out, 5, "uncontained keybindings symlink must exit 5");
        assert_eq!(
            fs::read_to_string(&settings_path).expect("read settings"),
            prior_settings,
            "settings.json must stay untouched on keybindings symlink refusal"
        );
        fs::remove_file(&kb_path).expect("remove symlink");
    }

    // 2. Non-writable / directory collision at keybindings.json -> sync fails and rolls back
    //    settings.json to its exact prior bytes (no partial update left behind).
    fs::create_dir(&kb_path).expect("create directory at keybindings.json");
    let out = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
    assert!(
        !out.status.success(),
        "sync must fail when keybindings.json is a directory"
    );
    assert_eq!(
        fs::read_to_string(&settings_path).expect("read settings after failure"),
        prior_settings,
        "settings.json must be unchanged or rolled back to prior bytes on keybindings failure"
    );
}

#[test]
fn task_8_4_diff_dry_run_conflicts_and_strict_enforcement() {
    // Part A: Locked extension conflict (`extension:rust-lang.rust-analyzer` binds `ctrl+shift+u`
    // to `rust-analyzer.parentModule` in Rust files) + VS Code default conflict (`f12`).
    let mut files = clone_embedded_map();
    let mut inv = load_embedded()
        .expect("embedded")
        .settings_inventory
        .expect("settings inventory");
    inv.extensions
        .get_mut("rust-lang.rust-analyzer")
        .expect("rust-analyzer in inventory")
        .keybindings
        .push(InventoryKeybindingEntry {
            command: "rust-analyzer.parentModule".to_string(),
            key: Some("ctrl+shift+u".to_string()),
            mac: None,
            linux: None,
            win: None,
            when: Some("editorTextFocus && editorLangId == rust".to_string()),
            source: "extension:rust-lang.rust-analyzer".to_string(),
        });
    inv.seal_content_sha256().expect("seal inv");

    let mut rust_doc = strip_jsonc_to_value(&files["packs/rust.jsonc"]);
    rust_doc["keybindings"]["profile"] = json!([
        {
            "key": "ctrl+shift+u",
            "command": "rust-analyzer.childModules",
            "when": "editorTextFocus && editorLangId == rust"
        },
        {
            "key": "f12",
            "command": "rust-analyzer.expandMacro",
            "when": "editorTextFocus && editorLangId == rust"
        }
    ]);
    files.insert(
        "packs/rust.jsonc".to_string(),
        serde_json::to_vec_pretty(&rust_doc).expect("ser rust"),
    );
    files.insert(
        SETTINGS_INVENTORY_REL_PATH.to_string(),
        serde_json::to_vec_pretty(&inv).expect("ser inv"),
    );

    let conflict_cat = load_mutated_snapshot(&files).expect("load conflict catalog");
    let desired = compile_profile_keybindings(&conflict_cat, &["rust".to_string()]);
    let conflicts = detect_keybinding_conflicts(
        &conflict_cat,
        &["rust-lang.rust-analyzer".to_string()],
        &[],
        &[],
        &desired,
    );
    assert!(
        conflicts.iter().any(|c| {
            c.source == "extension:rust-lang.rust-analyzer"
                && c.managed_command == "rust-analyzer.childModules"
                && c.existing_command == "rust-analyzer.parentModule"
        }),
        "must detect locked extension conflict: {conflicts:?}"
    );
    assert!(
        conflicts.iter().any(|c| {
            c.source == "core"
                && c.managed_command == "rust-analyzer.expandMacro"
                && c.existing_command == "editor.action.revealDefinition"
        }),
        "must detect VS Code default conflict: {conflicts:?}"
    );

    // Write this conflict catalog to disk to verify CLI `diff`, `sync --dry-run`, and `--strict`.
    let cat_tmp = copy_v2_catalog_to_temp();
    fs::write(
        cat_tmp.path().join("packs/rust.jsonc"),
        &files["packs/rust.jsonc"],
    )
    .expect("write rust pack");
    fs::write(
        cat_tmp.path().join(SETTINGS_INVENTORY_REL_PATH),
        &files[SETTINGS_INVENTORY_REL_PATH],
    )
    .expect("write sealed inventory");

    let sb = CliSandbox::new();
    let rust_kb_path = sb.rust_profile_dir().join("keybindings.json");

    // 1. `vsp diff -p rust` (without `--strict`) lists both commands and exits 0.
    let diff_text = sb.run_vsp(
        Some(cat_tmp.path()),
        &["diff", "-p", "rust", "--allow-unlocked"],
    );
    assert_exit(&diff_text, 0, "diff without --strict must exit 0");
    let diff_stdout = String::from_utf8_lossy(&diff_text.stdout);
    assert!(diff_stdout.contains("Keybinding conflicts ("));
    assert!(diff_stdout.contains("rust-analyzer.childModules"));
    assert!(diff_stdout.contains("rust-analyzer.parentModule"));
    assert!(diff_stdout.contains("extension:rust-lang.rust-analyzer"));
    assert!(diff_stdout.contains("editor.action.revealDefinition"));
    assert!(!rust_kb_path.exists(), "diff must write zero files");

    // 2. `vsp diff --json` == `vsp sync --dry-run --json` byte-for-byte, zero writes.
    let diff_json = sb.run_vsp(
        Some(cat_tmp.path()),
        &["diff", "-p", "rust", "--allow-unlocked", "--json"],
    );
    assert_exit(&diff_json, 0, "diff --json");
    let dry_json = sb.run_vsp(
        Some(cat_tmp.path()),
        &[
            "--dry-run",
            "sync",
            "-p",
            "rust",
            "--allow-unlocked",
            "--json",
        ],
    );
    assert_exit(&dry_json, 0, "sync --dry-run --json");
    assert_eq!(diff_json.stdout, dry_json.stdout);
    let parsed_plan: Value = serde_json::from_slice(&diff_json.stdout).expect("plan json");
    assert_eq!(
        parsed_plan["keybinding_conflicts"]
            .as_array()
            .expect("conflicts array")
            .len(),
        2
    );
    assert!(!rust_kb_path.exists(), "dry-run must write zero files");

    // 3. `--strict` fails with exit 1 on `diff`, `sync --dry-run`, AND `sync` with ZERO writes.
    for (label, args) in [
        (
            "diff --strict",
            vec!["diff", "-p", "rust", "--allow-unlocked", "--strict"],
        ),
        (
            "sync --dry-run --strict",
            vec![
                "--dry-run",
                "sync",
                "-p",
                "rust",
                "--allow-unlocked",
                "--strict",
            ],
        ),
        (
            "sync --strict",
            vec!["sync", "-p", "rust", "--allow-unlocked", "--strict"],
        ),
    ] {
        let out = sb.run_vsp(Some(cat_tmp.path()), &args);
        assert_exit(&out, 1, label);
        assert!(
            !rust_kb_path.exists(),
            "{label} must fail before writing keybindings.json"
        );
    }

    // Part B: User-written binding conflict — `vsp` reports conflict, fails under `--strict`,
    // and without `--strict` NEVER removes, rewrites, or shadows the user's binding!
    let sb_user = CliSandbox::new();
    let user_kb_path = sb_user.rust_profile_dir().join("keybindings.json");
    let user_conflict_seed = concat!(
        "// User owns ctrl+alt+r e\n",
        "[\n",
        "  {\n",
        "    \"key\": \"ctrl+alt+r e\",\n",
        "    \"command\": \"my.custom.action\",\n",
        "    \"when\": \"editorTextFocus && editorLangId == rust\"\n",
        "  }\n",
        "]\n"
    );
    fs::write(&user_kb_path, user_conflict_seed).expect("write user conflict seed");

    let diff_user = sb_user.run_vsp(None, &["diff", "-p", "rust", "--allow-unlocked", "--json"]);
    assert_exit(&diff_user, 0, "diff with user conflict (non-strict)");
    let diff_user_val: Value = serde_json::from_slice(&diff_user.stdout).expect("json");
    let user_conflicts = diff_user_val["keybinding_conflicts"]
        .as_array()
        .expect("conflicts");
    assert_eq!(user_conflicts.len(), 1);
    assert_eq!(user_conflicts[0]["source"], "user");
    assert_eq!(
        user_conflicts[0]["managed_command"],
        "rust-analyzer.expandMacro"
    );
    assert_eq!(user_conflicts[0]["existing_command"], "my.custom.action");

    let strict_user = sb_user.run_vsp(
        None,
        &["sync", "-p", "rust", "--allow-unlocked", "--strict"],
    );
    assert_exit(&strict_user, 1, "sync --strict with user conflict");
    assert_eq!(
        fs::read_to_string(&user_kb_path).expect("re-read"),
        user_conflict_seed,
        "--strict refusal must leave user keybindings.json untouched"
    );

    // Non-strict sync skips the conflicting managed entry and keeps the user's binding intact!
    let apply_user = sb_user.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked", "--json"]);
    assert_exit(&apply_user, 0, "non-strict sync with user conflict");
    let apply_report: Value = serde_json::from_slice(&apply_user.stdout).expect("sync report");
    assert_eq!(
        apply_report["keybindingConflicts"]
            .as_array()
            .expect("keybindingConflicts")
            .len(),
        1
    );
    let final_kb_text = fs::read_to_string(&user_kb_path).expect("read final kb");
    assert!(final_kb_text.contains("// User owns ctrl+alt+r e"));
    let final_kb_val: Value =
        vsp::jsonc::parse_jsonc_value(&final_kb_text, "final").expect("valid jsonc");
    let final_arr = final_kb_val.as_array().expect("arr");
    assert_eq!(
        final_arr.len(),
        6,
        "1 user binding + 5 non-conflicting managed entries (expandMacro skipped to avoid shadowing)"
    );
    assert!(
        final_arr.iter().any(|e| e["command"] == "my.custom.action"),
        "user binding must remain intact"
    );
    assert!(
        !final_arr
            .iter()
            .any(|e| e["command"] == "rust-analyzer.expandMacro"),
        "conflicting managed binding must NOT shadow user binding"
    );
}

#[test]
fn task_8_5_exported_bundle_keybindings_and_sync_from_round_trip() {
    let catalog = load_embedded().expect("embedded catalog");

    // 1. Exported `rust.code-profile` carries all 6 keybindings; `general.code-profile` omits them.
    let rust_bundle = compile_code_profile_bundle(&catalog, "rust").expect("rust bundle");
    assert_eq!(rust_bundle.keybindings.len(), 6);
    let general_bundle = compile_code_profile_bundle(&catalog, "general").expect("general bundle");
    assert!(general_bundle.keybindings.is_empty());

    let export_dir = TempDir::new().expect("export dir");
    export_profiles(&catalog, &["rust".to_string()], export_dir.path(), false)
        .expect("export rust");
    let bundle_path = export_dir.path().join("rust.code-profile");
    let bundle_json: Value =
        serde_json::from_slice(&fs::read(&bundle_path).expect("read bundle")).expect("json");
    assert_eq!(
        bundle_json["keybindings"]
            .as_array()
            .expect("keybindings array")
            .len(),
        6
    );

    // 2. Round-trip through `vsp sync --from rust.code-profile -p rust-roundtrip`.
    let sb = CliSandbox::new();
    let dry_out = sb.run_vsp(
        None,
        &[
            "--dry-run",
            "sync",
            "--from",
            bundle_path.to_str().expect("utf8"),
            "-p",
            "rust-roundtrip",
            "--allow-unlocked",
            "--json",
        ],
    );
    assert_exit(&dry_out, 0, "sync --from --dry-run");
    let dry_val: Value = serde_json::from_slice(&dry_out.stdout).expect("dry json");
    assert_eq!(dry_val["bundle"]["keybindingsCount"], 6);

    let import_out = sb.run_vsp(
        None,
        &[
            "sync",
            "--from",
            bundle_path.to_str().expect("utf8"),
            "-p",
            "rust-roundtrip",
            "--allow-unlocked",
            "--force",
        ],
    );
    assert_exit(&import_out, 0, "sync --from round-trip");

    // Locate the newly registered `rust-roundtrip` profile's location in storage.json.
    let storage: Value = serde_json::from_str(
        &fs::read_to_string(sb.data_dir.join("User/globalStorage/storage.json"))
            .expect("read storage"),
    )
    .expect("parse storage");
    let loc = storage["userDataProfiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["name"] == "rust-roundtrip")
        .and_then(|p| p["location"].as_str())
        .expect("rust-roundtrip location");

    let imported_kb_path = sb
        .data_dir
        .join("User/profiles")
        .join(loc)
        .join("keybindings.json");
    let imported_val: Value = vsp::jsonc::parse_jsonc_value(
        &fs::read_to_string(&imported_kb_path).expect("read imported keybindings.json"),
        "imported",
    )
    .expect("valid jsonc");
    let imported_arr = imported_val.as_array().expect("arr");
    assert_eq!(imported_arr.len(), 6, "all 6 keybindings round-tripped");
    assert!(imported_arr
        .iter()
        .any(|e| e["command"] == "editor.action.goToTypeDefinition" && e["mac"] == "ctrl+f12"));

    let prov: ProfileProvenance = serde_json::from_str(
        &fs::read_to_string(sb.provenance_path("rust-roundtrip")).expect("read provenance"),
    )
    .expect("parse provenance");
    assert_eq!(prov.managed_keybindings.len(), 6);
}

#[test]
fn task_8_6_initial_rust_set_and_manifest_bound_command_prohibition() {
    let catalog = load_embedded().expect("embedded catalog");
    let rust_kbs = catalog.keybindings_for_pack("rust");

    // 1. All 6 required initial Rust commands are present and have zero conflicts against inventory.
    let expected_cmds = [
        "editor.action.goToTypeDefinition",
        "rust-analyzer.childModules",
        "rust-analyzer.expandMacro",
        "rust-analyzer.openDocs",
        "rust-analyzer.openCargoToml",
        "rust-analyzer.peekTests",
    ];
    for cmd in expected_cmds {
        assert!(
            rust_kbs.iter().any(|kb| kb.command == cmd),
            "packs/rust.jsonc must bind '{cmd}'"
        );
    }
    let conflicts = detect_keybinding_conflicts(
        &catalog,
        &["rust-lang.rust-analyzer".to_string()],
        &[],
        &[],
        rust_kbs,
    );
    assert!(
        conflicts.is_empty(),
        "initial Rust keybinding set must have zero conflicts: {conflicts:?}"
    );

    // 2. Binding a command already bound by locked `rust-lang.rust-analyzer` fails `validate_repository`.
    for bound_cmd in ["rust-analyzer.parentModule", "rust-analyzer.joinLines"] {
        let mut files = clone_embedded_map();
        let mut rust_doc = strip_jsonc_to_value(&files["packs/rust.jsonc"]);
        rust_doc["keybindings"]["profile"]
            .as_array_mut()
            .expect("profile array")
            .push(json!({
                "key": "ctrl+alt+r p",
                "command": bound_cmd,
                "when": "editorTextFocus && editorLangId == rust"
            }));
        files.insert(
            "packs/rust.jsonc".to_string(),
            serde_json::to_vec_pretty(&rust_doc).expect("ser"),
        );
        let mutated = load_mutated_snapshot(&files).expect("schema parse ok");
        let report = validate_repository(&mutated);
        assert!(
            !report.is_ok(),
            "binding already-bound command '{bound_cmd}' must fail validate_repository"
        );
        assert!(
            report
                .violations
                .iter()
                .any(|v| v.message.contains(bound_cmd)
                    && v.message.contains("rust-lang.rust-analyzer")),
            "violation must name command '{bound_cmd}' and extension: {:?}",
            report.violations
        );
    }
}

#[test]
fn task_8_7_readme_documented_example_syncs_on_fixture_profile() {
    let readme = fs::read_to_string(repo_root().join("README.md")).expect("read README.md");
    let marker = "// Example keybindings.profile block (excerpt from packs/rust.jsonc)";
    let start = readme
        .find(marker)
        .expect("README.md must contain documented keybindings.profile example");
    let rest = &readme[start..];
    let end = rest
        .find("\n```")
        .expect("fenced jsonc block must terminate");
    let example_jsonc = &rest[..end];

    let example_val: Value =
        vsp::jsonc::parse_jsonc_value(example_jsonc, "README.md example").expect("valid jsonc");
    let example_entries = example_val["keybindings"]["profile"]
        .as_array()
        .expect("documented keybindings.profile array");
    assert_eq!(example_entries.len(), 2);

    // Graft the exact documented example into a temp catalog's `packs/rust.jsonc`, validate, and sync!
    let cat_tmp = copy_v2_catalog_to_temp();
    let rust_pack_path = cat_tmp.path().join("packs/rust.jsonc");
    let mut rust_doc = strip_jsonc_to_value(&fs::read(&rust_pack_path).expect("read rust"));
    rust_doc["keybindings"] = example_val["keybindings"].clone();
    fs::write(
        &rust_pack_path,
        serde_json::to_string_pretty(&rust_doc).expect("ser"),
    )
    .expect("write rust pack");

    let cat = load_from_dir(cat_tmp.path()).expect("load temp catalog with README example");
    let val_report = validate_repository(&cat);
    assert!(
        val_report.is_ok(),
        "README example must pass validate_repository: {:?}",
        val_report.violations
    );

    let sb = CliSandbox::new();
    let sync_out = sb.run_vsp(
        Some(cat_tmp.path()),
        &["sync", "-p", "rust", "--allow-unlocked"],
    );
    assert_exit(&sync_out, 0, "sync README example on fixture profile");

    let synced_kb: Value = vsp::jsonc::parse_jsonc_value(
        &fs::read_to_string(sb.rust_profile_dir().join("keybindings.json"))
            .expect("read synced keybindings.json"),
        "synced",
    )
    .expect("valid jsonc");
    let arr = synced_kb.as_array().expect("array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["command"], "editor.action.goToTypeDefinition");
    assert_eq!(arr[0]["key"], "ctrl+alt+f12");
    assert_eq!(arr[0]["mac"], "ctrl+f12");
    assert_eq!(arr[1]["command"], "rust-analyzer.expandMacro");
    assert_eq!(arr[1]["key"], "ctrl+alt+r e");

    // Verify library API also accepts `KeybindingIdentity` & `InventoryKeybindingEntry` exports cleanly.
    let _id = KeybindingIdentity::new(
        "ctrl+alt+r e",
        "rust-analyzer.expandMacro",
        Some("editorLangId == rust"),
    );
    let _inv_kb = InventoryKeybindingEntry {
        command: "test.cmd".to_string(),
        key: Some("ctrl+k".to_string()),
        mac: None,
        linux: None,
        win: None,
        when: None,
        source: "core".to_string(),
    };
    let _opts = SyncOptions {
        strict: true,
        ..SyncOptions::default()
    };
    let _ = run_sync;
}

#[test]
fn regression_fix1_strict_preflight_zero_mutations_across_profile_bundle_and_user_sync() {
    // Build a temp catalog whose `rust` pack collides with VS Code default `f12`
    // (`editor.action.revealDefinition`).
    let cat_tmp = copy_v2_catalog_to_temp();
    let rust_pack_path = cat_tmp.path().join("packs/rust.jsonc");
    let mut rust_doc = strip_jsonc_to_value(&fs::read(&rust_pack_path).expect("read rust pack"));
    rust_doc["keybindings"]["profile"] = json!([{
        "key": "f12",
        "command": "rust-analyzer.expandMacro",
        "when": "editorTextFocus && editorLangId == rust"
    }]);
    fs::write(
        &rust_pack_path,
        serde_json::to_string_pretty(&rust_doc).expect("ser rust"),
    )
    .expect("write conflicting rust pack");

    let sb = CliSandbox::new();
    // Wrap stub `code` binary to record every invocation to `code.log`.
    let code_log = sb.dir.path().join("code.log");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let stub = sb.bin_dir.join("code");
        let list_file = sb.bin_dir.join("installed.txt");
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{}'\n\
                 case \"$*\" in\n\
                   *--list-extensions*) cat '{}' ; exit 0 ;;\n\
                   *) exit 0 ;;\n\
                 esac\n",
                code_log.display(),
                list_file.display()
            ),
        )
        .expect("write logging stub code");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }

    let storage_path = sb.data_dir.join("User/globalStorage/storage.json");
    let storage_before = fs::read(&storage_path).expect("read initial storage.json");
    let profiles_before: Vec<_> = fs::read_dir(sb.data_dir.join("User/profiles"))
        .expect("read profiles dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    let rtk_dir = sb.xdg_config.join("vsp/rtk");

    // 1. Named profile sync (`run_profile_sync_with_code`) on a BRAND-NEW profile with
    //    `--with rtk-terminal --strict`: must fail BEFORE mutating storage.json, profile dirs,
    //    XDG RTK wrappers, or invoking `code`.
    let prof_out = sb.run_vsp(
        Some(cat_tmp.path()),
        &[
            "sync",
            "-p",
            "brand-new-strict-rust",
            "--preset",
            "rust",
            "--with",
            "rtk-terminal",
            "--allow-unlocked",
            "--force",
            "--strict",
        ],
    );
    assert_exit(&prof_out, 1, "profile sync --strict preflight");
    assert_eq!(
        fs::read(&storage_path).expect("re-read storage.json"),
        storage_before,
        "profile sync --strict must not mutate storage.json"
    );
    let profiles_after: Vec<_> = fs::read_dir(sb.data_dir.join("User/profiles"))
        .expect("read profiles dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        profiles_after, profiles_before,
        "profile sync --strict must not create a new profile directory"
    );
    assert!(
        !rtk_dir.exists(),
        "profile sync --strict must not install XDG RTK wrappers"
    );
    assert!(
        !code_log.exists(),
        "profile sync --strict must not invoke code (no Step 0/Step 2 mutations)"
    );

    // 2. Bundle import (`run_bundle_import_apply`) on a BRAND-NEW profile with `--strict`:
    //    must fail BEFORE mutating storage.json, profile dirs, or invoking `code`.
    let bundle_path = sb.dir.path().join("conflict.code-profile");
    fs::write(
        &bundle_path,
        serde_json::to_string_pretty(&json!({
            "name": "conflict-import",
            "settings": {"editor.tabSize": 4},
            "extensions": {"enabled": ["editorconfig.editorconfig"]},
            "keybindings": [{
                "key": "f12",
                "command": "rust-analyzer.expandMacro",
                "when": "editorTextFocus && editorLangId == rust"
            }]
        }))
        .expect("ser bundle"),
    )
    .expect("write conflict bundle");

    let import_out = sb.run_vsp(
        None,
        &[
            "sync",
            "--from",
            bundle_path.to_str().expect("utf8"),
            "-p",
            "brand-new-import",
            "--allow-unlocked",
            "--force",
            "--strict",
        ],
    );
    assert_exit(&import_out, 1, "bundle sync --from --strict preflight");
    assert_eq!(
        fs::read(&storage_path).expect("re-read storage.json"),
        storage_before,
        "bundle sync --strict must not mutate storage.json"
    );
    let profiles_after_import: Vec<_> = fs::read_dir(sb.data_dir.join("User/profiles"))
        .expect("read profiles dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        profiles_after_import, profiles_before,
        "bundle sync --strict must not create a new profile directory"
    );
    assert!(
        !code_log.exists(),
        "bundle sync --strict must not invoke code"
    );

    // 3. Default user sync (`run_user_default_sync`) with `--with rtk-terminal --strict`:
    //    must fail BEFORE installing XDG RTK wrappers or touching Default settings/keybindings.
    let user_settings = sb.default_user_dir().join("settings.json");
    let user_kb = sb.default_user_dir().join("keybindings.json");
    assert!(!user_settings.exists());
    assert!(!user_kb.exists());

    let user_out = sb.run_vsp(
        Some(cat_tmp.path()),
        &[
            "sync",
            "--user",
            "--preset",
            "rust",
            "--with",
            "rtk-terminal",
            "--allow-unlocked",
            "--strict",
        ],
    );
    assert_exit(&user_out, 1, "user sync --strict preflight");
    assert!(
        !rtk_dir.exists(),
        "user sync --strict must not install XDG RTK wrappers before checking conflicts"
    );
    assert!(
        !user_settings.exists(),
        "user sync --strict must not write Default settings.json"
    );
    assert!(
        !user_kb.exists(),
        "user sync --strict must not write Default keybindings.json"
    );
}

#[test]
fn regression_fix2_preexisting_user_entry_matching_pack_identity_never_claimed_or_deleted() {
    let sb = CliSandbox::new();
    let rust_kb_path = sb.rust_profile_dir().join("keybindings.json");

    // Pre-seed a user-written entry whose `(key, command, when)` happens to match one of the
    // entries in `packs/rust.jsonc` (`rust-analyzer.expandMacro`).
    let user_preexisting = concat!(
        "// User wrote expandMacro before vsp ever synced\n",
        "[\n",
        "  {\n",
        "    \"key\": \"ctrl+alt+r e\",\n",
        "    \"command\": \"rust-analyzer.expandMacro\",\n",
        "    \"when\": \"editorTextFocus && editorLangId == rust\"\n",
        "  }\n",
        "]\n"
    );
    fs::write(&rust_kb_path, user_preexisting).expect("write user pre-existing keybinding");

    // 1. Initial sync adds the OTHER 5 managed entries, leaving the user's entry intact and
    //    NEVER claiming ownership of it in provenance.
    let out1 = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
    assert_exit(
        &out1,
        0,
        "initial sync with pre-existing matching user entry",
    );

    let prov1: ProfileProvenance = serde_json::from_str(
        &fs::read_to_string(sb.provenance_path("rust")).expect("read provenance"),
    )
    .expect("parse provenance");
    assert_eq!(
        prov1.managed_keybindings.len(),
        5,
        "provenance must record ONLY the 5 entries appended by vsp, not the pre-existing user entry: {:?}",
        prov1.managed_keybindings
    );
    assert!(
        !prov1
            .managed_keybindings
            .iter()
            .any(|id| id.command == "rust-analyzer.expandMacro"),
        "vsp must never claim ownership of a pre-existing user entry"
    );

    // 2. Later sync drops BOTH `rust-analyzer.expandMacro` (user-owned!) and
    //    `rust-analyzer.peekTests` (vsp-owned!). Only `peekTests` is removed; `expandMacro` survives!
    let dropped_cat = copy_v2_catalog_to_temp();
    let rust_pack_path = dropped_cat.path().join("packs/rust.jsonc");
    let mut rust_doc = strip_jsonc_to_value(&fs::read(&rust_pack_path).expect("read rust pack"));
    let remaining: Vec<Value> = rust_doc["keybindings"]["profile"]
        .as_array()
        .expect("profile array")
        .iter()
        .filter(|e| {
            e["command"] != "rust-analyzer.expandMacro" && e["command"] != "rust-analyzer.peekTests"
        })
        .cloned()
        .collect();
    assert_eq!(remaining.len(), 4);
    rust_doc["keybindings"]["profile"] = Value::Array(remaining);
    fs::write(
        &rust_pack_path,
        serde_json::to_string_pretty(&rust_doc).expect("ser"),
    )
    .expect("write reduced rust pack");

    let out2 = sb.run_vsp(
        Some(dropped_cat.path()),
        &["sync", "-p", "rust", "--allow-unlocked"],
    );
    assert_exit(
        &out2,
        0,
        "sync after dropping user-written + vsp-written entries",
    );

    let final_val: Value = vsp::jsonc::parse_jsonc_value(
        &fs::read_to_string(&rust_kb_path).expect("read final keybindings"),
        "final",
    )
    .expect("valid jsonc");
    let arr = final_val.as_array().expect("array");
    assert_eq!(
        arr.len(),
        5,
        "1 preserved user entry + 4 remaining vsp entries"
    );
    assert!(
        arr.iter()
            .any(|e| e["command"] == "rust-analyzer.expandMacro"),
        "pre-existing user entry must survive even when pack stops declaring it"
    );
    assert!(
        !arr.iter()
            .any(|e| e["command"] == "rust-analyzer.peekTests"),
        "vsp-written entry must still be removed when pack drops it"
    );
}

#[test]
fn regression_fix3_deserialize_bundle_keybindings_fails_closed_on_malformed_string() {
    let invalid_payloads: &[(&str, &[u8])] = &[
        (
            "malformed json string",
            br#"{"name":"bad","settings":{},"extensions":{"enabled":[]},"keybindings":"{not json"}"#,
        ),
        (
            "scalar inside json string",
            br#"{"name":"bad","settings":{},"extensions":{"enabled":[]},"keybindings":"123"}"#,
        ),
        (
            "unexpected object envelope",
            br#"{"name":"bad","settings":{},"extensions":{"enabled":[]},"keybindings":"{\"wrong\":[]}"}"#,
        ),
        (
            "malformed nested string envelope",
            br#"{"name":"bad","settings":{},"extensions":{"enabled":[]},"keybindings":"{\"keybindings\":\"[bad\"}"}"#,
        ),
        (
            "non-array nested string envelope",
            br#"{"name":"bad","settings":{},"extensions":{"enabled":[]},"keybindings":"{\"keybindings\":\"{}\"}"}"#,
        ),
    ];

    for (label, bytes) in invalid_payloads {
        let err = RawBundleImportDto::parse_bytes(bytes, label)
            .expect_err(&format!("case '{label}' must fail closed"));
        assert_eq!(
            err.exit_code().as_i32(),
            1,
            "case '{label}' must exit 1: {err}"
        );
    }

    // Valid native VS Code string envelopes still parse cleanly.
    let empty_str = RawBundleImportDto::parse_bytes(
        br#"{"name":"ok","settings":{},"extensions":{"enabled":[]},"keybindings":"[]"}"#,
        "empty-array-str",
    )
    .expect("valid [] string");
    assert!(empty_str.keybindings.is_empty());

    let nested_ok = RawBundleImportDto::parse_bytes(
        br#"{"name":"ok","settings":{},"extensions":{"enabled":[]},"keybindings":"{\"keybindings\":\"[{\\\"key\\\":\\\"ctrl+alt+r e\\\",\\\"command\\\":\\\"rust-analyzer.expandMacro\\\",\\\"when\\\":\\\"editorLangId == rust\\\"}]\"}"}"#,
        "nested-envelope",
    )
    .expect("valid nested envelope");
    assert_eq!(nested_ok.keybindings.len(), 1);
    assert_eq!(
        nested_ok.keybindings[0].command,
        "rust-analyzer.expandMacro"
    );
}

#[test]
fn regression_fix4_comment_only_keybindings_json_preserves_comments() {
    let comment_only = concat!(
        "// Place your key bindings in this file to override the defaults\n",
        "/* Personal comment header */\n"
    );

    // 1. Direct parser and empty-desired CST merge succeed and preserve comments byte-for-byte.
    let parsed_empty =
        parse_existing_keybindings_array(comment_only, "comment-only.json").expect("parse ok");
    assert!(parsed_empty.is_empty());

    let noop = merge_keybindings_jsonc(comment_only, &[], &[]).expect("noop merge ok");
    assert!(!noop.changed);
    assert_eq!(noop.content, comment_only);

    // 2. End-to-end `vsp diff` and `vsp sync` preserve user comments above the emitted array.
    let sb = CliSandbox::new();
    let rust_kb_path = sb.rust_profile_dir().join("keybindings.json");
    fs::write(&rust_kb_path, comment_only).expect("write comment-only keybindings.json");

    let diff_out = sb.run_vsp(None, &["diff", "-p", "rust", "--allow-unlocked", "--json"]);
    assert_exit(&diff_out, 0, "diff on comment-only keybindings.json");
    let diff_val: Value = serde_json::from_slice(&diff_out.stdout).expect("diff json");
    assert_eq!(
        diff_val["keybinding_changes"]
            .as_array()
            .expect("keybinding_changes")
            .len(),
        6
    );

    let sync_out = sb.run_vsp(None, &["sync", "-p", "rust", "--allow-unlocked"]);
    assert_exit(&sync_out, 0, "sync on comment-only keybindings.json");

    let synced = fs::read_to_string(&rust_kb_path).expect("read synced");
    assert!(
        synced.starts_with(comment_only),
        "comment-only banner must be preserved verbatim above emitted array; got:\n{synced}"
    );
    let parsed_after: Value =
        vsp::jsonc::parse_jsonc_value(&synced, "synced").expect("valid jsonc after sync");
    assert_eq!(parsed_after.as_array().expect("array").len(), 6);
}

#[test]
fn regression_fix5_conflict_exclusion_keyed_on_full_identity_not_command_when() {
    let catalog = load_embedded().expect("embedded catalog");
    let when = Some("editorTextFocus && editorLangId == rust".to_string());

    // Two distinct managed chords for the SAME `(command, when)` pair.
    let entry_a = KeybindingEntry {
        key: "ctrl+alt+r e".to_string(),
        command: "rust-analyzer.expandMacro".to_string(),
        when: when.clone(),
        mac: None,
        linux: None,
        win: None,
        args: None,
        remove: false,
    };
    let entry_b = KeybindingEntry {
        key: "ctrl+alt+r x".to_string(),
        command: "rust-analyzer.expandMacro".to_string(),
        when: when.clone(),
        mac: None,
        linux: None,
        win: None,
        args: None,
        remove: false,
    };
    // Platform-specific override: `mac: "ctrl+f12"` conflicts with user's `ctrl+f12`, while
    // `entry_d` shares `(command, when)` on an unrelated chord `ctrl+alt+g`.
    let entry_c = KeybindingEntry {
        key: "ctrl+alt+f12".to_string(),
        command: "editor.action.goToTypeDefinition".to_string(),
        when: when.clone(),
        mac: Some("ctrl+f12".to_string()),
        linux: None,
        win: None,
        args: None,
        remove: false,
    };
    let entry_d = KeybindingEntry {
        key: "ctrl+alt+g".to_string(),
        command: "editor.action.goToTypeDefinition".to_string(),
        when,
        mac: None,
        linux: None,
        win: None,
        args: None,
        remove: false,
    };

    let desired = vec![
        entry_a.clone(),
        entry_b.clone(),
        entry_c.clone(),
        entry_d.clone(),
    ];
    let existing = vec![
        json!({
            "key": "ctrl+alt+r e",
            "command": "my.custom.one",
            "when": "editorTextFocus && editorLangId == rust"
        }),
        json!({
            "key": "ctrl+f12",
            "command": "my.custom.mac",
            "when": "editorTextFocus && editorLangId == rust"
        }),
    ];

    let (changes, conflicts) =
        diff_profile_keybindings("keybindings.json", &catalog, &[], &existing, &[], &desired);
    assert_eq!(
        conflicts.len(),
        2,
        "expected 2 user conflicts: {conflicts:?}"
    );
    let planned_keys: Vec<&str> = changes.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(
        planned_keys,
        vec!["ctrl+alt+r x", "ctrl+alt+g"],
        "only the conflicting managed identities may be skipped; non-conflicting chords for the same (command, when) must remain planned"
    );

    let filtered = filter_user_conflicting_entries(&desired, &conflicts);
    let filtered_keys: Vec<&str> = filtered.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(filtered_keys, vec!["ctrl+alt+r x", "ctrl+alt+g"]);
}

#[test]
fn regression_fix6_when_parser_parentheses_empty_or_branches_and_negation() {
    // Valid parenthesized and scoped expressions.
    for valid in [
        "(editorLangId == rust) && editorTextFocus",
        "((editorLangId == rust)) && editorTextFocus",
        "editorLangId == rust && !(foo || bar)",
        "(editorLangId == rust || resourceExtname == .rs) && editorTextFocus",
        "(editorLangId == 'rust' && editorTextFocus) || (resourceExtname == '.rs' && editorTextFocus)",
    ] {
        assert!(
            validate_toolchain_when_scope("rust", valid),
            "expected valid scoped when clause: {valid}"
        );
    }

    // Invalid / malformed / negated / bypass expressions MUST fail closed.
    for invalid in [
        "editorLangId == rust || ",
        "|| editorLangId == rust",
        "editorLangId == rust || || resourceExtname == .rs",
        "!(editorLangId == rust) && editorTextFocus",
        "!(editorLangId == rust || resourceExtname == .rs)",
        "(editorLangId == rust || editorTextFocus) && editorTextFocus",
        "editorLangId != rust && editorTextFocus",
        "(editorLangId == rust && editorTextFocus",
        "editorLangId == rust) && editorTextFocus",
        "editorLangId == rust && ",
    ] {
        assert!(
            !validate_toolchain_when_scope("rust", invalid),
            "expected invalid/unscoped when clause to be rejected: {invalid}"
        );
    }
}

#[test]
fn regression_user_sync_preserves_both_keybinding_conflict_and_perf_experimental_warnings() {
    let sb = CliSandbox::new();
    let user_dir = sb.data_dir.join("User");
    fs::create_dir_all(&user_dir).expect("mkdir User");
    fs::write(
        user_dir.join("keybindings.json"),
        r#"[
  // User owns ctrl+alt+r e
  {
    "key": "ctrl+alt+r e",
    "command": "my.custom.action",
    "when": "editorTextFocus && editorLangId == rust"
  }
]
"#,
    )
    .expect("seed conflicting default-user keybindings.json");

    let out = sb.run_vsp(
        None,
        &[
            "sync",
            "--user",
            "--preset",
            "rust",
            "--with",
            "perf-experimental",
            "--no-rtk",
            "--json",
        ],
    );
    assert_exit(
        &out,
        0,
        "non-strict user sync with conflict and perf-experimental",
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("parse sync report json");
    let warnings: Vec<&str> = report["warnings"]
        .as_array()
        .expect("warnings array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("rust-analyzer.expandMacro") && w.contains("my.custom.action")),
        "SyncReport.warnings must retain keybinding conflict warning; got: {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("perf-experimental") && w.contains("Reload Window")),
        "SyncReport.warnings must retain perf-experimental reload notice; got: {warnings:?}"
    );
}
