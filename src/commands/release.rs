use crate::docker;
use crate::git::{CleanupMode, GitService, WorktreeCleanup};
use crate::ui;
use anyhow::{Result, anyhow};
use inquire::{Confirm, Select};
use std::fs;
use std::path::Path;
use std::process::Stdio;

pub trait PromptProvider {
    fn confirm_breaking_change(&self) -> Result<bool>;
    fn confirm_new_feature(&self) -> Result<bool>;
    fn select_patch_branch(&self, branches: Vec<String>) -> Result<String>;
    fn select_module(&self, modules: Vec<String>) -> Result<String>;

    /// Called when the repository has no release branches yet, before the initial 1.0.x
    /// release is created in place of the requested bump.
    fn allow_initial_release(&self) -> Result<()> {
        Ok(())
    }
}

pub struct InteractivePromptProvider;

impl PromptProvider for InteractivePromptProvider {
    fn confirm_breaking_change(&self) -> Result<bool> {
        Ok(Confirm::new("Is this a Breaking Change?")
            .with_default(false)
            .prompt()?)
    }

    fn confirm_new_feature(&self) -> Result<bool> {
        Ok(Confirm::new("Is this a new Feature?")
            .with_default(false)
            .prompt()?)
    }

    fn select_patch_branch(&self, branches: Vec<String>) -> Result<String> {
        Ok(Select::new("Select branch for patch release", branches).prompt()?)
    }

    fn select_module(&self, modules: Vec<String>) -> Result<String> {
        Ok(Select::new("Select project or vendor module for release", modules).prompt()?)
    }
}

/// The version bump `release --bump` asks for, answering the breaking-change/new-feature
/// questions up front.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseBump {
    Major,
    Minor,
    Patch,
}

/// Answers the release prompts from `--bump` / `--branch`, and falls back to asking for
/// whatever those flags leave open. With `--bump` set the run is meant to be unattended
/// (the MCP server drives it with stdin closed), so nothing that can still be decided
/// falls through to a prompt: an omitted module means the main project, and a patch
/// release with several branches to choose from is an error naming them.
pub struct FlagPromptProvider {
    pub bump: Option<ReleaseBump>,
    pub branch: Option<String>,
}

impl PromptProvider for FlagPromptProvider {
    fn confirm_breaking_change(&self) -> Result<bool> {
        match self.bump {
            Some(bump) => Ok(bump == ReleaseBump::Major),
            None => InteractivePromptProvider.confirm_breaking_change(),
        }
    }

    fn confirm_new_feature(&self) -> Result<bool> {
        match self.bump {
            Some(bump) => Ok(bump == ReleaseBump::Minor),
            None => InteractivePromptProvider.confirm_new_feature(),
        }
    }

    fn select_patch_branch(&self, branches: Vec<String>) -> Result<String> {
        if let Some(branch) = &self.branch {
            if branches.contains(branch) {
                return Ok(branch.clone());
            }
            return Err(anyhow!(
                "'{}' is not a release branch. Available: {}",
                branch,
                branches.join(", ")
            ));
        }
        if self.bump.is_some() {
            if let [only] = branches.as_slice() {
                return Ok(only.clone());
            }
            return Err(anyhow!(
                "A patch release needs --branch to pick the release branch. Available: {}",
                branches.join(", ")
            ));
        }
        InteractivePromptProvider.select_patch_branch(branches)
    }

    fn allow_initial_release(&self) -> Result<()> {
        // A patch release (or a named branch) needs an existing release branch; quietly
        // creating 1.0.x instead would be a different release than the one asked for.
        if self.bump == Some(ReleaseBump::Patch) || self.branch.is_some() {
            return Err(anyhow!(
                "There are no release branches yet, so there is nothing to patch. \
                 Use --bump major or minor to create the initial 1.0.x release."
            ));
        }
        Ok(())
    }

    fn select_module(&self, modules: Vec<String>) -> Result<String> {
        if self.bump.is_some() {
            return Ok(MAIN_PROJECT.to_string());
        }
        InteractivePromptProvider.select_module(modules)
    }
}

const MAIN_PROJECT: &str = "Main Project";

pub struct ReleaseOptions {
    pub prompt_provider: Box<dyn PromptProvider>,
    pub skip_composer: bool,
    pub keep_worktree: bool,
}

