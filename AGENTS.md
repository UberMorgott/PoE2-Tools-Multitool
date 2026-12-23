<!-- quality-gate -->
## Completion gate (mandatory)

After changing files, run `qgate` from the repository root (fast checks). Use `qgate -All -Push`
(what `pre-push` runs) or `qgate -All -Full` (release/CI) to run the full static-analysis suite --
including injected Roslyn/Unity/allocation analyzers and Harmony checks for C#, strict Clippy/doc/deny/shear
for Rust, and deep Go/web checks -- and act on `[WARN]` findings, not only `[FAIL]`.
Commits are gated by the pre-commit hook; uncommitted work is not, so run `qgate`
before handing it off.

Exit code 0 means done. Anything else means NOT done: the output names the exact
failures -- fix them and run it again. Do not report completion while the gate is
failing, and never edit or disable the gate to make it pass. Include the command
you ran and its pass/fail result in your final response.

If `qgate` is unavailable, report that as a blocker, do not skip it. It installs with
`irm https://raw.githubusercontent.com/UberMorgott/quality-gate/main/bootstrap.ps1 | iex`

If the gate itself is wrong -- it crashes, blames code that is provably correct,
misses a whole stack, or cannot be satisfied at all -- do not work around it and do
not disable it. Open an issue against the gate and say so in your final response:

```powershell
qgate where   # install path + commit, paste this into the issue
gh issue create --repo UberMorgott/quality-gate --title "<what broke>" --body "<qgate output, the command you ran, the file it blamed, `qgate where` output>"
```
<!-- /quality-gate -->
# Path of Exile 2 Crafting Optimizer (`poe2-craft`) — Repository Rules

These rules apply to every session and subagent working in `E:\DEV\poe`.

## 1. Mandatory Codex Peer Discussion & Adversarial Review

- **Design & algorithms first:** Before implementing non-trivial architecture, math/solver changes, data schema formats, or performance refactors, **always discuss options and edge cases with Codex** (`codex-peer` / `agentlink` MCP `discuss` with `with: "codex"`, `folder: "E:\\DEV\\poe"`). Actively challenge assumptions to find the strongest, cleanest solution.
- **Adversarial review before commit:** Before every non-trivial commit or milestone completion, have Codex review the actual `git diff` / changed files specifically hunting for math bugs, hidden heap allocations, portability leaks, Windows edge cases, and subtle regressions. Fix every valid finding before committing.

## 2. Mandatory Full Quality Gate (`qgate -All -Full`)

- Run **`qgate -All -Full`** before **every commit and every push**. Never bypass, weaken, or skip the gate.
- All warnings, clippy lints, formatting (`cargo fmt`), unused dependency checks (`cargo-shear`), license/advisory checks (`cargo-deny`), typos, and secret scans must pass cleanly.

## 3. Zero Hot-Path Allocations, Zero GC & Maximum Rust Performance

- **Hot solver paths (`poe2-solver`):** **ZERO heap allocations** inside Bellman value iteration, LAO*/LRTDP/TVI sweeps, Desecration expectation, linear visit-count solver, CHVI/budget sweeps, and Monte Carlo rollouts.
  - Pre-allocate all graphs, CSR transition arenas (`state -> action -> outcome`), SoA value/policy arrays, and per-worker `rayon` scratch buffers once during setup.
  - Use compact `Copy` bit-packed state keys (`u128`: 6×20-bit sorted affix IDs + 8-bit item flags), dense `u32` state indices, interned `u16`/`u32` IDs instead of `String`s, and stack-allocated fixed arrays on hot paths.
  - Every hot-path kernel must be covered by a dedicated **counting-allocator zero-allocation integration test** (wrapping `std::alloc::System` with a thread-local flag enabled inside pre-warmed worker threads).
- **Minimal memory footprint (RSS):** Prefer flat contiguous `Vec` / boxed slices and compact integer widths (`u16`/`u32`) over pointer-heavy trees, `HashMap<String, _>`, or `Box<dyn ...>` in catalog and graph storage. Stream/chunk large game bundles (e.g. `Bundles2/_.index.bin`) instead of holding redundant copies in memory.
- **No external runtime / GC:** Pure Rust backend + embedded static Vue 3 SPA (`rust-embed`). No Python, Node runtime, or external DLLs required at runtime.

## 4. 100% Portability & Local Security Contract

