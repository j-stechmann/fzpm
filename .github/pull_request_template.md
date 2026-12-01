## Summary

<!-- What changed, and why is the change needed? Link the issue if one exists. -->

## Target branch

- [ ] This PR targets `develop` (features, refactors and documentation)
- [ ] This PR targets `master` (only `release/<version>` and `hotfix/<version>` branches)

## Tests

- [ ] New or changed behavior is covered by tests that fail without this change
- [ ] `FZPM_FUZZ_SECONDS=600 tests/suite.sh` passes locally
- [ ] The suite command and relevant log paths are included below

```text
Paste the suite summary here. Logs live under target/suite-logs/.
```

## Review and documentation

- [ ] An independent reviewer is recorded on this PR (a human or an AI agent, not the author)
- [ ] `README.md`, `tests/README.md` or `tests/podman/README.md` is updated for user-visible changes
- [ ] Unrelated changes are not mixed in
- [ ] Sudo, destructive and package-manager paths are safe

## Release impact

- [ ] No release is needed for this change
- [ ] This change needs release notes
- [ ] Versioning is published as a GitHub Release, not as a bare Git tag
