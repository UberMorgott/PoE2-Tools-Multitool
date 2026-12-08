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
