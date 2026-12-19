# Releasing krishiv-client

`krishiv-client` reaches crates.io through the `release` workflow (`.github/workflows/release.yml`). The
workflow uses crates.io Trusted Publishing: each run exchanges its GitHub OIDC token for a crates.io token that
lasts a few minutes. No long-lived registry token is stored anywhere.

## One-time setup (owner)

crates.io does not allow Trusted Publishing for a crate's first release. So 0.1.0 is uploaded once by hand, and
the workflow takes over from 0.1.1 on.

1. **Upload 0.1.0 by hand**, from the merged commit of the default branch, with your own crates.io token:

   ```sh
   git switch --detach origin/main   # the merged commit to release as 0.1.0
   cargo publish --dry-run -p krishiv-client --locked
   cargo publish -p krishiv-client --locked
   ```

   Then check https://crates.io/crates/krishiv-client/0.1.0.
2. **Create the GitHub environment `release`.** In KrishivAI/krishiv-cli, go to Settings → Environments → New
   environment and name it `release`.
   - Required reviewers: add yourself, so that every run waits for your approval.
   - Deployment branches and tags: choose "Selected branches and tags" and add the tag rule `v*.*.*`.
3. **Link the trusted publisher on crates.io.** On https://crates.io/crates/krishiv-client/settings, open
   Trusted Publishing → Add → GitHub and fill in:
   - Repository owner: `KrishivAI`
   - Repository name: `krishiv-cli`
   - Workflow filename: `release.yml`
   - Environment: `release`
4. **Remove the hand-upload token.** Revoke the crates.io API token used in step 1 if it was made only for that
   upload (https://crates.io/settings/tokens). After that, no token for this crate exists outside the
   workflow's short-lived ones.

## Each release (owner)

1. Merge a pull request that sets the new version in the root `Cargo.toml` (`[workspace.package] version`) and
   updates `Cargo.lock`. The workspace crates share that version.
2. Tag the merged commit on the default branch and push the tag:

   ```sh
   git fetch origin
   git tag -s vX.Y.Z origin/main -m "krishiv-client X.Y.Z"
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

1. Remove `publish = false`, and give the crate a `README.md` and a `LICENSE`.
2. Release `krishiv-client` first: `krishiv-project` depends on it.
3. Upload its first version by hand, then add it as a trusted publisher and as a step of the workflow.
