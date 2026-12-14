# Hoot

Hoot is a Rust binary for investigating issues together in a Slack thread.
The first build supports `--help` and `--version`. Slack connections and
PostgreSQL storage through SQLx are planned.

## Get started

Install [rustup](https://rustup.rs/), Make and a C linker. On Debian or
Ubuntu, `build-essential` provides Make and the linker.

```sh
git clone https://github.com/pmdroid/hoot.git
cd hoot
make bootstrap
cargo run --locked -- --help
make check
```

Rustup reads [rust-toolchain.toml](rust-toolchain.toml) to select stable
Rust with rustfmt and Clippy. The current build needs no service credentials.

## Development

| Command | Effect |
| --- | --- |
| `make bootstrap` | Verify rustfmt and Clippy, then build the binary using `Cargo.lock`. |
| `make format` | Format Rust sources in place. |
| `make format-check` | Report formatting differences without changing files. |
| `make lint` | Run Clippy on all targets and treat warnings as errors. |
| `make test` | Run the Rust tests. |
| `make check` | Check formatting, lint and run tests. |

## Paws and Closeout

Paws reads [mise.toml](mise.toml) to provision Rust and
[.agents/paws.yaml](.agents/paws.yaml) to run tests on the runner.
The [Closeout policy](.agents/closeout.yaml) runs bootstrap once before
the `beforePR` checks. It invokes `cargo test` directly so Paws can select
affected crates. With one crate, this runs the full suite.
