## Summary

<!-- What changed, and why is the change needed? Link the issue if one exists. -->

## Target branch

- [ ] This PR targets `develop` (features, refactors, documentation and release/hotfix back-merges)
- [ ] This PR targets `master` (only `release/<version>` and `hotfix/<version>` branches)

## Tests

- [ ] New or changed behavior is covered by tests that fail without this change
- [ ] `FZPM_FUZZ_SECONDS=600 tests/suite.sh` passes locally
- [ ] The suite command and relevant log paths are included below

```text
Paste the suite summary here. Logs live under target/suite-logs/.
```

## Review and documentation

Reviewer and link to the review:

<!-- For example: @reviewer — https://github.com/j-stechmann/fzpm/pull/1#pullrequestreview-123 -->

- [ ] An independent reviewer is recorded above (a human or an AI agent, not the author)
- [ ] The relevant documentation is updated (`README.md`, `tests/README.md`, `tests/podman/README.md`)
- [ ] Names, messages and user-facing behavior are clear and consistent
- [ ] Unrelated changes are not mixed in
- [ ] Sudo, destructive and package-manager paths are safe

## Release impact

- [ ] No release is needed for this change
- [ ] Release notes are needed and have been drafted

> A version is published only as a GitHub Release with an annotated `v<version>`
> tag. A bare Git tag is not a release.
