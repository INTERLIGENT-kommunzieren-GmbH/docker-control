# Changelog

All notable changes since 2.3.0 are documented here.

## 2.10.0 — 2026-12-17
- New `mcp` command: a Model Context Protocol server, so Claude Code can run docker-control itself. It has 27 tools covering the project and ingress lifecycle, running commands in the containers (`exec`), container logs, `doctor`, `update`, `cleanup-backups`, modules, `release`, `merge`, `deploy` and custom control scripts. Each call runs non-interactively, and a question a parameter doesn't answer fails with the list of choices. See the user manual's new "Claude Code integration (MCP)" section.
- New `install-mcp` command registers that server with Claude Code (`claude mcp add`). It uses user scope by default; `--scope project` writes a shareable `.mcp.json`.
- `release` takes `--bump major|minor|patch` and `--branch X.Y.x` to skip its questions. With `--bump`, an omitted module means the main project. `--branch` goes only with a patch release, and `--bump patch` fails when there is no release branch to patch instead of creating 1.0.x.
- `merge` takes `--branch`, `--commits` (for `--down`), `--yes` and `--no-push` to run without questions. With `--yes`, a choice the flags leave open is an error listing the options, and a cherry-pick conflict aborts the merge. A cherry-pick conflict also aborts when stdin is not a terminal, where there was no one to ask.

- A failed `merge` (a cherry-pick conflict, for instance) no longer leaves its local merge branch behind, which made the next attempt stop with "Merge branch … already exists". The commits are now chosen before the branch and worktrees are created, so cancelling there leaves nothing behind either.
- The extra arguments of `build`, `module link` and `module create` may start with `-`: `dc2 build --no-cache php` and `dc2 module link a/b -W` pass the flags on instead of rejecting them.
- A custom script whose arguments include a built-in's name, such as `mcp` or `upgrade`, gets SSH agent forwarding again. Only the subcommand itself decides whether the agent is needed.

## 2.9.1 — 2026-12-15
- The template's cron job runs the scheduler with `vendor/bin/cron shared:scheduler` when the application has `vendor/bin/cron`, and falls back to `./console shared:scheduler` otherwise. It also sets `IK_RUN_CONTEXT=cron`, so the application can tell a scheduler run from a web request or a console call. `dc2 update` brings the new `config/crontab` into a project. A project that edited its own `config/crontab` gets a conflict to resolve instead.
- The Homebrew formula now has a `test` block, which checks that `docker-control` and `dc2` report the installed version.

## 2.9.0 — 2026-12-10
- `merge` can now merge down as well as up. After you pick the release branch it asks for the direction, or you pass `--up` / `--down`. Merging down backports commits from the primary branch into the release branch. You pick the commits from a list, they are cherry-picked onto a `<primary>-into-<release>` branch (e.g. `main-into-2.8.x`) cut from the release branch, and that branch is pushed for a PR into the release branch. The list leaves out merge commits, `release:` commits, and changes the release branch already has, such as the copies an earlier merge up put on main. Merging up works as before.

## 2.8.4 — 2026-12-10
- `deploy` of a release without a `composer.json` (a plain PHP project, or a tag from before the project used Composer) no longer fails with "Composer could not find a composer.json file". It skips `composer install` and deploys the release as it is.
- `deploy` no longer fails on a project without a Symfony-style console. It asks the new release's console for its commands (`list --raw`) and runs only the maintenance, cache, migration, schema-tool and COPS commands it has. Without a console all of them are skipped (and the maintenance-mode prompt with them), and the release still goes live.

