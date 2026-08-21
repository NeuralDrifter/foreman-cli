# Contributing

Thanks for helping improve foreman-cli.

## Before opening a change

1. Open an issue for substantial behavior or architecture changes so the scope
   and security consequences can be agreed first.
2. Keep each change focused. Do not combine unrelated cleanup with a feature or
   fix.
3. Preserve the trust boundaries described in
   [docs/architecture.md](docs/architecture.md).
4. Do not commit API keys, exported credentials, chat transcripts, recovery
   data, build output, or other private local state.

## Development setup

```powershell
git clone --recurse-submodules https://github.com/NeuralDrifter/foreman-cli.git
Set-Location foreman-cli
cargo build
```

A current stable Rust toolchain with Rust 2024 edition support is required.
`rust-analyzer` is optional at runtime but recommended for development.

## Required verification

Run the complete local gate before submitting a pull request:

```powershell
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
git diff --check
```

Behavior changes need focused tests covering the normal case and relevant
failure boundaries. Keep platform-specific behavior explicit: foreman-cli
currently targets Windows and executes commands through PowerShell 5.1.

## Pull requests

- Explain the problem and why the proposed boundary is appropriate.
- List the verification you actually ran.
- Call out security, compatibility, or data-migration consequences.
- Keep commit messages imperative and descriptive.
- Update README or architecture documentation when user-visible behavior or a
  trust boundary changes.

For vulnerabilities, follow [SECURITY.md](SECURITY.md) instead of opening a
public issue.
