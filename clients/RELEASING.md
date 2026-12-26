# Releasing the client SDKs

> Nothing in this document publishes anything automatically. Release
> workflows refuse to run until the owner tags a release or dispatches
> the workflow manually, and even then the configured GitHub
> Environment can gate on reviewers.

## ⚠️ Name collision to resolve first

There is already an unrelated company at
[`nanovm.dev`](https://nanovm.dev) with the same product category (AI
sandbox). As of 2026-12-25 they hold:

- PyPI: [`nanovm`](https://pypi.org/project/nanovm/) (v1.0.0, author
  `nanovm`, summary "NanoVM SDK that give agents cloud environments").
- npm scope: [`@nanovm`](https://www.npmjs.com/settings/nanovm-dev/packages)
  (publishes `@nanovm/desktop`; maintainers `nanovm-dev`, `vumuhhez`).

Nothing on this branch publishes anything, and the READMEs no longer
print install commands that would fetch the other company's package by
mistake. Pick a route before cutting the first release.

> **This is not a trademark search.** Clearance for the trademark,
> and for any ongoing use of the "NanoVM" brand (domain, marketing,
> product name), is a separate legal question outside the scope of
> this document.

### Option A — stay on the NanoVM brand, pick a new package name

A short package suffix is enough to disambiguate the two projects on
the registries. PyPI has an admin-side PEP-541 similar-names check, so
"`nano-vm` vs `nanovm`" is risky — a suffix is safer.

| Platform | Candidates (checked 2026-12-25, all registry-free) |
| :------- | :------------------------------------------------- |
| PyPI     | `nanovm-sdk`, `nanovm-client`                      |
| npm      | `nanovm-sdk`, `@nano-vm/sdk`, `@nanovmapp/sdk`     |

**Avoid `nano-vm` on PyPI.** The `/simple/` index returns 404, but
PyPI admins routinely reject names that differ from an existing
distribution only by separators (PEP 541), and even if a release
sneaks through it can be claimed back by the pre-existing owner. Go
with `nanovm-sdk` on both platforms instead.

### Option B — rename the project

If NanoVM is going to clash with [nanovm.dev](https://nanovm.dev) in
customer searches, marketing copy, or trademark use, a fresh name is
worth considering. Five candidates below are registry- and
GitHub-free; this is **not a trademark check** — nothing has been
registered, and whichever name wins needs a USPTO / INPI search and
`.com` / `.app` purchase done separately.

| Rank | Name       | Vibe                       | PyPI | npm | npm scope `@name` | GitHub user | Known product in field? |
| :--: | :--------- | :------------------------- | :--: | :-: | :---------------: | :---------: | :---------------------- |
| 1    | `isovm`    | "iso + vm" — isolation VM  | free | free | free             | free        | none found              |
| 2    | `picovault`| tiny secure vault          | free | free | free             | free        | none found              |
| 3    | `briefvm`  | brief, concise             | free | free | free             | free        | none found              |
| 4    | `wispbox`  | small flame, ephemeral     | free | free | free             | free        | none found              |
| 5    | `anvilvm`  | forging / crafting         | free | free | free             | free        | none found              |

Short brand sanity notes:

- **isovm** — closest to "what the product does"; reads as "iso" (ISO
  file / isolation) plus "vm". Easy to remember, hard to misspell. May
  be confused with VMware's older "iso" tooling.
- **picovault** — strongest security connotation; two syllables
  heavier than the others; `picovault.com` resolution not checked.
- **briefvm** — on-brand with "sub-second cold-start"; the word
  "brief" in enterprise context tilts legal/document rather than tech.
- **wispbox** — most abstract; works across both the sandbox API and
  the Java product line because it names nothing specific.
- **anvilvm** — carries the "forge" family metaphor, pairs with "fork"
  nicely; "Anvil" is already a Python web IDE (anvil.works), so
  trademark risk is higher.

Domain availability (`.com`, `.app`, `.dev`, `.io`) was **not** checked
— the sandbox's outbound proxy blocks arbitrary hosts. Spot-check with
`whois` or <https://instantdomainsearch.com/> before committing.

### Rename blast radius

If Option B is chosen, roughly what the rename touches — order from
closest to the SDK out to widest cost:

1. **Client packages** (owned by this branch):
   - `clients/python/pyproject.toml` → `project.name`
   - `clients/python/src/nanovm/` → rename the module directory
   - `clients/python/src/nanovm/__init__.py` → `__version__` only
   - `clients/python/README.md` → title + install
   - `clients/typescript/package.json` → `name`
   - `clients/typescript/README.md` → title + install
   - `clients/RELEASING.md` → this file
2. **Rust workspace + binaries**: the crate workspace is named
   `rust-nano-vm` internally, the CLI is `nanovm`
   (`crates/cli/`), bench bins are `nanovm-boot-bench` /
   `nanovm-fork-bench` / `nanovm-parallel-fork-bench` /
   `nanovm-jvm-bench` / `nanovm-java-demo`, and the control-plane
   image is `nanovm-control-plane`. Rename is `cargo rename` plus
   grep across workflows.
3. **Env vars**: `NANOVM_SERVER` (the CLI contract), `NANOVM_SIGNUP_TOKEN`,
   `NANOVM_SECCOMP`, `NANOVM_DEFAULT_*`, `NANOVM_CORS_ALLOW_CREDENTIALS`,
   `NANOVM_TEMPLATES_PATH`, `NANOVM_SANDBOX_SNAPSHOT_ID`,
   `NANOVM_TEMPLATE_IMAGE_VERIFY`. These are a public contract —
   renaming means a deprecation window where both old and new names
   are accepted.
4. **Container images**: `ghcr.io/ip888/nanovm-{control-plane,kvm,operator}`
   are already published with cosign signatures + SBOMs at `v0.0.3`
   and `v0.0.4-rc1`; renaming starts a new image series and the old
   ones stay for existing deployments.
5. **Public URLs**: `nanovm.app` (production landing, Fly `nanovm-web`
   app) and `nanovm-web.fly.dev` (301-redirects to `nanovm.app`). A
   full rebrand means a new domain, Cloudflare DNS, Fly cert
   provisioning (DNS-only grey cloud per `CLAUDE.md`), and
   `https://docs.<new-name>` instead of `docs.nanovm.app`.
6. **Repository**: the GitHub repo is `ip888/rust-nano-vm` and the
   OIDC cert SAN URI is canonical-lowercase `ip888/rust-nano-vm`, so a
   repo rename cascades into cosign `--certificate-identity-regexp`.

Rough cost estimate for a one-day rename right now vs. after the
first paid customer lands: the current tree is small enough that a
`sed` sweep + two days of CI watching covers 1–3. 4 is a stage. 5 is
an owner call. Doing 1–3 now is cheap; waiting until after launch
makes 3 and 4 harder because customers already depend on the names.

### Once a name is chosen

Update the one authoritative place per language:

- `clients/python/pyproject.toml` → `project.name`
- `clients/typescript/package.json` → `name`

And, if the whole brand is moving, run the Option-B blast-radius list
above as separate PRs.

The Python module path on disk (`src/nanovm/`) is a different question
from the PyPI distribution name — the distribution name is what shows
up in `pip install`. You can keep the import name as `nanovm` even if
the PyPI name becomes `nanovm-sdk`, and `import nanovm` will still
work. A full rebrand should rename both.

## Trusted publishing — one-time setup

Both workflows use the account's **Trusted Publisher** flow. There is
**no long-lived API token** in this repository. Publishing fails loudly
until the account-side bindings exist. Each binding ties one package
name to one GitHub repository + one workflow file + one GitHub
environment, and can be revoked from the same panel at any time.

### PyPI (one-time, then one more for each extra package)

1. Sign in at <https://pypi.org/> (create the account if needed; keep
   the recovery codes).
2. Enable 2FA. Trusted publishing requires it.
3. Go to **Your account → Publishing → Add a new pending publisher**.
4. Fill in:
   - Publisher: GitHub
   - Owner: `ip888`
   - Repository name: `rust-nano-vm`
   - Workflow name: `sdk-python-release.yml`
   - Environment name: `pypi`
5. Set the project name to the one picked above (e.g. `nano-vm`).

### npm (one-time)

1. Sign in at <https://www.npmjs.com/> and enable 2FA.
2. If using a scope, create it at **Add Organization / Account → New
   organization** (free for public packages).
3. npm's Trusted Publisher settings live **on the package**, not on
   the account. Create the package first:
   - **Option A:** `npm publish` once from a local machine (any
     version is fine; the workflow will take over from the next tag).
   - **Option B:** `npm init` + `npm publish` with an empty
     placeholder so the name is reserved.
4. Open the package page → **Settings → Publishing access → Add
   trusted publisher** and fill in:
   - Provider: GitHub Actions
   - Owner: `ip888`
   - Repository: `rust-nano-vm`
   - Workflow filename: `sdk-typescript-release.yml`
   - Environment: `npm`
5. Flip **Publishing access** to _Require two-factor authentication
   or publish from an automation token_ and remove any legacy
   automation token.

### GitHub repository (one-time)

1. On GitHub, open **Settings → Environments** and create:
   - `pypi`
   - `npm`
2. Add **required reviewers** to each environment (the owner is
   enough). **Do this before the first release** — without reviewers,
   a push with release-tag permissions can publish without owner
   sign-off.
3. Add repository-level variables so the release workflow's
   `environment.url` renders correctly:
   - `PYPI_PROJECT_NAME` — the chosen PyPI distribution name.
   - `NPM_PACKAGE_NAME` — the chosen npm package name.

## Cutting a release

For either SDK the shape is the same:

1. Bump `version` in `pyproject.toml` or `package.json`.
2. Open a PR with the bump, let CI pass, merge to `main`.
3. Tag the merge:
   - Python: `git tag sdk-python-vX.Y.Z && git push origin sdk-python-vX.Y.Z`
   - TypeScript: `git tag sdk-typescript-vX.Y.Z && git push origin sdk-typescript-vX.Y.Z`
4. GitHub Actions runs the release workflow. If the environment has
   required reviewers the owner has to approve inside the Actions
   page.
5. Confirm the new version at
   `https://pypi.org/project/<name>/` or
   `https://www.npmjs.com/package/<name>`.

Tag format is enforced by the workflow (`sdk-<lang>-vX.Y.Z` where
`X.Y.Z` matches the package manifest version). A mismatch aborts
before publish.

## Rolling back

Published packages cannot be removed (PyPI deletes are refused, npm
unpublish only works within 72 h of publish). Publish a `-post1` or
patch release that re-exports the previous working API instead.
