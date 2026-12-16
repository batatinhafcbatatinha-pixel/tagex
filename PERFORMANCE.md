# Performance notes

## 2026-12-16

Machine: Windows 11, release builds, other builds possibly running in parallel (A/B runs were
interleaved; medians reported). Synthetic library: 100,000 small files (`.jpg/.txt/.mp4/.pdf/.rs`,
junk content) in 500 folders under the temp directory, indexed with `TAGEX_DATA` pointing at a
scratch folder so no real library was touched.

| Metric | Before | After |
|---|---|---|
| `tagex.exe` size (release) | 19,458,048 B | 17,332,736 B (-10.9%) |
| Crates in `Cargo.lock` | 465 | 453 |
| Rescan of an unchanged 100k-file source (scanner only, median of 6) | 3.93 s | 0.21 s |
| First scan of the same source (median of 3) | 5.08 s | 5.03 s (unchanged) |
| App launch with the 100k library indexed: CPU time in the first 12 s (median of 3) | 5.66 s | 3.55 s |
| Same launch: working set at 17 s / peak (median of 3) | 297 / 334 MB | 270 / 315 MB |
| Empty library: process start to window (median of 3) | ~200 ms | ~200 ms |
| Empty library: idle CPU over 10 s | 0–31 ms | 47–78 ms (noise; no repaint loop) |

### What changed

1. **Scanner skips unchanged files** (`src/scanner.rs`). Every launch rescans every source, and the
   old scan upserted every file just to bump its `seen` stamp, which rewrote every row (and the
   `files_source(source_id, seen)` index) on each start. The scan now loads the source's known
   files (`path -> id, size, mtime`) first, upserts only new/changed files (`RETURNING id`), and
   marks missing the known ids it did not see, still sparing folders that failed to list.
   The directory walk itself takes only ~0.1–0.2 s for 100k local files; the database writes
   were 95% of the scan time. A rescan of an unchanged library now writes nothing to the
   database. Trade-off: the scanner thread briefly holds a `path -> id` map of the source
   (memory proportional to the number of files; not measured separately), released when the
   scan ends.
2. **Release profile** (`Cargo.toml`): `lto = "fat"`, `codegen-units = 1`, `strip = true`.
   `panic` stays `unwind` so a panicking worker thread does not abort the app. A fresh release
   build takes longer (several minutes).
3. **Removed `egui_extras`**, which was never used (cargo reported it as an unused dependency).

New test: `scanner::tests::rescan_tracks_changes_and_keeps_tags_of_moved_files` (unchanged rescan
keeps row ids, move keeps tags, delete, modify, case-only rename). It passes on both the old and
the new scanner.

### How it was measured

- Scanner: `TAGEX_BENCH_DIR=<folder> cargo test --release scan_bench -- --ignored --nocapture`
  (first scan + two rescans into a fresh database, plus walk-only and `load_snapshot` timings).
  Old and new test binaries were copied aside and run alternately.
- App: a PowerShell script started `tagex.exe` minimized with `TAGEX_DATA` set, polled
  `MainWindowHandle` for time-to-window, then read `TotalProcessorTime`, `WorkingSet64` and
  `PeakWorkingSet64` after a settle period and again after an idle period, then killed it.
  The 100k-library runs used a fresh copy of the same indexed database for each run.
- Binary size: `target/release/tagex.exe` byte size.

### Not changed, and why

- **Renderer.** eframe 0.37 defaults to wgpu; most of the ~170 MB working set / ~435 MB private
  bytes of an empty library is the GPU stack. With `WGPU_BACKEND=gl` private bytes dropped to
  ~150–200 MB, but switching to OpenGL (`glow`) or restricting wgpu backends changes which
  machines the app runs on (drivers, RDP/VMs), so it was left as a product decision. Forcing DX12
  only did not give a clear memory win.
- **First-scan speed** (~50 µs per inserted row) is dominated by SQLite upserts into three
  indexes with long `COLLATE NOCASE` paths; it is a one-time cost per library and changing the
  schema/indexes of existing user databases was not worth the risk here.
- **Idle CPU** was already near zero: repaints are only requested while scanning, while a toast
  is shown, or when a background job finishes.
- **Not measured here:** SMB shares (no server available), real thumbnails (the synthetic files
  are not valid images), and time to first painted frame (only time to window creation).