## 2.8.3 — 2026-12-10
- The Composer container started by `release` and `deploy` now has a usable home. It runs as your user, which has no account in the image, so `HOME` was `/` and `COMPOSER_HOME` the root-owned `/composer`. `git config --global` failed on `//.gitconfig`, Composer ran without a cache, and `config/composer.config.json` (private repositories, auth) was never applied. The container now gets `HOME=/tmp` and the php service's `COMPOSER_HOME=/var/www/.composer`, with `config/composer.config.json` and `volumes/composer-cache` mounted as they are for the php service.
- `release` no longer leaves a stale `composer.lock`. Composer includes `version` in the lock's content hash, so a patch release that bumped `composer.json` without touching the lock made every install warn that the lock file was out of date. Patch releases now refresh the hash (`composer update --lock`, package versions unchanged). Every release commits `composer.json` and `composer.lock` together.
- `release` sets the version with `composer config`, so `composer.json` keeps its formatting and key order.
- `release` and `merge` no longer leave staged changes on a checked-out branch. Bringing the primary branch (or a release branch) up to `origin` moved only the branch ref, leaving your index and files at the old commit, and `git status` showed the difference as staged. Now the files move too, like `git reset --keep`. Local changes that would be overwritten stop the command, and local commits that are not on `origin` are reported along with the previous tip.
- `release` now commits the `CHANGELOG.md` it generates. It used to write the file into the release worktree and never commit it, so it disappeared with the worktree. It now goes into the same `release:` commit as `composer.json` and `composer.lock`, and `release:` commits are no longer listed in it.
- The Composer container no longer prints `fatal: not a git repository: …/.git/worktrees/…` during a release. `git config --global` looked for a repository in the release worktree, whose `.git` file points at a host path the container doesn't have. It now runs from `/tmp`.
- `deploy` no longer stages the deployed release on the branch checked out in `htdocs`. Extracting the release into `deployments/` also wrote its tree into `htdocs`' index, so after a deploy `git status` showed the release's `composer.json`/`composer.lock` as staged changes.
- Patch releases now push the `X.Y.x` branch as well as the tag. Previously only the tag was pushed, so the next patch started from the branch without the previous release commit: its changelog lost the previous patch's section, and the version bump was made again on the old base. The branch push is fast-forward only and goes before the tag, so a branch that moved on `origin` stops the release before anything is published.
- A patch release's changelog now starts at the previous release on its branch (the branch cut or the last patch). It used to start at the newest matching tag, so in a project with an old `X.Y.0` tag from before the branch, the first patch repeated the whole branch history.
- A push that the server refuses, for example to a protected branch, now fails the command. libgit2 reports such refusals only through a callback, so they used to be ignored silently.
- A patch release of an `X.Y.x` branch that exists only on `origin` now works. It previously failed with "reference is not a branch". Patch releases also now start from the branch's `origin` state, instead of committing on top of a stale local branch.

## 2.8.2 — 2026-11-24
- Update all dependencies to their latest versions, including `base64` 0.23, `hmac` 0.13 and `sha1` 0.11 (used to match hashed `known_hosts` entries during deploy). No behaviour changes.
- Build releases with cargo-dist 0.34.0, and the macOS binary on GitHub's `macos-latest` runner now that `macos-14` is retired.

## 2.8.1 — 2026-11-24
- `doctor` no longer tells you to pull a php image you already have. A `pull` doesn't touch running containers, so after one the container can still run the old image; `doctor` now compares the two and asks only for `dc2 restart` in that case.
- When `start`/`restart` can't get a php image with the www-data remap, the warning now also names the likely cause right after a docker-php release: the registry doesn't have the new image yet.
- Hints and messages now name commands as `dc2 <command>` instead of `docker control <command>`, including the usage line of scripts made by `create-control-script`.

