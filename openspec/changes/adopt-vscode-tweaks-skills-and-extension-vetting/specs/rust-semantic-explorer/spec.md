# Rust Semantic Explorer Delta

## Purpose

Define the prototype VS Code extension that shows a Rust workspace by its logical structure instead of its files: what the tree contains, where its data comes from, how it refreshes and what it must not do.

## ADDED Requirements

### Requirement: Tree shape

The explorer SHALL present a tree of workspace, package, target, module, type and member. Types SHALL include structs, enums, traits, unions and type aliases. Members SHALL include fields, enum variants, methods and associated items. Library, binary, test and example targets SHALL be distinguishable.

#### Scenario: Package with a library and a binary
- **GIVEN** a package that defines a library target and a binary target
- **WHEN** the user expands the package node
- **THEN** two target nodes appear, labelled by kind.

#### Scenario: Enum is expanded
- **WHEN** the user expands an enum node
- **THEN** its variants and methods appear as children.

### Requirement: Data sources

The explorer SHALL read packages and targets from Cargo metadata, and modules, types and members from the language server already running for the workspace. It SHALL NOT start a second language server.

#### Scenario: Explorer is opened in a large workspace
- **WHEN** the user opens the explorer view
- **THEN** exactly one rust-analyzer server process exists for the workspace.

### Requirement: Methods are grouped under their type

Methods and associated items from every implementation block of a type in the same file SHALL appear under that type's node, with trait implementations distinguishable from inherent ones.

#### Scenario: Type has two implementation blocks
- **GIVEN** a struct with an inherent block and a trait implementation in the same file
- **WHEN** the user expands the struct node
- **THEN** methods from both blocks appear under it, and the trait implementation is labelled with the trait name.

### Requirement: Module resolution

The explorer SHALL show inline modules and file modules as module nodes, and SHALL follow a module declared with an explicit path attribute to its file.

#### Scenario: Module uses an explicit path
- **GIVEN** a module declaration that names its file with a path attribute
- **WHEN** the user expands that module node
- **THEN** the children come from the named file.

### Requirement: Lazy loading and caching

The explorer SHALL load a module's symbols only when its node is expanded, and SHALL reuse the result until the file changes.

#### Scenario: View is opened without expanding anything
- **WHEN** the user opens the explorer on a workspace with many modules
- **THEN** no per-file symbol request is made.

### Requirement: Refresh

The explorer SHALL refresh the affected nodes after a Rust source file or a Cargo manifest is saved, without collapsing unrelated nodes.

#### Scenario: A method is added
- **GIVEN** an expanded type node
- **WHEN** the user adds a method to that type and saves
- **THEN** the new method appears under the node and other expanded nodes stay expanded.

### Requirement: Server readiness

While the language server has not finished loading, the explorer SHALL show package and target nodes and a loading state for their contents, and SHALL fill them in when the server becomes ready.

#### Scenario: View is opened during indexing
- **WHEN** the user opens the explorer before the language server is ready
- **THEN** packages and targets are visible, modules show a loading state, and they populate without user action once indexing completes.

### Requirement: Navigation

Selecting a node SHALL open its definition. The explorer SHALL offer a command that reveals the symbol under the editor cursor in the tree.

#### Scenario: Reveal the current symbol
- **GIVEN** the cursor inside a method body
- **WHEN** the user runs the reveal command
- **THEN** the tree expands to that method and selects it.

### Requirement: Filters

The explorer SHALL offer a filter that shows types only and a filter that shows publicly visible items only.

#### Scenario: Types-only filter
- **WHEN** the user turns on the types-only filter
- **THEN** free functions, constants and statics are hidden.

### Requirement: Activation limits

The extension SHALL activate only when a workspace contains a Cargo manifest or when its view is opened.

#### Scenario: Non-Rust workspace
- **WHEN** VS Code opens a workspace with no Cargo manifest and the view is not opened
- **THEN** the extension is not activated.

### Requirement: Untrusted workspaces

In an untrusted workspace the extension SHALL NOT run Cargo or any other program, and SHALL show a message explaining why the tree is empty.

#### Scenario: Workspace is untrusted
- **WHEN** the explorer view is opened in an untrusted workspace
- **THEN** no child process is started and the view shows the trust message.

### Requirement: Optional public API view

The explorer MAY offer a public API view built from rustdoc's machine-readable output. That view SHALL be off by default and SHALL report clearly when the required toolchain is not installed.

#### Scenario: Required toolchain is missing
- **GIVEN** a host without the toolchain the public API view needs
- **WHEN** the user turns the view on
- **THEN** the explorer states which toolchain is missing and the standard tree keeps working.

### Requirement: Prototype distribution

The extension SHALL be built and installed locally only. It SHALL NOT be published to a registry by this change, SHALL NOT collect telemetry, and SHALL be excluded from the vsp binary and its release archives.

#### Scenario: Release archive is built
- **WHEN** a maintainer builds the vsp release archives
- **THEN** no file from the extension project is included.
