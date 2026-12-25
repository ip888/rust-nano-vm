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

So the names in the current source (`nanovm` on PyPI, `@nanovm/sdk` on
npm) cannot be used. Pick an available pair **before** the first
release:

| Platform | Available (checked 2026-12-25) | Status |
| :------- | :----------------------------- | :----- |
| PyPI     | `nano-vm`, `nanovm-sdk`, `nanovm-client` | all 404 — free |
| npm      | `nanovm-sdk`, `@nano-vm/sdk`, `@nanovmapp/sdk` | all 404 — free |

If the brand collision needs legal resolution beyond package names
(domain, logo, marketing), that is out of scope for this doc.

Once a name is chosen, update:

- `clients/python/pyproject.toml` → `project.name`
- `clients/python/src/nanovm/__init__.py` → module docstring and
  `__version__` reference text
- `clients/python/README.md` → install command
- `clients/typescript/package.json` → `name`
- `clients/typescript/README.md` → install command

The Python module path on disk (`src/nanovm/`) can stay — it is the
distribution name that collides, not the import name.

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