## 2.8.0 — 2026-11-24
- **No more ACLs.** `www-data` in the php container now runs with your user and group ids: every `docker compose` call passes them as `WWW_DATA_UID`/`WWW_DATA_GID`, **template/compose.yml** hands them to the php service, and the docker-php image remaps `www-data` to them on start. Files the container writes to `htdocs/` and the Composer cache are therefore *owned* by you, not merely writable — which ACLs could never achieve, and which PhpStorm needs: setting a file's modification time (its sync does this) is an owner-only operation.
- Remove the `setacl` command, the host/container ACL step from `init`, `start` and `restart`, and the `setfacl`/`getfacl` dependencies.
- `start` and `restart` check the php container after `up`. An image that predates the remap is pulled and the container recreated automatically; a `compose.yml` that doesn't pass the ids, and files you still don't own, are reported with the command that fixes them.
- `doctor` now checks that `www-data` runs with your ids and that you own everything in `htdocs/` and `volumes/composer-cache/`. `--fix` re-owns those directories with `sudo chown -R`.
- **Upgrading:** run `dc2 update` in each project (so `compose.yml` passes the ids), then `dc2 restart`, then `dc2 doctor --fix` once to re-own files the container wrote as uid 33 before.

## 2.7.2 — 2026-09-07
- **template/compose.yml**: the `cache` service now also answers to `valkey`, alongside the `redis` alias added in 2.7.0. All three names — the service name `cache` and both aliases — resolve to the same container on `backend-tier`.
- Add `module purge <vendor>/<name>` for a development checkout you are done with. `unlink` without `--purge` keeps the checkout in `htdocs/modules/` on purpose — it is your work, and the one thing Composer cannot reproduce — but until now nothing could see or remove it afterwards: `list` works from `htdocs/vendor/` and the `composer.json` repositories entries, so a checkout no path repository points at was invisible to every command, and the deletion path was reachable only from inside `unlink --purge`. The only way out was `rm -rf`.
- `module purge` is pure filesystem: the module is by definition not linked, so there is no `composer.json` entry to remove, no Composer call to make and nothing to roll back — which is also why it works with the stack down. It reports anything that exists only in the checkout (uncommitted changes, commits on no remote) before asking, and it confirms even a clean checkout, unlike `unlink --purge` where the flag is itself the opt-in. It refuses a module that is still linked and points at `unlink --purge`, since deleting the checkout out from under a live path repository would leave the application requiring a package nothing can resolve.
- `module list` now shows such a checkout as `stray`, without which `purge` would be undiscoverable.
- Fix `module link` always failing after a plain `unlink`. `unlink` ends with `composer update --prefer-source`, which reinstalls a real clone under `vendor/` while the checkout stays under `modules/` — so both exist as real directories, which is exactly the case `link` refused with "Remove whichever copy is stale before linking". Re-linking now keeps the `modules/` copy and discards the `vendor/` one, which Composer can always reinstall. Only when that vendor copy holds something git does not is it reported and confirmed rather than deleted, and declining still returns the old error as the escape hatch. `link` gains `-y/--yes` to skip that prompt, and a rollback after the discard says that `composer install` restores the vendor install.

## 2.7.1 — 2026-09-07
- An upgrade no longer leaves the ingress proxy serving the previous release's configuration. `upgrade` now stops the ingress before running `brew upgrade` and starts it again afterwards, and a plain `brew upgrade …/docker-control` is caught after the fact: `start`, `restart`, `status` and `status-ingress` report a proxy that is running an ingress stack other than the installed one, and `start`/`restart` offer to cycle it. The restart is never automatic — it briefly drops HTTPS for every project on the host, not just the one being started.
- The notice compares the *contents* of the ingress directory, not version numbers, so upgrades that don't touch `ingress/` stay silent. Nothing recorded is treated as "don't know" rather than "stale", so an existing installation is quiet until its next `start-ingress` establishes the baseline.
- There is deliberately no Homebrew-side hook for this. A formula's only hook is `post_install`, which runs *after* the new keg is linked — so it can never stop the proxy first — and runs sandboxed with no `$HOME` and no network, so it cannot reach the Docker socket or the `~/.docker` context at all. The stanzas that would give the wanted semantics (`preflight`/`uninstall_preflight`) are cask-only, and casks are macOS-only. The tool therefore notices for itself, which also covers `brew install`, `brew postinstall` and a hand-swapped binary. The tap and its generated formula are untouched.
- After a successful `brew upgrade`, the ingress is started by invoking the *newly installed* binary rather than in-process. The ingress assets are resolved relative to the running executable, and that is still the pre-upgrade keg — starting in-process would re-seed `etc/docker-control/ingress/volumes` from the old `share/docker-control/ingress` and start the old `compose.yml`, which is exactly the staleness being cleared. A failed `brew upgrade` brings the proxy back up before reporting the error, so an upgrade that doesn't happen can't leave the host without a proxy.
- `start-ingress` now creates `etc/docker-control/ingress/volumes` even when there is nothing to copy into it. Docker auto-creates a missing bind-mount source **as root**, which left that directory root-owned and unwritable by every later run. A Homebrew install always has the source and never hit this; a source build pointed at its own `DOCKER_CONTROL_INGRESS_DIR` did.

