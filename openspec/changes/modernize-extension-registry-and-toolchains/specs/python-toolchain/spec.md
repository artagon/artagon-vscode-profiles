## ADDED Requirements

### Requirement: Python Toolchain Extension Layer
The system SHALL define a composable `python` extension layer in `_shared/extensions/python.json` containing `ms-python.python`, `ms-python.vscode-python-envs`, `ms-python.debugpy`, `charliermarsh.ruff`, `ms-pyright.pyright`, and `fill-labs.dependi`.

#### Scenario: Python layer composition
- **WHEN** the `python` toolchain layer is composed
- **THEN** it includes the decoupled modern Python environment, native Ruff server, Pyright, and debugpy adapters.

### Requirement: Python Toolchain Settings Overrides
The system SHALL provide `_overrides/python.jsonc` configuring `charliermarsh.ruff` as default formatter with on-save actions (`source.fixAll.ruff`, `source.organizeImports.ruff`), explicit LSP authority (`"python.languageServer": "None"`) for `ms-pyright.pyright`, native `pytest` Test Explorer integration (`python.testing.pytestEnabled`), and Pyright diagnostic overrides (`reportUnusedImport`, `reportUnusedVariable`) to avoid duplicate squiggles.

#### Scenario: Settings generation
- **WHEN** settings are composed for the `python` profile
- **THEN** `settings.json` contains Ruff formatting on save, pytest Test Explorer configuration, and diagnostic severity overrides.
