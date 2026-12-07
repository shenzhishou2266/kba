# Vendored `app-core`

This directory contains only the `app-core` package from Nightingale, copied into
the kba workspace so the build no longer depends on a sibling checkout:

- Upstream: <https://github.com/rzru/nightingale.git>
- Commit: `ab2d1b0` ("feat: re-run setup nudge", 2026-11-30)
- License: GPL-3.0-or-later (the kba project follows the same license when distributed)

## Why it is vendored

`kba-bridge` uses a small part of `app-core` (library database, scanner, analysis
queue, lyrics, profiles, vendored analyzer setup), but `app-core` itself is a
~700 KB package with SQLite, media metadata and analyzer scripts. Keeping it as a
path dependency to `../../../Nightingale/app-core` made every kba build depend on
an unrelated checkout that could be moved or deleted. Vendoring just this package
keeps the dependency graph self-contained without pulling in Nightingale's client.

## Applied changes

The source was restored from the pre-deletion backup of Nightingale's uncommitted
work:

1. `git clone` + `git checkout ab2d1b0`
2. apply the backup's `changes.patch` (19 modified files; the `app-core` part
   includes the new `src/recordings.rs` and the modified `src/lib.rs`)
3. copy the backup's untracked `app-core/src/recordings.rs`

Only the `app-core` subtree is vendored; the `client/` changes from the backup are
not used by kba.

Local edits kept on top of upstream:

- removed `[lints] workspace = true` from `Cargo.toml` (there is no parent
  workspace for a non-member path dependency)
- added `license = "GPL-3.0-or-later"` to `Cargo.toml` and copied the GPL text to
  `LICENSE`; upstream metadata did not carry a license field
- `src/scanner.rs`, `src/lyrics.rs`, `src/lrc.rs`: after a scan, import a local
  song's same-named `.lrc` / `.elrc` into the lyrics cache. Timed LRC is stored
  with per-line windows (playback works immediately, later analysis aligns
  inside those windows); untimed LRC is stored as plain lines. Existing
  transcripts/lyrics are never overwritten.
- `src/lib.rs`: also re-export `QueuedStatus` next to `AnalysisQueue`.
- `src/scanner.rs`: add `SongsStore::load_all_with(&AnalysisQueue)` so callers
  that already loaded the queue can reuse that snapshot for
  `analysis_busy_count`; `load_all()` delegates to it and keeps its signature.
- `src/config.rs`, `src/source/*`, `src/media_server.rs`, `src/scanner.rs`:
  add `LibrarySource::Folders { paths }` so several local music roots scan into
  the same songs table. `Folder` stays for configs written by older builds.
  Folder scans prune against the union of every root (adding or removing one
  folder no longer wipes the others), and `clear_library()` empties the table
  when the last folder is removed.
- `src/usdx.rs`: decode sidecar `.lrc` / `.elrc` and USDX text with
  `encoding_rs` / `chardetng`. UTF-8 and UTF-16 BOMs are authoritative;
  otherwise the encoding is detected, so GBK/GB18030 lyrics no longer turn
  into CP1252 mojibake. Added the `encoding_rs` and `chardetng` dependencies.

`build.rs` still looks for a `.env` next to the package's parent
(`vendor/.env`); the only forwarded key is `PIXABAY_API_KEY` and a missing file is
ignored.

## Updating

Replace this directory with a new `app-core` from the desired Nightingale commit,
re-apply any local changes listed above, then run:

```text
cargo check -p kba-app
cargo test -p kba-app
```

Keep `version = "1.4.1"` unless `Cargo.lock` is intentionally refreshed; the
workspace pins `lofty 0.23.x`, which is yanked upstream.
