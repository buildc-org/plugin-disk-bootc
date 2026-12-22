# Contributing

The [buildc-org contributing guide](https://github.com/buildc-org/.github/blob/main/CONTRIBUTING.md)
sets the rules every repository shares: one feature per pull request, the typed
title, the sign-off, the AI use policy, the code of conduct and where to report
a vulnerability.

## Checks

A pull request merges after these checks and GitHub's CodeQL analysis pass:

- `lint` runs `./lint.sh`: rustfmt, the dependency policy, clippy and the tests.
- `msrv` runs `cargo nextest run --locked --profile ci` on the `rust-version`
  that `Cargo.toml` states.
- `typed-title` checks the pull request title.

Run `./lint.sh --fix` to format and `./lint.sh` before you push. `./lint.sh` is
the check CI runs.
