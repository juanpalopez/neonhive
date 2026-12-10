# Releasing neonhive

For maintainers. A release is a pull request that prepares the version, followed by a
tag. Pushing the tag starts the `Release` workflow (`.github/workflows/release.yml`),
which tests the tagged commit, builds prebuilt binaries, creates the GitHub Release from
`CHANGELOG.md` as a draft with the binaries attached, publishes to crates.io, and then
makes the release public. Nothing is pushed to `main` by automation. The Homebrew formula lives in a separate tap repository and is updated by
hand after the release (see [Homebrew tap](#homebrew-tap)).

## Steps

Replace `x.y.z` with the new version (Semantic Versioning).

1. Create the branch from an up-to-date `main`:

   ```sh
   git checkout main && git pull
   git checkout -b chore/release-x.y.z
   ```

2. Bump `version` in the `[package]` table of `Cargo.toml`, then refresh the lock file
   so it records the new version:

   ```sh
   cargo check
   git diff Cargo.lock    # only the neonhive version line changes
   ```

3. In `CHANGELOG.md`, move everything under `## [Unreleased]` below a new heading
   `## [x.y.z] - YYYY-MM-DD` (today's date), leaving `## [Unreleased]` empty. Update the
   link definitions at the bottom:

   ```
   [Unreleased]: https://github.com/juanpalopez/neonhive/compare/vx.y.z...HEAD
   [x.y.z]: https://github.com/juanpalopez/neonhive/releases/tag/vx.y.z
   ```

4. Check locally:

   ```sh
   scripts/check-release-version.sh vx.y.z
   scripts/changelog-section.sh x.y.z      # prints the notes the release will carry
   cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
   ```

5. Commit and open a pull request titled `chore: release x.y.z`. Merge it (squash) once
   the required checks pass.

6. Tag the merge commit on `main` and push the tag:

   ```sh
   git checkout main && git pull
   git tag -a vx.y.z -m "vx.y.z"
   git push origin vx.y.z
   ```

   A tag with a suffix, such as `v1.0.0-rc.1`, is published as a GitHub pre-release. The
   `Cargo.toml` version and the changelog heading must use the same suffix.

7. When the workflow has finished, check that the release is published (not a draft)
   and has five archives and `SHA256SUMS`. Open the `build (x86_64-apple-darwin)` job and
   look for the warning "Rosetta is not available on this runner": if it is there, the
   Intel macOS binary shipped without being run, so try it on an Intel Mac or under
   Rosetta before you announce the release. Then update the Homebrew formula (see
   [Homebrew tap](#homebrew-tap)). Skip the formula for a pre-release.

## What the workflow does

1. `verify tag`: the tagged commit is on `main` (an ancestor of, or equal to,
   `origin/main`; a tag on any other branch never publishes), the tag is `vX.Y.Z`,
   `Cargo.toml` has the same version, and `CHANGELOG.md` has a `## [X.Y.Z] - YYYY-MM-DD`
   heading. Otherwise the run fails with an error saying which one is off.
2. `ci`: the same fmt, clippy and test jobs as pull requests, on the tagged commit.
3. `build (<target>)`: one job per target builds `cargo build --release --locked`, runs
   the binary (`--version` must print the tagged version, and `--demo --snapshot` must
   draw a frame) and packs it with `scripts/package-release.sh`. These jobs have no
   write permission; they pass the archive on as a workflow artifact.

   | Target | Runner | Archive |
   | --- | --- | --- |
   | `aarch64-apple-darwin` | `macos-latest` | `neonhive-aarch64-apple-darwin.tar.gz` |
   | `x86_64-apple-darwin` | `macos-latest` (cross-compiled) | `neonhive-x86_64-apple-darwin.tar.gz` |
   | `x86_64-unknown-linux-musl` | `ubuntu-latest` | `neonhive-x86_64-unknown-linux-musl.tar.gz` |
   | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | `neonhive-aarch64-unknown-linux-musl.tar.gz` |
   | `x86_64-pc-windows-msvc` | `windows-latest` | `neonhive-x86_64-pc-windows-msvc.zip` |

   Each archive holds one directory, `neonhive-<target>/`, with the binary, `README.md`,
   `LICENSE` and `CHANGELOG.md`. The names carry no version, so
   `releases/latest/download/<archive>` always points at the newest release. The Linux
   binaries are static (musl). The Intel macOS binary is run under Rosetta; if the runner
   has no Rosetta the job raises a warning naming the target and ships the binary
   without running it (see step 7 of [Steps](#steps)).
4. `draft github release`: creates the GitHub Release for the tag as a draft, with that
   version's changelog section as the notes, marked as a pre-release if the tag has a
   suffix. A draft is not public and is never `releases/latest`. If the release already
   exists, its notes are updated and its draft state is left alone.
5. `upload binaries`: fails unless all five archives are there, writes `SHA256SUMS` over
   them, and attaches the archives and then `SHA256SUMS` to the draft. If the release
   already has `SHA256SUMS`, an earlier run uploaded the binaries: the job keeps them,
   says so in a notice, and uploads nothing. Builds are not byte-for-byte reproducible,
   so replacing them would change the checksums a Homebrew formula pins.
6. `publish to crates.io`: runs `cargo publish` if the `CARGO_REGISTRY_TOKEN` secret is set;
   otherwise it skips with a notice and the run still succeeds. A version that is already
   on crates.io is not an error.
7. `publish github release`: makes the draft public (`gh release edit --draft=false`).
   Only now do the release and `releases/latest/download/<archive>` resolve for users.

Each step starts only when the one before it succeeded, so nothing is created from a
commit that does not build for every target, the crate is published only once the
release holds its binaries, and the release is never public without them. Runs for the
same tag are queued, never run at the same time. The binaries are not signed or
notarized.

To try the packaging without a release:

```sh
cargo build --release --locked --target aarch64-apple-darwin   # your host target
scripts/package-release.sh aarch64-apple-darwin dist
```

## Homebrew tap

Users install with `brew install juanpalopez/tap/neonhive`. Homebrew reads that as the
formula `neonhive` in the GitHub repository `juanpalopez/homebrew-tap`. The formula
downloads the release archives, so it needs no Rust toolchain and builds nothing.
`scripts/homebrew-formula.sh` writes it from a release's `SHA256SUMS`.

Once, before the first release with binaries:

1. Create a public GitHub repository named `homebrew-tap` under `juanpalopez`. The
   `homebrew-` prefix is required. Give it a `Formula/` directory and a short README.

After each release (not a pre-release), when the `Release` workflow is green:

1. In a checkout of neonhive, write the formula into a checkout of the tap:

   ```sh
   gh release download vx.y.z --repo juanpalopez/neonhive --pattern SHA256SUMS --dir /tmp/neonhive-vx.y.z
   scripts/homebrew-formula.sh vx.y.z /tmp/neonhive-vx.y.z/SHA256SUMS > ../homebrew-tap/Formula/neonhive.rb
   ```

   Archive names carry no version, so the script cannot tell which release a
   `SHA256SUMS` file came from. Download it fresh for the tag you pass.

2. Commit `Formula/neonhive.rb` in the tap checkout (`neonhive x.y.z`), then test it
   before pushing. `brew` installs a formula only from a tap, and a tap is a git clone,
   so tap the local checkout (replace the path):

   ```sh
   brew tap juanpalopez/tap /path/to/homebrew-tap
   brew install juanpalopez/tap/neonhive    # brew upgrade neonhive if it is installed
   brew test juanpalopez/tap/neonhive
   brew audit --strict juanpalopez/tap/neonhive
   neonhive --version
   brew untap juanpalopez/tap               # after brew uninstall neonhive, if you want the tap gone
   ```

3. Push the tap. Users get the new version with `brew upgrade`.

The formula can move to homebrew-core once the project meets its notability rules.
homebrew-core builds from source, so that would be a new formula, not this one.

## crates.io token

1. On crates.io, open Account Settings, API Tokens, and create a token. Scope it to the
   `publish-update` (and `publish-new`, for a first publish) endpoint and to the `neonhive`
   crate if it already exists.
2. In the GitHub repository, Settings, Secrets and variables, Actions, add a repository
   secret named `CARGO_REGISTRY_TOKEN` with that value.

crates.io also supports trusted publishing, which exchanges a GitHub OIDC identity for a
short-lived token and removes the long-lived secret. It is not set up here; see the
crates.io documentation if you want to switch.

## If a release fails

- `verify tag` fails with "is not on main": the tag points at a commit that is not in
  `main`, for example a branch commit. Nothing was published. Delete the tag
  (`git tag -d vx.y.z && git push origin :refs/tags/vx.y.z`), merge the release pull
  request, then tag the merge commit on an up-to-date `main` as in step 6. The same
  check fails if `origin main` could not be fetched; re-run the workflow in that case.
- `verify tag` fails on the version or changelog: the tag points at a commit where `Cargo.toml` or `CHANGELOG.md`
  is wrong. Nothing was published. Fix it through a new pull request, then move the tag:
  `git tag -d vx.y.z && git push origin :refs/tags/vx.y.z`, tag the new merge commit
  and push again. Only do this while no GitHub Release or crates.io version exists for it.
- `ci` fails: same as above (fix by pull request, re-tag), since the tagged commit is
  not releasable.
- Use "Re-run failed jobs", never "Re-run all jobs", unless a step below says otherwise.
  Re-running everything rebuilds the binaries. The upload step then keeps the archives
  already on the release, so nothing breaks, but the run takes as long as a release.
- A `build` job fails: nothing was published and no release exists, because the release
  waits for all five builds. For a transient failure (a runner problem) use "Re-run
  failed jobs". If the tagged commit does not build or run for a target, treat it like a
  `ci` failure: fix by pull request and re-tag.
- `draft github release` or `upload binaries` fails: the release is a draft, nothing is
  public and the crate is not published. For a transient failure use "Re-run failed
  jobs"; while `SHA256SUMS` is missing, the upload replaces a partial upload. If the
  release must be abandoned, delete the draft (`gh release delete vx.y.z`) before moving
  the tag.
- `publish to crates.io` fails: the draft release holds its binaries but is not public.
  Fix the cause (a token, a crates.io outage), then re-run only that job: "Re-run failed
  jobs" does exactly that, plus `publish github release` after it. Do not re-run the whole
  workflow. A packaging error that needs a code change means a new version: delete the
  draft release and the tag, fix by pull request, and tag again.
- `publish github release` fails: everything is uploaded and the crate is out. Use
  "Re-run failed jobs", or publish the draft by hand: `gh release edit vx.y.z --draft=false`.
  Do not update the Homebrew formula until the release is public.
- A version was published to crates.io with a mistake: it cannot be overwritten. Run
  `cargo yank --version x.y.z`, fix forward, and release `x.y.(z+1)`.
- The token was missing and the publish was skipped: the release is already public.
  Add the secret, then open the run, open the `publish to crates.io` job and re-run that
  job alone (its re-run icon); `publish github release` re-runs after it and changes
  nothing. Do not re-run the whole workflow.
