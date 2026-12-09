# Contributing to LightShuttle

LightShuttle is currently in **pre-alpha**. The project lives in public so the design phase happens transparently, not because external contributions can be accepted yet. The information below describes the conventions that will be applied once the project opens for contributions.

## Conventions

LightShuttle follows the Nubster general coding standards documented in [nubster-docs](https://github.com/nubster-opensources/nubster-docs/tree/main/docs/reference/coding-standards). In short:

- **Trunk-Based Development**, feature branches `feature/<issue>-<slug>` from `main`, never commit directly on `main`.
- **Conventional Commits**, all commit messages follow the `type(scope): description` format, enforced by `cog verify` in the commit-msg hook.
- **Rust style**, workspace lints `clippy::all` and `clippy::pedantic` set to `deny`, MSRV pinned in `rust-toolchain.toml` and `Cargo.toml`.
- **No competitor mentions**, the source code, commit messages, pull requests and documentation never name competing tools.
- **English everywhere**, rustdoc comments, the `lightshuttle.yml` schema, commit messages, issues and project documentation are all written in English.

## Local setup (when the project opens)

```bash
# Pin the Rust toolchain via rustup
rustup show

# Install local git hooks
lefthook install

# Run tests
cargo test --workspace --all-features
```

## Discussion before code

Open an issue or a discussion before writing code for anything that changes the public surface: the YAML schema, the resource catalog, the dashboard surface or the production export formats. Design decisions are taken there, in public, and the BDFL has the final say (see [docs/GOVERNANCE.md](docs/GOVERNANCE.md)). Small fixes and documentation improvements can go straight to a pull request.

## Contributor License Agreement

Contributions to this project are governed by the Nubster Contributor License Agreement, hosted at [github.com/nubster-opensources/cla](https://github.com/nubster-opensources/cla).

On your first pull request, the CLA Assistant bot will automatically prompt you to sign the CLA. Once signed, your signature applies to all current and future contributions to any `nubster-opensources` project.

The CLA is a license grant (not a copyright assignment): you keep the copyright on your contributions and grant Nubster a broad license to use, sub-license, and re-license them.

## License

By contributing, you agree that your contributions shall be dual-licensed under the [MIT license](./LICENSE-MIT) and the [Apache License 2.0](./LICENSE-APACHE), at the user's option.

Copyright © Nubster.
