# Security

Report a vulnerability privately through [GitHub's security advisories](https://github.com/garthdw/benches/security/advisories/new), not in a public issue. Include the version (`benches --version`), your OS, and the steps or terminal output that trigger it.

Fixes go into the next release, so only the [latest release](https://github.com/garthdw/benches/releases/latest) is supported.

Program output is untrusted: a program, or a server you connect to, must not be able to run commands, read files or read the clipboard without your permission by what it prints. Plugins and `config.toml` are trusted, and [run with your permissions](docs/plugins/_index.md#trust).
