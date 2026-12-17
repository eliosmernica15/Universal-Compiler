# Installation

There is not yet a package-manager installer or published release to install. Build the
executable from the source repository with Rust stable; the workspace MSRV is Rust 1.90.

## Build from source

Install Rust with rustup, including the `rustfmt` and `clippy` components, then clone the
repository and build the locked workspace:

```powershell
git clone https://github.com/eliosmernica15/Universal-Compiler.git
Set-Location Universal-Compiler
cargo build --workspace --release --locked
```

On macOS or Linux, use the equivalent shell commands:

```sh
git clone https://github.com/eliosmernica15/Universal-Compiler.git
cd Universal-Compiler
cargo build --workspace --release --locked
```

The executable is `target/release/universal` on macOS/Linux and
`target\release\universal.exe` on Windows. Run it from a project directory to analyze that
directory, or use `universal --help` for the available commands.

## Optional target validation

The analyzer itself does not require JavaScript or Python toolchains. The fixed validation
commands require the relevant local compiler/interpreter. No dependencies are installed
automatically. Details and limitations are in [`TOOLCHAINS.md`](TOOLCHAINS.md).

The release workflow is configured to package native artifacts and checksums, but until a
release is published, building from source is the supported installation path.

## Verify release artifacts

When tagged release assets are available, verify each archive and its companion SBOM using the
published `.sha256` files: `sha256sum --check <file>.sha256` on Linux,
`shasum -a 256 --check <file>.sha256` on macOS, or
`sha256sum.exe --check <file>.sha256` in Windows Git Bash. Verify the signed GitHub artifact
attestation for each downloaded asset with:

```sh
gh attestation verify <asset-path> --repo eliosmernica15/Universal-Compiler
```

The CycloneDX SBOM describes the locked workspace dependency graph and is not a
platform-specific binary SBOM.
