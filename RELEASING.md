# Releasing krishiv-client

`krishiv-client` reaches crates.io through the `release` workflow (`.github/workflows/release.yml`). The
workflow uses crates.io Trusted Publishing: each run exchanges its GitHub OIDC token for a crates.io token that
lasts a few minutes. No long-lived registry token is stored anywhere.

## One-time setup (owner)

crates.io does not allow Trusted Publishing for a crate's first release, so 0.1.0 was uploaded by hand. It is on
https://crates.io/crates/krishiv-client/0.1.0, and the workflow uploads every later version once steps 1 to 3 below
are done.

1. **Create the GitHub environment `release`.** In KrishivAI/krishiv-cli, go to Settings → Environments → New
   environment and name it `release`.
   - Required reviewers: add yourself, so that every run waits for your approval.
   - Deployment branches and tags: choose "Selected branches and tags" and add the tag rule `v*.*.*`.
2. **Link the trusted publisher on crates.io.** On https://crates.io/crates/krishiv-client/settings, open
   Trusted Publishing → Add → GitHub and fill in:
   - Repository owner: `KrishivAI`
   - Repository name: `krishiv-cli`
   - Workflow filename: `release.yml`
   - Environment: `release`
3. **Remove the hand-upload token.** Revoke the crates.io API token used for 0.1.0 if it was made only for that
   upload (https://crates.io/settings/tokens). After that, no token for this crate exists outside the
   workflow's short-lived ones.

## Each release (owner)

1. Merge a pull request that sets the new version in the root `Cargo.toml` (`[workspace.package] version`) and
   updates `Cargo.lock`. The workspace crates share that version. A change that breaks `krishiv-client`'s public API
   needs a new minor version while the major version is 0. The engine's `Cargo.toml` has a caret requirement on
   `krishiv-client`, so a new minor version reaches the `krishiv` binary only when that requirement moves.
2. Tag that pull request's merge commit and push the tag. Use its commit ID, not `origin/main`, which may already
   hold later changes:

   ```sh
   git fetch origin
   git tag -s vX.Y.Z <merge-commit-id> -m "krishiv-client X.Y.Z"
   git push origin vX.Y.Z
   ```

3. The `release` workflow starts and waits for your approval in the `release` environment. Approve it.
4. The workflow then runs these steps, and stops at the first that fails:
   1. It checks that the tag's version equals krishiv-client's version, and that the tagged commit is on the
      default branch.
   2. `cargo test --workspace --locked`
   3. `cargo publish --dry-run -p krishiv-client --locked`
   4. It gets a short-lived crates.io token through Trusted Publishing.
   5. `cargo publish -p krishiv-client --locked` with that token.
5. Check the new version on crates.io. Then write the GitHub release for the tag.

**If a run fails before the upload,** nothing is on crates.io. Fix the problem in a pull request, delete the tag
(`git push origin :refs/tags/vX.Y.Z`), and tag the fixed commit.

**After a version is uploaded,** it cannot be replaced. A broken version is yanked (`cargo yank --version X.Y.Z
krishiv-client`) and fixed in the next version.

## krishiv-project

`krishiv-project` is not released yet: its `Cargo.toml` has `publish = false` until the project commands work
against a running platform. The `release` workflow uploads `krishiv-client` only. Before the first release of
`krishiv-project`:

1. Remove `publish = false`. The crate already has its `README.md` and `LICENSE`.
2. Release `krishiv-client` first: `krishiv-project` depends on it.
3. Upload its first version by hand, then add it as a trusted publisher and as a step of the workflow.