impl Default for ReleaseOptions {
    fn default() -> Self {
        Self {
            prompt_provider: Box::new(InteractivePromptProvider),
            skip_composer: false,
            keep_worktree: false,
        }
    }
}

pub fn execute(project_dir: &Path, module: Option<String>, options: ReleaseOptions) -> Result<()> {
    let mut selected_module = module;

    // Module selection logic
    if selected_module.is_none() {
        let vendor_modules = GitService::list_vendor_modules(project_dir)?;
        if !vendor_modules.is_empty() {
            let mut opts = vec![MAIN_PROJECT.to_string()];
            opts.extend(vendor_modules);

            let selection = options.prompt_provider.select_module(opts)?;
            if selection != MAIN_PROJECT {
                selected_module = Some(selection);
            }
        }
    }

    let git_path = if let Some(m) = &selected_module {
        project_dir.join("htdocs/vendor").join(m)
    } else {
        project_dir.join("htdocs")
    };

    if !git_path.exists() {
        return Err(anyhow!("Git directory not found: {:?}", git_path));
    }

    if !git_path.join(".git").exists() {
        return Err(anyhow!("{:?} is not a git repository", git_path));
    }

    let git = GitService::open(&git_path)?;
    ui::info(format!("Starting release creation for: {:?}", git_path));

    // Pre-flight checks
    ui::info("Performing pre-flight checks...");
    git.fetch_all()?;
    let primary_branch = git.get_primary_branch()?;
    git.update_branch(&primary_branch)?;

    let branches = git.list_release_branches()?;

    let (release, release_type) = if branches.is_empty() {
        options.prompt_provider.allow_initial_release()?;
        ui::info("No existing release branches found. Creating initial release 1.0.x...");
        ("1.0.x".to_string(), "INITIAL")
    } else {
        let is_breaking = options.prompt_provider.confirm_breaking_change()?;

        if is_breaking {
            (get_next_major(&branches)?, "MAJOR")
        } else {
            let is_feature = options.prompt_provider.confirm_new_feature()?;

            if is_feature {
                (get_next_minor(&branches)?, "MINOR")
            } else {
                let selected_branch = options.prompt_provider.select_patch_branch(branches)?;
                (get_next_patch(&git, &selected_branch)?, "PATCH")
            }
        }
    };

    ui::info(format!("Selected release: {}", release));

    if release_type == "PATCH" {
        // For patch, we create a tag on an existing branch
        let mut parts = release.split('.');
        let major = parts.next().unwrap();
        let minor = parts.next().unwrap();
        let branch = format!("{}.{}.x", major, minor);
        create_patch_tag(
            project_dir,
            &git_path,
            &git,
            &branch,
            &release,
            selected_module.as_deref(),
            &options,
        )?;
    } else {
        // For initial, major, minor, we create a new branch
        create_release_branch(
            project_dir,
            &git_path,
            &git,
            &release,
            &primary_branch,
            selected_module.as_deref(),
            &options,
        )?;
    }

    ui::success("=== Release Creation Complete ===".to_string());
    ui::success(format!(
        "✓ Release '{}' has been successfully created",
        release
    ));

    Ok(())
}

fn create_release_branch(
    project_dir: &Path,
    git_path: &Path,
    git: &GitService,
    version: &str,
    primary_branch: &str,
    module: Option<&str>,
    options: &ReleaseOptions,
) -> Result<()> {
    let worktree_base = if let Some(m) = module {
        project_dir.join("releases/vendor").join(m)
    } else {
        project_dir.join("releases")
    };
    let worktree_dir = worktree_base.join(version);
    fs::create_dir_all(&worktree_base)?;

    ui::info(format!(
        "Creating release branch {} in worktree...",
        version
    ));

    git.create_worktree(version, &worktree_dir, Some(primary_branch))?;

    let mode = if options.keep_worktree {
        CleanupMode::Keep
    } else {
        CleanupMode::Always
    };
    let mut cleanup = WorktreeCleanup::new(git_path, worktree_dir.clone(), mode);

    let worktree_git = GitService::open(&worktree_dir)?;
    generate_changelog(git, &worktree_dir, version, primary_branch, true)?;
    commit_release(project_dir, &worktree_dir, &worktree_git, version, options)?;

    // Push branch
    ui::info(format!("Pushing release branch {} to origin...", version));
    if let Err(e) = worktree_git.push_branch(version) {
        ui::critical(format!("Failed to push release branch to origin: {}", e));
        cleanup.cancel();
        return Err(anyhow!("Failed to push release branch to origin."));
    }

    Ok(())
}