- **Portable directory layout:** All runtime files (`data/poe2-craft.db`, `data/config.toml`, `data/cache/`, `data/snapshots/`) MUST resolve relative to `std::env::current_exe()`'s parent directory (with an explicit override flag/env only for tests).
- **Never write to** `%APPDATA%`, `%LOCALAPPDATA%`, `Documents`, or the Windows Registry. Bundled SQLite (`rusqlite` `bundled`) only.
- **Dynamic port & local API hardening:** Bind `127.0.0.1:0` (OS-assigned ephemeral port). Never rely on browser `localStorage` for durable state (origin port changes per launch). Protect local HTTP/WS API with `Host`/`Origin` validation + per-launch random session token.
- **ToS safety (hard line):** Never read game memory, inject input, extract/use `POESESSID`, or call `/api/trade/whisper` programmatically. Only passive `WM_CLIPBOARDUPDATE` (`Ctrl+C`), user-triggered passive window screenshot (`RegisterHotKey`), public economy APIs (`poe.ninja` / `poe2scout`), and rate-limited read-only anonymous Trade2 preview + browser link opening (`pathofexile.com/trade2/search/poe2/{league}/{search_id}`).

## 5. Architecture & Crate Boundaries

- `crates/poe2-core`: Domain types (canonical `ItemKey(u128)`, affixes, tiers, goals with `K-of-N` & exact roll bounds, `Ctrl+C` item parser). Zero I/O.
- `crates/poe2-solver`: Pure zero-alloc SSP / LAO* / TVI / `O(M²)` Desecration / Budget-Risk / Pareto / transposed `(I - P_π^T)v = e_0` currency breakdown / `rayon` Monte Carlo engine. Zero I/O.
- `crates/poe2-data`: Chunked Steam `Bundles2` (`oozextract`) + `.datc64` parser (`dat-schema`), versioned SQLite catalog snapshots, community weights overlay, fallback snapshot.
- `crates/poe2-market`: `poe.ninja` / `poe2scout` economy sync + strict rate-limited anonymous Trade2 read-only client + browser URL builder.
- `crates/poe2-vision`: Passive WGC window capture + icon template matching from game dump + stack-digit OCR.
- `crates/poe2-app`: Portable single binary (`axum` on `127.0.0.1:0`, `rust-embed` Vue 3 SPA, `tray-icon`, `WM_CLIPBOARDUPDATE`, `RegisterHotKey`).
- `web/`: Vue 3 + TypeScript + Vite SPA (RU UI + EN/RU mod names).

## 6. No GitHub Actions CI — Local Checks & Local Releases Only

- **Do NOT use GitHub Actions CI** (no `.github/workflows/*.yml`). All verification (`qgate -All -Full`) runs strictly on the local machine.
- **Production builds are ALWAYS stripped + UPX (mandatory):** Every production/release `Hinekora.exe` (both GitHub releases and local production installs) MUST be built with stripped static-CRT (`-C target-feature=+crt-static -C link-arg=/DEBUG:NONE -C link-arg=/NOCOFFGRPINFO`), verified clean with `dumpbin`, and compressed with `upx --best --lzma` (+ `upx -t`). Never ship or install an unstripped or non-UPX production binary.
- **Local release procedure** (staged in `D:\TMP\temp\hinekora-release\`, deleted after upload):
  1. Build embedded SPA (`npm --prefix web run type-check && npm --prefix web run build`) and pass `qgate -All -Full` locally.
  2. Build portable stripped static-CRT binary:
     `RUSTFLAGS='-C target-feature=+crt-static -C link-arg=/DEBUG:NONE -C link-arg=/NOCOFFGRPINFO' cargo build --release --locked --target x86_64-pc-windows-msvc -p poe2-app`
  3. Verify zero dynamic MSVC/UCRT imports and zero PDB/CodeView info via `dumpbin /imports` and `dumpbin /headers`.
  4. Copy to `Hinekora.exe`, compress with local `upx --best --lzma` (`upx 5.3.1`) + `upx -t`, and smoke-test `--no-tray --no-browser --no-auto-dump --no-auto-sync --print-url` against `/api/status` and `/api/updates/status` (passing the session token).
  5. Write post-UPX UTF-8 (no BOM) `SHA256SUMS.txt` (`<lowercase-sha256>  Hinekora.exe`), push tag `vX.Y.Z`, publish directly via `gh release create vX.Y.Z Hinekora.exe SHA256SUMS.txt`, and clean up `D:\TMP\temp\hinekora-release\`.
