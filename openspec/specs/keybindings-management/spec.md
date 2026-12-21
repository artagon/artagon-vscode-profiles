# keybindings-management Specification

## Purpose

Define how packs declare keybindings and how vsp applies them to a profile without disturbing bindings the user wrote.

## Requirements

### Requirement: Packs declare keybindings

A pack SHALL be able to declare keybinding entries for the profile layer. Each entry SHALL carry a key, a command and a `when` clause, and MAY carry platform-specific keys for macOS and Linux in the same entry.

#### Scenario: Entry with a platform-specific key
- **GIVEN** a pack entry with a default key and a macOS key
- **WHEN** the profile is synced on macOS
- **THEN** the profile's keybindings file contains one entry carrying both keys.

### Requirement: Language pack bindings are scoped

A keybinding declared by a toolchain pack SHALL have a `when` clause that limits it to that toolchain's language. `vsp dev validate` SHALL fail for a toolchain pack entry without such a clause.

#### Scenario: Rust binding without a language scope
- **WHEN** the `rust` pack declares a binding whose `when` clause does not restrict it to Rust files
- **THEN** `vsp dev validate` fails and names the entry.

### Requirement: Merge identity and ownership

vsp SHALL identify a keybinding entry by its key, command and `when` clause together. It SHALL add missing managed entries, SHALL leave every entry it did not write unchanged, and SHALL remove an entry only when vsp wrote it in an earlier sync and no selected pack declares it any more. Ownership SHALL be recorded outside the keybindings file.

#### Scenario: User has their own bindings
- **GIVEN** a profile keybindings file with user-written entries and comments
- **WHEN** the profile is synced with a pack that declares two entries
- **THEN** the two entries are added and the user's entries and comments are byte-for-byte unchanged.

#### Scenario: A pack drops an entry
- **GIVEN** an entry vsp wrote in an earlier sync that no selected pack declares now
- **WHEN** the profile is synced
- **THEN** that entry is removed and no other entry changes.

#### Scenario: User reformats the file
- **GIVEN** a keybindings file the user reformatted after an earlier sync
- **WHEN** the profile is synced
- **THEN** vsp still recognises the entries it owns and does not duplicate them.

### Requirement: Conflict reporting

vsp SHALL report a conflict when a managed entry uses a key that the baseline VS Code defaults, a locked extension manifest or a user-written entry already binds in an overlapping context. It SHALL NOT remove or rewrite the conflicting binding. A conflict SHALL fail the run only under `--strict`.

#### Scenario: Key is already bound by an extension
- **GIVEN** a managed entry whose key a locked extension binds for the same language
- **WHEN** the user runs `vsp diff` for the profile
- **THEN** the plan lists the conflict with both commands and exits `0` without `--strict`.

### Requirement: Removal entries are explicit

vsp SHALL write an entry that unbinds a default command only when a pack declares that removal explicitly.

#### Scenario: Pack declares no removals
- **WHEN** a profile is synced with packs that declare no removal entries
- **THEN** the keybindings file contains no unbinding entries written by vsp.

### Requirement: Target file selection

vsp SHALL write managed keybindings to the keybindings file of the selected profile. It SHALL write to the Default profile's file only when the Default profile is the explicit target.

#### Scenario: Named profile is synced
- **WHEN** the user runs `vsp sync -p rust`
- **THEN** only the `rust` profile's keybindings file changes.

### Requirement: Keybinding changes appear in plans and bundles

Keybinding additions, removals and conflicts SHALL appear in `vsp diff` and in dry-run output. Exported profile bundles SHALL include the managed keybindings.

#### Scenario: Dry run
- **WHEN** the user runs `vsp sync -p rust --dry-run`
- **THEN** the output lists each keybinding change and no file is written.

### Requirement: Initial Rust keybinding set

The `rust` pack SHALL declare bindings for Go to Type Definition and for rust-analyzer commands that the locked extension manifest leaves unbound, starting with locating child modules, expanding a macro, opening documentation, opening `Cargo.toml` and peeking related tests. It SHALL NOT declare a binding for a command the locked manifest already binds.

#### Scenario: Manifest already binds a command
- **GIVEN** a locked rust-analyzer manifest that binds the parent-module command
- **WHEN** a maintainer runs `vsp dev validate`
- **THEN** validation fails if the `rust` pack also declares a binding for that command.