fn create_patch_tag(
    project_dir: &Path,
    git_path: &Path,
    git: &GitService,
    branch: &str,
    tag: &str,
    module: Option<&str>,
    options: &ReleaseOptions,
) -> Result<()> {
    let worktree_base = if let Some(m) = module {
        project_dir.join("releases/vendor").join(m)
    } else {
        project_dir.join("releases")
    };
    let worktree_dir = worktree_base.join(branch);
    fs::create_dir_all(&worktree_base)?;

    ui::info(format!(
        "Creating worktree for branch {} to create tag {}...",
        branch, tag
    ));

    // Bring the local branch up to origin first. This also creates it when the branch so
    // far exists only on origin, and fast-forwards a worktree left over from a kept run.
    git.update_branch(branch)?;

    if !worktree_dir.exists() {
        git.create_worktree(branch, &worktree_dir, Some(branch))?;
    }
    let mode = if options.keep_worktree {
        CleanupMode::Keep
    } else {
        CleanupMode::Always
    };
    let mut cleanup = WorktreeCleanup::new(git_path, worktree_dir.clone(), mode);

    let worktree_git = GitService::open(&worktree_dir)?;
    generate_changelog(git, &worktree_dir, tag, branch, false)?;
    commit_release(project_dir, &worktree_dir, &worktree_git, tag, options)?;

    // Create tag
    ui::info(format!("Creating tag {}...", tag));
    if let Err(e) = worktree_git.create_tag_on_head(tag, &format!("Release {}", tag)) {
        return Err(anyhow!("Failed to create tag {}: {}", tag, e));
    }

    // Push the branch too, so the next patch release starts from this one: its
    // changelog, version and lock. The branch goes first: if origin has moved on, the
    // fast-forward is rejected before a tag is published.
    ui::info(format!(
        "Pushing branch {} and tag {} to origin...",
        branch, tag
    ));
    if let Err(e) = worktree_git.push_branch(branch) {
        ui::critical(format!("Failed to push branch to origin: {}", e));
        cleanup.cancel();
        return Err(anyhow!("Failed to push branch {} to origin.", branch));
    }
    if let Err(e) = worktree_git.push_tag(tag) {
        ui::critical(format!("Failed to push tag to origin: {}", e));
        cleanup.cancel();
        return Err(anyhow!("Failed to push tag to origin."));
    }

    Ok(())
}

/// The `version` written to `composer.json`: a release branch `X.Y.x` becomes `X.Y.x-dev`,
/// which is how Composer names a branch version.
pub fn composer_version(version: &str) -> String {
    if version.ends_with(".x") {
        format!("{}-dev", version)
    } else {
        version.to_string()
    }
}

/// The container script that sets `version` and brings `composer.lock` in line with it.
///
/// Composer includes `version` in the lock's `content-hash`, so bumping it without touching
/// the lock makes every later install warn that the lock is out of date. An existing lock
/// only has its hash refreshed (`update --lock`, package versions unchanged). Without one,
/// `install` resolves and writes it. `composer config` does the edit so the file keeps its
/// formatting and key order.
pub fn composer_version_script(version: &str, has_lock: bool) -> String {
    let lock_step = if has_lock {
        "composer update --lock --no-install"
    } else {
        "composer i -o"
    };
    format!(
        "composer config version '{}' && {}",
        composer_version(version),
        lock_step
    )
}

