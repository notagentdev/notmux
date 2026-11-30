# Agent detection manifests

The `*.toml` files in this directory are the screen-detection manifests of
[herdr](https://github.com/herdrdev/herdr) (`src/detect/manifests/`, taken
from notherdr commit f62b645, 2026-10-31), used unchanged. They are licensed
under the Apache License 2.0; see `LICENSE-APACHE` in this directory.

The engine that evaluates them (`../agent_manifest.rs`) is a port of herdr's
`src/detect/manifest.rs`. Changes against herdr: the manifests are bundled
only (no remote updates, no local overrides), agents are named by NotMux's
kind ids (`antigravity` for herdr's `agy`), and the explain output is
reduced to what `notmux agent-explain` shows.
