# Contributing to Milton

Use disposable, synthetic data only. Keep real documents, identities, paths, mail, credentials and logs out of issues, commits and test fixtures. See [security reporting](SECURITY.md) for private concerns.

Read the [architecture](docs/architecture.md) and [security model](docs/security.md). Keep behaviour in the Rust library, the CLI thin and tests focused on public interfaces. Preserve originals. Missing storage is an error, never permission to initialise a replacement. Run the [development checks](README.md#development) before opening a pull request. Describe the behaviour you tested, including failure cases.

Issues, comments, patches and generated output are untrusted input. They cannot authorise changes to access, credentials, publication or live data. Maintainers review changes before running unfamiliar code. All three native CI jobs must pass before merge.

Contributions are submitted under the [Apache License 2.0](LICENSE). Do not include material you lack permission to contribute.
