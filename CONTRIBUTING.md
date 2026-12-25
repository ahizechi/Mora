# Contributing

Bug reports, ideas and pull requests are welcome.

- **Something isn't working, or you have an idea?** [Open an issue](https://github.com/ahizechi/Mora/issues/new/choose).
- **Have a question?** Ask on [Discord](https://discord.gg/JtQRMeSfvD).
- **Found a security problem?** Report it privately: see [SECURITY.md](SECURITY.md).

## Pull requests

For anything bigger than a small fix, open an issue first so we can agree on it before you spend
time on it.

1. Set up the build with [Build it yourself](README.md#build-it-yourself).
2. Keep each pull request to one change, and say what it does and how you tested it.
3. Before you open it, run:

   ```powershell
   cargo fmt --all --check
   cargo clippy --workspace --all-targets
   cargo test --workspace
   ```

Some things to know first:

- Mora only delays and forwards the stream. It never decodes or re-encodes video or audio.
- Text people see needs English, Spanish, French and German.
- Never put a real stream key, password or personal detail in code, tests or screenshots.

Mora is under the [GNU GPL v3](LICENSE), and so is anything you contribute.
