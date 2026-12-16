## Summary

<!-- What changed, and why is the change needed? Link the issue if one exists. -->

## Target branch

- [ ] This PR targets `develop` (features, refactors, documentation and release/hotfix back-merges)
- [ ] This PR targets `master` (only `release/<version>` and `hotfix/<version>` branches)

## Tests

- [ ] New or changed behavior is covered by tests that fail without this change
- [ ] `FZPM_FUZZ_SECONDS=600 tests/suite.sh` passes locally
- [ ] The packaging workflow passes when packaging, assets or source files change
- [ ] The suite command and relevant log paths are included below

```text
Paste the suite summary here. Logs live under target/suite-logs/.
```

## Review and documentation

Reviewer and link to the review:

> Replace this line with `@reviewer — <review link>`

- [ ] An independent reviewer is recorded above (a human or an AI agent, not the author)
- [ ] The relevant sections of `README.md`, `tests/README.md`, `tests/podman/README.md`, `tests/visual/README.md` and `packaging/README.md` are updated when commands, prerequisites or behavior change
- [ ] New backends and new packaging are added together (or the limitation is documented, as for the flatpak backend and the crate package)
- [ ] Names, messages and user-facing behavior are clear and consistent
- [ ] Unrelated changes are not mixed in
- [ ] Sudo, destructive and package-manager paths are safe

## Release impact

- [ ] No release is needed for this change
- [ ] `CHANGELOG.md` is updated under `Unreleased` when the change is notable,
      and release notes are drafted when a release is needed

> A version is published only as a GitHub Release with an annotated `v<version>`
> tag. A bare Git tag is not a release.