## 2.7.0 — 2026-09-07
- **template/compose.yml**: the `redis` service is now called `cache`, and keeps `redis` as a network alias on `backend-tier`. The name describes what the service is (Valkey, not Redis) and what it is used for, without requiring anything to be reconfigured: the alias means an application pointed at the hostname `redis` resolves to exactly the same container, so no `.env`, framework config or connection string has to change. The alias is a compatibility shim — once applications have moved to the `cache` hostname it can be dropped, which will be announced here as its own release.
- The host data directory stays `volumes/valkey/persist`, deliberately unrenamed. It holds the appendonly file, so renaming it would have started every existing project with a cold cache and dropped whatever was in it — sessions included. The inconsistency between the service name and the directory name is the cheaper of the two.
- `stop`, `restart` and `update` now pass `--remove-orphans` to `docker compose down`. Without it a renamed or removed service leaves its old container running: `down` stops only what the current `compose.yml` declares, so after this release a project would otherwise have had both `<project>-cache-1` and the old `<project>-redis-1` on `backend-tier`, both answering to the name `redis` and both appending to the same data directory. Orphan removal is general rather than specific to this rename — it applies to any service the template drops in future. Note that it removes containers carrying the project's compose labels that are no longer declared, so a container added to the project by hand outside `compose.yml` will now be cleaned up too.
- A project that has locally edited its `compose.yml` gets the usual conflict prompt for it (or a `compose.yml.dist` sidecar under `--yes`) and stays on the `redis` service name until the two are merged by hand. Projects that never touched the file receive the rename silently on the next `update`.

