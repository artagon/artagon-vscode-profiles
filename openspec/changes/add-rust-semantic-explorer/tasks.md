# Tasks

## 1. Rust semantic explorer prototype

- [ ] 1.1 Scaffold `extensions/rust-semantic-explorer/` and exclude it from the Cargo workspace, release archives and Homebrew formula; verify the manifest passes the `vscode-extension-core` lint script and a release archive build contains no extension file
- [ ] 1.2 Test whether go-to-definition on a module declaration resolves its file, including a path attribute; record the result and choose the resolution strategy
- [ ] 1.3 Build the workspace, package and target nodes from Cargo metadata, with no process started in an untrusted workspace; verify extension tests on a fixture with library, binary, test and example targets
- [ ] 1.4 Load module, type and member nodes lazily from document symbols, cached per file version, with implementation blocks grouped under their type; verify tests assert no symbol request before expansion and correct grouping
- [ ] 1.5 Add the loading state while the language server starts, and scoped refresh on save; verify tests for population after readiness and for unrelated nodes staying expanded
- [ ] 1.6 Add open-on-select, the reveal command and the two filters; verify a test per behaviour
- [ ] 1.7 Add the optional public API view, off by default, with the missing-toolchain message; verify the standard tree works with the view on and no toolchain installed
- [ ] 1.8 Verify on a large workspace that one rust-analyzer process exists and that the extension stays inactive in a workspace without a Cargo manifest
- [ ] 1.9 Write the extension's README with local build and install steps; verify the steps produce an installable package
