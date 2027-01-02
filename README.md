# Zed with Spaces (fork)

This is an unofficial fork of [Zed](https://github.com/zed-industries/zed), not affiliated with Zed Industries. It is for working with several AI coding agents at once: Claude Code, Codex, OpenCode or Zed's own agent, in the agent panel or as CLIs in terminals.

- **Branch:** [`session-bar`](https://github.com/nikos-glikis/zed/tree/session-bar)
- **Based on:** Zed [`v1.34.0`](https://github.com/nikos-glikis/zed/tree/v1.34.0) (stable)
- **What differs from stock Zed:** [the list of changes](fork/2026-12-15-changes-from-stock-zed.md), or [the full diff against v1.34.0](https://github.com/nikos-glikis/zed/compare/v1.34.0...session-bar)

## What it changes

- **Spaces instead of projects.** A space keeps its own folder, open files, terminals and agent sessions. Several spaces can use the same folder. Changing folder keeps the space.
- **A space bar replaces the threads sidebar.** It lists your spaces, with labels, and under each one its agent sessions and terminals. CLI agents (`claude`, `codex`, `opencode`) running in any terminal are tracked too.
- **Agent status at a glance:** working, waiting for you, failed, or finished while you were elsewhere, with a desktop notification.
- **Everything comes back after a restart:** every space, its agent sessions, and the terminal agents' resume command, typed at the prompt.
- Plus many smaller agent panel changes: file, class and function names in agent messages are links; tool calls fold into groups; fork and rename agent sessions; back and forward also go through the agent panel.

The full list is in [`fork/2026-12-15-changes-from-stock-zed.md`](fork/2026-12-15-changes-from-stock-zed.md). The design and implementation notes are in [`fork/2026-12-13-session-bar-requirements.md`](fork/2026-12-13-session-bar-requirements.md).

## Build and run

Follow Zed's own build guide for your platform ([Linux](./docs/src/development/linux.md), [macOS](./docs/src/development/macos.md), [Windows](./docs/src/development/windows.md)). On Linux:

```sh
git clone -b session-bar https://github.com/nikos-glikis/zed.git && cd zed
script/linux            # installs the system libraries the build needs
cargo build --release -p zed
target/release/zed
```

## Before you switch

- **It uses the same data as stock Zed** (on Linux `~/.local/share/zed`): your settings, keymap and history carry over. Back that folder up first.
- **Don't go back and forth with stock Zed.** Stock Zed doesn't know spaces and saves its own sidebar over them. The fork copies Zed's databases, settings and keymap to `~/.local/share/zed/backups/` at each start and daily; see `RESTORE.txt` in a backup.
- **It doesn't update itself.** Stock Zed's updater would install stock Zed over it. To update, pull the branch and build again.

---

The rest of this file is Zed's own README.

# Zed (upstream README)

[![Zed](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/zed-industries/zed/main/assets/badge/v0.json)](https://zed.dev)
[![CI](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml/badge.svg)](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml)

Welcome to Zed, a high-performance, multiplayer code editor from the creators of [Atom](https://github.com/atom/atom) and [Tree-sitter](https://github.com/tree-sitter/tree-sitter).

![Zed screenshot](./assets/readme/screenshot.png)

---

### Installation

On macOS, Linux, and Windows you can [download Zed directly](https://zed.dev/download) or install Zed via your local package manager ([macOS](https://zed.dev/docs/installation#macos)/[Linux](https://zed.dev/docs/linux#installing-via-a-package-manager)/[Windows](https://zed.dev/docs/windows#package-managers)).

Other platforms are not yet available:

- Web ([tracking discussion](https://github.com/zed-industries/zed/discussions/26195))

### Developing Zed

- [Building Zed for macOS](./docs/src/development/macos.md)
- [Building Zed for Linux](./docs/src/development/linux.md)
- [Building Zed for Windows](./docs/src/development/windows.md)

### Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for ways you can contribute to Zed.

Also... we're hiring! Check out our [jobs](https://zed.dev/jobs) page for open roles.

### Licensing

Zed source code is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked.

License information for third party dependencies must be correctly provided for CI to pass.

We use [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) to automatically comply with open source licenses. If CI is failing, check the following:

- Is it showing a `no license specified` error for a crate you've created? If so, add `publish = false` under `[package]` in your crate's Cargo.toml.
- Is the error `failed to satisfy license requirements` for a dependency? If so, first determine what license the project has and whether this system is sufficient to comply with this license's requirements. If you're unsure, ask a lawyer. Once you've verified that this system is acceptable add the license's SPDX identifier to the `accepted` array in `script/licenses/zed-licenses.toml`.
- Is `cargo-about` unable to find the license for a dependency? If so, add a clarification field at the end of `script/licenses/zed-licenses.toml`, as specified in the [cargo-about book](https://embarkstudios.github.io/cargo-about/cli/generate/config.html#crate-configuration).

## Sponsorship

Zed is developed by **Zed Industries, Inc.**, a for-profit company.

If you’d like to financially support the project, you can do so via GitHub Sponsors.
Sponsorships go directly to Zed Industries and are used as general company revenue.
There are no perks or entitlements associated with sponsorship.