/// Makes the one `release:` commit: the version in `composer.json`, a `composer.lock`
/// that matches it, and the `CHANGELOG.md` that [`generate_changelog`] just wrote.
///
/// All three go into a single commit so no release commit has a stale lock. The changelog
/// is generated before this commit exists, so it never lists the release commit itself.
fn commit_release(
    project_dir: &Path,
    worktree_dir: &Path,
    worktree_git: &GitService,
    version: &str,
    options: &ReleaseOptions,
) -> Result<()> {
    if worktree_dir.join("composer.json").exists() {
        ui::info(format!(
            "Updating version in composer.json to {} and refreshing composer.lock...",
            composer_version(version)
        ));

        if options.skip_composer {
            ui::info("Skipping composer (mocked/test mode)");
        } else {
            run_composer(
                project_dir,
                worktree_dir,
                &composer_version_script(version, worktree_dir.join("composer.lock").exists()),
            )?;
        }

        worktree_git.add_file(Path::new("composer.json"))?;
        if worktree_dir.join("composer.lock").exists() {
            worktree_git.add_file(Path::new("composer.lock"))?;
        }
    }

    worktree_git.add_file(Path::new("CHANGELOG.md"))?;
    worktree_git.commit(&format!(
        "release: Updated version and changelog for {}",
        version
    ))?;

    Ok(())
}

fn run_composer(project_dir: &Path, worktree_dir: &Path, script: &str) -> Result<()> {
    // Load PHP_VERSION from .env
    let env_content = fs::read_to_string(project_dir.join(".env")).unwrap_or_default();
    let php_version = env_content
        .lines()
        .find(|l| l.starts_with("PHP_VERSION="))
        .map(|l| l.split('=').nth(1).unwrap_or("8.2"))
        .unwrap_or("8.2");

    let ssh_auth_port =
        std::env::var("SSH_AUTH_PORT").unwrap_or_else(|_| "host.docker.internal:2222".to_string());

    let status = docker::composer_run_command(
        project_dir,
        worktree_dir,
        php_version,
        &ssh_auth_port,
        script,
    )?
    .stdin(Stdio::inherit())
    .stdout(Stdio::inherit())
    .stderr(Stdio::inherit())
    .status()?;

    if !status.success() {
        return Err(anyhow!("Composer failed"));
    }

    // Cleanup vendor
    let _ = fs::remove_dir_all(worktree_dir.join("vendor"));

    Ok(())
}

fn generate_changelog(
    git: &GitService,
    worktree_dir: &Path,
    version: &str,
    base: &str,
    is_new_branch: bool,
) -> Result<()> {
    ui::info("Generating changelog...");
    let changelog_path = worktree_dir.join("CHANGELOG.md");

    let commits = if is_new_branch {
        // Find highest existing release branch
        let branches = git.list_release_branches()?;
        let other_branches: Vec<_> = branches.iter().filter(|b| *b != version).collect();

        if let Some(highest) = other_branches.last() {
            let merge_base = git.get_merge_base(highest, base)?;
            git.get_commits_between_range(&format!("{}..{}", merge_base, base))?
        } else {
            // Fallback to latest tag if no release branches found
            let tags = git.list_tags()?;
            if let Some(last_tag) = tags.last() {
                git.get_commits_between_range(&format!("{}..{}", last_tag, base))?
            } else {
                git.get_all_commits_from(base)?
            }
        }
    } else {
        // For patch, since the previous release on this branch: its latest `release:`
        // commit (the branch cut or the last patch), or where the newest matching tag
        // meets the branch, whichever is newer. A tag alone isn't enough: `X.Y.0` may be
        // an old tag from before the branch was cut.
        let tags = git.list_tags()?;
        let prefix = format!(
            "{}.",
            version.split('.').take(2).collect::<Vec<_>>().join(".")
        );
        let tag_point = match tags.iter().rfind(|t| t.starts_with(&prefix)) {
            Some(tag) => Some(git.get_merge_base(tag, base)?),
            None => None,
        };
        let since = match (git.last_release_commit(base)?, tag_point) {
            (Some(a), Some(b)) => Some(if git.is_ancestor(&a, &b)? { b } else { a }),
            (a, b) => a.or(b),
        };

        match since {
            Some(since) => git.get_commits_between_range(&format!("{}..{}", since, base))?,
            None => git.get_all_commits_from(base)?,
        }
    };

    let mut changelog_content = String::new();
    for (hash, summary) in commits {
        changelog_content.push_str(&format!("* {} ({})\n", summary, hash));
    }

    if changelog_path.exists() {
        let existing = fs::read_to_string(&changelog_path)?;
        changelog_content.push('\n');
        changelog_content.push_str(&existing);
    }

    fs::write(
        changelog_path,
        format!("## Release {}\n\n{}", version, changelog_content),
    )?;
    Ok(())
}

