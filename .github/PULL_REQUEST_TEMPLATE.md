## Summary

<!-- What problem does this PR solve, and why? Keep one problem per PR. -->

- Closes #

## Evidence & Verification

<!-- Concrete evidence, not just "tests pass" — see .github/CONTRIBUTING.md:
- Bug fixes: name the regression test that fails before and passes after.
- UI / motion changes: attach before/after `velvet-sim` captures or screenshots.
- Hardware / codec / audio fixes: name the device, OS, stream format, and logs.
- Performance: include before/after numbers and how you measured them. -->

- [ ] Ran the checks for every layer touched (e.g., `./scripts/verify.sh --tier1` or targeted stack tests)
- [ ] Passed `bash scripts/check-hygiene.sh` and `python3 scripts/check-contracts.py`

## Checklist

- [ ] Scope is focused (no drive-by refactors or unrelated churn; large features/UI/protocol changes were discussed first in [GitHub Discussions](https://github.com/getvelvet/velvet/discussions))
- [ ] License boundary respected (`AGPL-3.0-only` core; `MIT` only for `crates/velvet-proto` and `wit/` — no AGPL code pulled into MIT layers)
- [ ] Zero-GMS preserved (if touching `client-tv/android`, no Google Play Services or Firebase dependencies)
- [ ] Ready for the one-time [Contributor License Agreement](https://github.com/getvelvet/velvet/blob/master/docs/legal/CLA.md) check (external PRs)