## 2.6.0 — 2026-08-31
- Add `module link` / `module unlink` / `module list` for developing a vendor module in place. Vendor modules are source installs, so `htdocs/vendor/<vendor>/<name>/` is a real git clone — but edits there are discarded by the next `composer install`. `module link` moves the clone to `htdocs/modules/<vendor>/<name>/` and adds a Composer `path` repository (`symlink: true`) that symlinks it back into `vendor/`, so edits survive. The version is pinned via `options.versions` to whatever `composer.lock` already records, so your `require` constraint is never edited and there is no state file — the repository entry itself is the state. `release` and `merge` keep working on a linked module, since they reach it through the symlink.
- `module link` also ignores the checkout in `htdocs/.gitignore` and registers it as an extra git root in `.idea/vcs.xml`, so PhpStorm shows the module's branches, commits and diffs; `unlink` reverses both. The `.gitignore` entry is written under a `# docker-control:` marker comment, which identifies it as the command's own — so `unlink` can remove it without ever deleting a `/modules/` line the project already had, and a link/unlink round trip leaves `composer.json`, `composer.lock`, `vendor/` and `.gitignore` byte-for-byte as they were. The `.idea` handling is a no-op for projects without one.
- Both `module link` and `module unlink` verify the result on disk rather than trusting Composer's exit status, because Composer can report success without having done the thing: if another repository in `composer.json` outranks the path entry, `update` exits 0 having re-cloned from upstream, and if the path entry survives removal it exits 0 having re-created the symlink. Either case rolls back `composer.json`/`composer.lock` and reports what to fix.
- `module unlink` never destroys work: it leaves the development checkout in `htdocs/modules/` unless `--purge` is given, and `--purge` first checks for uncommitted changes and for commits that exist on no remote. Because a Composer source install leaves the checkout on a detached HEAD, that check looks for commits unreachable from *any* remote ref rather than comparing against `origin/<branch>`, and `link` checks out the branch the pin implies so you aren't left committing to a detached HEAD.
- Add `module create <vendor>/<name>` for a module that does not exist yet. `link` assumes the package is already installed; `create` scaffolds one — `htdocs/modules/<vendor>/<name>/src/`, `git init` on `main`, `composer init` run **interactively** in the module directory so Composer asks its usual questions, a PSR-4 mapping for `src/` when `composer init` didn't write one (namespace derived from the package name, so `acme/my-widget` autoloads `Acme\MyWidget\`), and an initial commit — then wires it into the application with the same `path` repository `link` uses, pinned `dev-main`.
- `module create` also adds the application's `require`, which `link` deliberately never does: nothing requires a brand-new module, so `vendor/<vendor>/<name>` would never appear without it. That splits what you commit — the path repository must stay out of a commit, while the `require` belongs in one *once the module is pushed* somewhere the application's other repositories can reach. If `create` fails partway through, the application side is rolled back but the new module is kept: those files are the developer's work, not something Composer can reproduce.
- `module unlink` now refuses a module whose checkout has no git remote, before touching anything. Such a module exists only in `htdocs/modules/`, so removing the path repository — currently the package's only source — would leave the application requiring a package nothing can supply, and the failure would land after `composer.lock` had already been rewritten.
- `console` can now run a one-shot command instead of opening a shell: everything after a `--` (`console -- composer install`, `console db -- mysql -e '…'`) runs in the container as the same user and in the same working directory the interactive shell would use, and `docker-control` exits with that command's own status code, so it composes in scripts and `&&` chains. The `--` is required, which is what keeps the command unambiguous against the optional service name. The command is passed as arguments rather than through a shell, so pipes and redirects need an explicit `bash -lc '…'`; a TTY is allocated only when this process has one on both ends, so redirecting the output to a file doesn't produce CRLF line endings. For the `php` service the one-shot path passes `COMPOSER_HOME=/var/www/.composer` for the reason documented below — otherwise `console -- composer …` would see different private repositories than `console` followed by `composer …`. `console help -- <cmd>` is rejected with an explanation, since `help` lists the services rather than naming one to run a command in.
- Flags meant for docker-control are now recognised only where they can actually belong to it. `--version`/`-V` counts as the leading token only, and every other raw-argv scan (`--debug`, `--dir`, `--stop-ssh-agent`, the dependency-check and plugin-metadata probes) stops at the first standalone `--`. Previously they matched anywhere in argv, which swallowed arguments belonging to something else: `console -- php --version` printed docker-control's version instead of PHP's, and `module link <m> --version <v>` — the form the manual documents — printed the version and never linked. One behaviour change falls out of this: `docker-control <subcommand> --version` is now a parse error rather than a version print, since `--version` is a top-level flag.
- Composer calls made through `docker compose exec` now pass `COMPOSER_HOME=/var/www/.composer` explicitly. `COMPOSER_HOME` is set in `/var/www/.bashrc`, which only interactive shells read, so it applied to `console` but not to a non-interactive `exec`; what it fell back to varied by image tag, and only `/var/www/.composer` has the project's private-repository config mounted into it.

