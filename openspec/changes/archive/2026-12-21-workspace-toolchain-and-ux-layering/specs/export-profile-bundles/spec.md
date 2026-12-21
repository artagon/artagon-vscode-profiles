## MODIFIED Requirements

### Requirement: Export bundle per profile

The system SHALL create `exports/<profile>.code-profile` for each toolchain-flavor directory under `profiles/` (11 flavors post-migration) containing `settings` from `_merged/<profile>.json` and `extensions.enabled` from `profiles/<profile>/extensions.json`. During the deprecation window, `vspcli --migrate-catalog` replaces legacy `*-{crisp,retina}.code-profile` files with symlinks to `exports/<flavor>.code-profile`; `vspcli --migrate-catalog --finalize` removes them post-deprecation.

#### Scenario: Export includes settings and extensions
- **WHEN** export runs for `rust-profile-crisp` and both source files exist
- **THEN** the bundle contains `settings` from `_merged/rust-profile-crisp.json`
- **AND** `extensions.enabled` is a list of extension IDs from `profiles/rust-profile-crisp/extensions.json`.

#### Scenario: Export includes settings and extensions (post-migration)

- **WHEN** export runs for flavor `rust` and both
  `_merged/rust.json` and `profiles/rust/extensions.json` exist
- **THEN** `exports/rust.code-profile` contains `settings` from
  `_merged/rust.json` AND `extensions.enabled` is a list of extension IDs
  from `profiles/rust/extensions.json`.

#### Scenario: Legacy bundle replaced with symlink during deprecation

- **WHEN** `vspcli --migrate-catalog` runs against a repo containing
  `exports/rust-profile-crisp.code-profile` and
  `exports/rust-profile-retina.code-profile`
- **THEN** `exports/rust.code-profile` is created;
  `exports/rust-profile-crisp.code-profile` is replaced with a symlink
  pointing to `rust.code-profile`; same for `rust-profile-retina`.
  External `raw.githubusercontent.com` URLs to the legacy filenames
  continue to resolve (GitHub serves the symlink target).

#### Scenario: --finalize removes legacy symlinks post-deprecation

- **WHEN** the deprecation window has closed AND the user runs
  `vspcli --migrate-catalog --finalize`
- **THEN** all `exports/<flavor>-{crisp,retina}.code-profile` symlinks
  are removed; only the canonical `exports/<flavor>.code-profile`
  files remain.

#### Scenario: Bundle settings include UX-agnostic content only

- **WHEN** export runs for flavor `rust`
- **THEN** the resulting bundle's `settings` object does NOT contain
  any of the keys reserved for the workspace UX layer
  (`editor.fontFamily`, `editor.fontSize`, `workbench.colorTheme`,
  `workbench.iconTheme`). UX is applied at the workspace layer per the
  `compose-profile-settings` capability.

## ADDED Requirements

### Requirement: Bundle regeneration after migration

`vspcli --migrate-catalog` SHALL regenerate `exports/` atomically: take an unconditional PID-suffixed backup to `<repo>/.cache/migrate-catalog-backup-<pid>/`, build sibling `.new/` trees, swap `<dir>/` -> `<dir>.old/` and `<dir>.new/` -> `<dir>/` via POSIX `rename(2)`, create deprecation symlinks, and remove `.old/` on success. Failures before rename clean `.new/`; partial renames are recoverable via `--doctor`; post-rename symlink failures are re-runnable via `--refresh-symlinks`.

#### Scenario: Atomic regeneration with sibling-tree rename

- **WHEN** `vspcli --migrate-catalog` runs successfully
- **THEN** the final state contains 11 canonical `exports/<flavor>
  .code-profile` files (real files, not symlinks), plus 22
  deprecation-window symlinks pointing to them; no `.new` or `.old`
  sibling directories remain.

#### Scenario: SIGKILL between rename steps

- **WHEN** `vspcli --migrate-catalog` is SIGKILL'd between the
  `exports/` and `profiles/` rename steps
- **AND** the user later runs `vspcli --migrate-catalog --doctor`
- **THEN** `--doctor` detects the inconsistent state (`exports.new/`
  swapped, `profiles.new/` not yet swapped), reports the remaining
  work to stdout, and exits 0 without modifying anything.

#### Scenario: Backup is unconditional

- **WHEN** any `vspcli --migrate-catalog` invocation begins
- **THEN** the backup directory under `<repo>/.cache/migrate-catalog-
  backup-<pid>/` is created BEFORE any rename or write; the backup is
  not optional.