fn get_next_major(branches: &[String]) -> Result<String> {
    let mut majors: Vec<u32> = branches
        .iter()
        .filter_map(|b| b.split('.').next()?.parse().ok())
        .collect();
    majors.sort();
    let next_major = majors.last().unwrap_or(&0) + 1;
    Ok(format!("{}.0.x", next_major))
}

fn get_next_minor(branches: &[String]) -> Result<String> {
    // Find highest major
    let mut majors: Vec<u32> = branches
        .iter()
        .filter_map(|b| b.split('.').next()?.parse().ok())
        .collect();
    majors.sort();
    let highest_major = majors.last().ok_or_else(|| anyhow!("No branches found"))?;

    let mut minors: Vec<u32> = branches
        .iter()
        .filter(|b| b.starts_with(&format!("{}.", highest_major)))
        .filter_map(|b| b.split('.').nth(1)?.parse().ok())
        .collect();
    minors.sort();
    let next_minor = minors.last().unwrap_or(&0) + 1;
    Ok(format!("{}.{}.x", highest_major, next_minor))
}

fn get_next_patch(git: &GitService, branch: &str) -> Result<String> {
    let tags = git.list_tags()?;
    let prefix = branch.trim_end_matches(".x");
    let mut patches: Vec<u32> = tags
        .iter()
        .filter(|t| t.starts_with(prefix))
        .filter_map(|t| t.split('.').nth(2)?.parse().ok())
        .collect();
    patches.sort();
    let next_patch = patches.last().map(|p| p + 1).unwrap_or(0);
    Ok(format!("{}.{}", prefix, next_patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(bump: Option<ReleaseBump>, branch: Option<&str>) -> FlagPromptProvider {
        FlagPromptProvider {
            bump,
            branch: branch.map(String::from),
        }
    }

    fn branches(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bump_answers_the_version_questions() {
        let major = flags(Some(ReleaseBump::Major), None);
        assert!(major.confirm_breaking_change().unwrap());

        let minor = flags(Some(ReleaseBump::Minor), None);
        assert!(!minor.confirm_breaking_change().unwrap());
        assert!(minor.confirm_new_feature().unwrap());

        let patch = flags(Some(ReleaseBump::Patch), None);
        assert!(!patch.confirm_breaking_change().unwrap());
        assert!(!patch.confirm_new_feature().unwrap());
    }

    #[test]
    fn patch_or_branch_refuses_the_initial_release() {
        assert!(
            flags(Some(ReleaseBump::Patch), None)
                .allow_initial_release()
                .is_err()
        );
        assert!(flags(None, Some("1.2.x")).allow_initial_release().is_err());
        assert!(
            flags(Some(ReleaseBump::Minor), None)
                .allow_initial_release()
                .is_ok()
        );
        assert!(flags(None, None).allow_initial_release().is_ok());
    }

    #[test]
    fn bump_without_module_means_main_project() {
        let provider = flags(Some(ReleaseBump::Minor), None);
        let selected = provider
            .select_module(branches(&[MAIN_PROJECT, "acme/foo"]))
            .unwrap();
        assert_eq!(selected, MAIN_PROJECT);
    }

    #[test]
    fn patch_branch_must_be_a_release_branch() {
        let provider = flags(Some(ReleaseBump::Patch), Some("2.8.x"));
        assert_eq!(
            provider
                .select_patch_branch(branches(&["2.7.x", "2.8.x"]))
                .unwrap(),
            "2.8.x"
        );

        let provider = flags(Some(ReleaseBump::Patch), Some("9.9.x"));
        let err = provider
            .select_patch_branch(branches(&["2.7.x", "2.8.x"]))
            .unwrap_err();
        assert!(err.to_string().contains("2.7.x, 2.8.x"));
    }

    #[test]
    fn unattended_patch_picks_the_only_branch_and_refuses_to_guess() {
        let provider = flags(Some(ReleaseBump::Patch), None);
        assert_eq!(
            provider.select_patch_branch(branches(&["2.8.x"])).unwrap(),
            "2.8.x"
        );
        let err = provider
            .select_patch_branch(branches(&["2.7.x", "2.8.x"]))
            .unwrap_err();
        assert!(err.to_string().contains("--branch"));
    }
}