## 2.5.0 — 2026-07-29
- `update` now applies only what actually changed. `init`/`update`/`migrate` record the template's file hashes in `.docker-control/state.json` at the project root, giving a merge base: a file the template changed but you didn't is applied silently, a file you both changed prompts (keep mine / take the template's / show diff / write `*.dist`), a file dropped from the template is reported rather than deleted, and a file the template didn't touch is left alone no matter what you edited. Projects predating the state file are asked once how to treat their differing files instead of being overwritten.
- `start`, `restart` and `status` now tell you when the project template has changed — and only when it genuinely has. The check compares content hashes, not version numbers, so upgrades that don't touch the template stay silent; its fast path is a single fingerprint comparison, so it is never throttled.
- Add `update --check` (report pending changes and diffs, change nothing, exit non-zero when anything is pending) and `update --force-template` (the previous wholesale overwrite).
- `update` no longer resets per-project files to the template's placeholders: `secrets/*.txt` and `config/htpasswd` are seeded at `init` and never overwritten again.
- `.env` is never rewritten. When the template's `.env-dist` gains a key your `.env` lacks, the key is reported and you choose the value — repeated until the key is actually present, since nothing else will add it for you. The project's `.env-dist` (which `init` ships as the reference list of available keys) is kept in sync like any other template file.
- Conflict resolutions are remembered: answering "keep my version" records the current template as the base, so the same file isn't queried again until the template changes it anew. The same applies to the one-off prompt for projects predating the state file.
- `update --yes` no longer discards local edits silently. A conflicting file is kept and the template's version is written beside it as `*.dist`, so an unattended run can't lose work; `--force-template` restores the old behaviour.
- Fix the template sync silently skipping files. rsync's size+mtime quick check would decline to copy a file whose size matched the template's and whose mtime landed in the same second — so a template change could be reported as applied without being written. Both the selective and wholesale (`--force-template`) paths now pass `--ignore-times`, since the files to copy are selected by content hash and rsync must not overrule that.

## 2.4.14 — 2026-07-28
- The project template's `CLAUDE.md` now points explicitly at `htdocs/CLAUDE.md` as the place for project-specific instructions and persistent memory, and states that the root file is template-owned and overwritten by `update`/`migrate`.
- Fix `migrate` restoring the project-root `CLAUDE.md` from its backup. That file ships with the template, so restoring it shadowed the refreshed copy and left migrated projects pinned to a stale version. `htdocs/` (including `htdocs/CLAUDE.md`), `.claude/` and `.idea/` are still preserved, and the previous root copy remains in the backup folder.

## 2.4.13 — 2026-07-27
- Capistrano (when a project uses it) now builds on a Debian base (`ruby:3.3.8-slim`) instead of Alpine, for broader compatibility. The bundled `build/capistrano/Dockerfile` is refreshed during `migrate` and `update` for projects that already have one — and the image is rebuilt only when the file actually changed. New projects are unaffected: Capistrano remains opt-in and is never created where it doesn't already exist.
- Fix `doctor` reporting hundreds of false-positive permission errors. It no longer flags read-only files that `www-data` already owns (e.g. git's immutable object files in `.composer/cache` and vendor `.git` dirs) — a named-user ACL can never make an owner's file writable, and these are harmless. Broken symlinks (missing vendor targets) are likewise no longer misreported as unreadable. `doctor` now flags only genuine problems: paths `www-data` can't read, directories it can't write, or files it can't write that it doesn't own.
- `update` now syncs the template with `sudo rsync -a` instead of an in-process copy, so it can overwrite project files a container created as root/www-data (previously it aborted mid-update with "Permission denied"). Because `rsync -a` preserves the template's ownership, refreshed files end up owned by the invoking user, clearing the permission problem going forward. `logs`/`volumes` are still skipped and files absent from the template are preserved.

## 2.4.12 — 2026-07-22
- Add `install-claude` command to install Claude Code via Anthropic's official installer, then install codebase-memory-mcp via its official installer and enable its auto-indexing of new projects.
- Add `doctor` command to check that `htdocs`/`/var/www` is readable/writable — the host ACL on `htdocs` and, for the container's `www-data` user, every path under `/var/www`. With `--fix` it creates the Composer/XDG home dirs (`.composer`, `.config`, `.cache`, `.local`), re-applies the container ACL, and replays the host ACL; it preflights that `setfacl` exists in the php image and reports a clear message if the `acl` package is missing.

## 2.4.11 — 2026-07-20
- Stop flagging optional dependencies at startup: they're now checked only on demand by the command that needs them (`deploy` → `7z`, `trust-ca` → `certutil`, `start`/`restart` → the ACL tools), so `docker control` no longer prints "Optional dependency … is missing" warnings on every invocation.

## 2.4.10 — 2026-07-20
- Add `user-manual` command to open the bundled PDF manual in the default PDF app (opens the Windows viewer on WSL); ship `USER-MANUAL.pdf` via the Homebrew distribution.
- Enforce per-command dependencies with a direct install offer: `deploy` requires `7z`, `start`/`restart`/`setacl` require the ACL tools on Linux, and `trust-ca` requires `certutil` when a browser is present. Homebrew is treated as non-optional.
- Show per-command help via `<command> --help`, and let custom scripts implement their own help via a `_help_` hook.
- Add `--all` flag to `cleanup-backups` to remove every backup.

## 2.4.9 — 2026-07-16
- Verify SSH host keys with trust-on-first-use for `git2` clones/fetches.
- Fix `install-deps`: use the `p7zip` formula and install `acl` for `setfacl`/`getfacl`.

## 2.4.8 — 2026-07-16
- **template/compose.yml**: add `--innodb_snapshot_isolation=OFF` to the mariadb command (compatibility fix).

## 2.4.7 — 2026-07-15
- Confirm before `update` rewrites the project.
- Add `install-deps` command for Homebrew dependencies.

## 2.4.6 — 2026-07-15
- **ingress**: update restart policy.

## 2.4.5 — 2026-07-15
- Trust ingress CA in Firefox and offer `certutil` via Homebrew.
- **template**: add `CLAUDE.md` to the project template.

## 2.4.4 — 2026-07-15
- Enable git2 SSH and HTTPS features for cloning.

## 2.4.3 — 2026-07-13
- **template**: pin `mariadb` and `gotenberg` image versions in compose.

## 2.4.2 — 2026-07-13
- Support macOS ACLs via `chmod` instead of `setfacl`/`getfacl`.

## 2.4.1 — 2026-07-09
- Gate the `update` command behind the managed-project check.

## 2.4.0 — 2026-07-09
- Add weekly-throttled checks for outdated images and docker-control updates.
- Offer to install missing dependencies via Homebrew, add `getfacl` check.
- Add `trust-ca` command to install the ingress CA into the OS trust store.
- Prompt on custom-script/built-in name clashes, add `_override_` convention.
- Add `cleanup-backups` command to prune old `backup_*` folders.
- **template**: fix apache mail config.
- Fix clippy `unnecessary_sort_by` lint in `cleanup_backups`.

## 2.3.12 — 2026-07-07
- Fix rustfmt formatting in `acl.rs`.

## 2.3.11 — 2026-07-07
- Fix host ACL already-set detection: force numeric `getfacl -n` output so the uid check matches.

## 2.3.10 — 2026-07-07
- Drop the `brew update` step from `upgrade` (upgrade the formula directly).

## 2.3.9 — 2026-07-07
- Add `upgrade` command to update docker-control itself via Homebrew.

## 2.3.8 — 2026-07-07
- Fix rustfmt formatting in `acl.rs`.

## 2.3.7 — 2026-07-07
- Show a progress message while checking container images for updates (explains why start/restart may pause).

## 2.3.6 — 2026-07-07
- Show progress messages when applying host/container ACL permissions on htdocs (explains the sudo prompt on start/restart/setacl).

## 2.3.5 — 2026-07-07
- Fix rustfmt formatting in `sanitize_command_name`.

## 2.3.4 — 2026-07-07
- Fix path traversal and injection bugs found in code review.

## 2.3.3 — 2026-07-07
- Check for outdated images before starting containers.

## 2.3.2 — 2026-07-07
- Prompt for description and script location in `create-control-script`.
- Add `setacl` command and apply ACL fixes on restart.

## 2.3.1 — 2026-07-06
- Add ACL management.
- **template**: route mailpit through apache.