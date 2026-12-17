use crate::git::{CleanupMode, GitService, WorktreeCleanup};
use crate::ui;
use anyhow::{Result, anyhow};
use inquire::{Confirm, MultiSelect, Select};
use std::io::IsTerminal;
use std::path::Path;
use std::process::{Command, Stdio};

/// Which way commits travel between a release branch and the primary branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeDirection {
    /// Every commit of the release branch goes up into primary.
    Up,
    /// Selected commits of primary go down into the release branch (backport).
    Down,
}

pub trait MergePromptProvider {
    fn select_module(&self, modules: Vec<String>) -> Result<String>;
    fn select_release_branch(&self, branches: Vec<String>) -> Result<String>;
    fn select_direction(&self, primary: &str, release: &str) -> Result<MergeDirection>;
    /// Pick the commits to backport; returns their hashes, oldest first.
    fn select_commits(&self, commits: &[(String, String)]) -> Result<Vec<String>>;
    fn confirm_cherry_pick(&self, count: usize) -> Result<bool>;
    fn select_conflict_resolution(&self) -> Result<String>;
    fn confirm_push(&self, branch: &str) -> Result<bool>;
}

pub struct InteractiveMergePromptProvider;

impl MergePromptProvider for InteractiveMergePromptProvider {
    fn select_module(&self, modules: Vec<String>) -> Result<String> {
        Ok(Select::new("Select project or vendor module to merge", modules).prompt()?)
    }

    fn select_release_branch(&self, branches: Vec<String>) -> Result<String> {
        Ok(Select::new("Select release branch to merge", branches).prompt()?)
    }

    fn select_direction(&self, primary: &str, release: &str) -> Result<MergeDirection> {
        let up = format!("{} → {} (merge release up)", release, primary);
        let down = format!("{} → {} (backport into release)", primary, release);
        let choice = Select::new("Merge direction", vec![up.clone(), down]).prompt()?;
        Ok(if choice == up {
            MergeDirection::Up
        } else {
            MergeDirection::Down
        })
    }

    fn select_commits(&self, commits: &[(String, String)]) -> Result<Vec<String>> {
        let labels: Vec<String> = commits
            .iter()
            .map(|(hash, summary)| format!("{} - {}", &hash[..8], summary))
            .collect();
        let picked = MultiSelect::new("Select commits to cherry-pick", labels.clone())
            .with_page_size(15)
            .prompt()?;
        Ok(commits
            .iter()
            .zip(&labels)
            .filter(|(_, label)| picked.contains(label))
            .map(|((hash, _), _)| hash.clone())
            .collect())
    }

    fn confirm_cherry_pick(&self, count: usize) -> Result<bool> {
        Ok(Confirm::new(&format!(
            "Proceed with cherry-picking these {} commits?",
            count
        ))
        .with_default(true)
        .prompt()?)
    }

    fn select_conflict_resolution(&self) -> Result<String> {
        Ok(Select::new(
            "Conflict resolution",
            vec!["Start merge tool", "I have resolved it", "Abort"],
        )
        .prompt()?
        .to_string())
    }

    fn confirm_push(&self, branch: &str) -> Result<bool> {
        Ok(
            Confirm::new(&format!("Push merge branch {} to remote?", branch))
                .with_default(true)
                .prompt()?,
        )
    }
}

/// Answers the merge prompts from `--branch` / `--commits` / `--yes` / `--no-push`, and
/// falls back to asking for whatever those flags leave open.
///
/// `yes` makes the run unattended (the MCP server drives it with stdin closed): an omitted
/// module means the main project, and every choice the flags don't settle is an error that
/// lists the options, never a guess. A conflict aborts the cherry-pick, since nobody is
/// there to resolve it — also without `yes`, whenever stdin is not a terminal.
pub struct FlagMergePromptProvider {
    pub branch: Option<String>,
    /// Hashes (or unique prefixes) of the commits to backport when merging down.
    pub commits: Option<Vec<String>>,
    pub yes: bool,
    pub no_push: bool,
}

impl MergePromptProvider for FlagMergePromptProvider {
    fn select_module(&self, modules: Vec<String>) -> Result<String> {
        if self.yes {
            return Ok(MAIN_PROJECT.to_string());
        }
        InteractiveMergePromptProvider.select_module(modules)
    }

    fn select_release_branch(&self, branches: Vec<String>) -> Result<String> {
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
        if self.yes {
            if let [only] = branches.as_slice() {
                return Ok(only.clone());
            }
            return Err(anyhow!(
                "Pass --branch to pick the release branch. Available: {}",
                branches.join(", ")
            ));
        }
        InteractiveMergePromptProvider.select_release_branch(branches)
    }

    fn select_direction(&self, primary: &str, release: &str) -> Result<MergeDirection> {
        if self.yes {
            return Err(anyhow!("Pass --up or --down to choose the merge direction"));
        }
        InteractiveMergePromptProvider.select_direction(primary, release)
    }

    fn select_commits(&self, commits: &[(String, String)]) -> Result<Vec<String>> {
        match &self.commits {
            Some(wanted) => match_commits(commits, wanted),
            None if self.yes => Err(anyhow!(
                "Pass --commits to choose what to backport. Candidates (oldest first):\n{}",
                list_commits(commits)
            )),
            None => InteractiveMergePromptProvider.select_commits(commits),
        }
    }

    fn confirm_cherry_pick(&self, count: usize) -> Result<bool> {
        if self.yes {
            return Ok(true);
        }
        InteractiveMergePromptProvider.confirm_cherry_pick(count)
    }

    fn select_conflict_resolution(&self) -> Result<String> {
        if self.yes || !std::io::stdin().is_terminal() {
            return Ok("Abort".to_string());
        }
        InteractiveMergePromptProvider.select_conflict_resolution()
    }

    fn confirm_push(&self, branch: &str) -> Result<bool> {
        if self.no_push {
            return Ok(false);
        }
        if self.yes {
            return Ok(true);
        }
        InteractiveMergePromptProvider.confirm_push(branch)
    }
}

/// Resolves each `wanted` hash prefix to exactly one candidate, and returns the picks in
/// candidate order (oldest first) whatever order they were given in.
fn match_commits(candidates: &[(String, String)], wanted: &[String]) -> Result<Vec<String>> {
    let mut picked: Vec<&str> = Vec::new();
    for prefix in wanted {
        let prefix = prefix.trim();
        if prefix.len() < 4 {
            return Err(anyhow!(
                "Commit '{}' is too short; give at least 4 characters of the hash",
                prefix
            ));
        }
        let matches: Vec<&str> = candidates
            .iter()
            .map(|(hash, _)| hash.as_str())
            .filter(|hash| hash.starts_with(prefix))
            .collect();
        match matches.as_slice() {
            [hash] => picked.push(hash),
            [] => {
                return Err(anyhow!(
                    "Commit '{}' is not a backport candidate. Candidates (oldest first):\n{}",
                    prefix,
                    list_commits(candidates)
                ));
            }
            _ => return Err(anyhow!("Commit '{}' is ambiguous", prefix)),
        }
    }
    Ok(candidates
        .iter()
        .filter(|(hash, _)| picked.contains(&hash.as_str()))
        .map(|(hash, _)| hash.clone())
        .collect())
}

fn list_commits(commits: &[(String, String)]) -> String {
    commits
        .iter()
        .map(|(hash, summary)| format!("  {} - {}", &hash[..hash.len().min(10)], summary))
        .collect::<Vec<_>>()
        .join("\n")
}

const MAIN_PROJECT: &str = "Main Project";

pub struct MergeOptions {
    pub prompt_provider: Box<dyn MergePromptProvider>,
    pub keep_worktree: bool,
    /// `None` asks; `--up`/`--down` set it.
    pub direction: Option<MergeDirection>,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            prompt_provider: Box::new(InteractiveMergePromptProvider),
            keep_worktree: false,
            direction: None,
        }
    }
}

pub fn execute(project_dir: &Path, module: Option<String>, options: MergeOptions) -> Result<()> {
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
    ui::info(format!("Starting merge workflow for: {:?}", git_path));

    // Phase 1: Pre-flight checks
    ui::info("Performing pre-flight checks...");
    git.fetch_all()?;
    let primary_branch = git.get_primary_branch()?;
    let branches = git.list_release_branches()?;

    if branches.is_empty() {
        return Err(anyhow!("No release branches found to merge."));
    }

    let release_branch = options.prompt_provider.select_release_branch(branches)?;

    // Update branches
    ui::info(format!(
        "Updating branches {} and {}...",
        release_branch, primary_branch
    ));
    git.update_branch(&release_branch)?;
    git.update_branch(&primary_branch)?;

    let direction = match options.direction {
        Some(d) => d,
        None => options
            .prompt_provider
            .select_direction(&primary_branch, &release_branch)?,
    };

    // Commits travel from `source` to `target`; `merge_branch` is cut from the target and
    // becomes the PR source.
    let (source_branch, target_branch, merge_branch) = match direction {
        MergeDirection::Up => (
            release_branch.clone(),
            primary_branch.clone(),
            format!("{}-merge", release_branch),
        ),
        MergeDirection::Down => (
            primary_branch.clone(),
            release_branch.clone(),
            format!("{}-into-{}", primary_branch, release_branch),
        ),
    };
    ui::info(format!("Merge branch: {}", merge_branch));

    // Check if merge branch already exists natively
    if git.has_branch(&merge_branch)? {
        return Err(anyhow!(
            "Merge branch '{}' already exists! Please resolve this before proceeding.",
            merge_branch
        ));
    }

    // Pick the commits before creating the merge branch or any worktree, so a cancel or a
    // refused selection (unattended `--down` without `--commits` lists the candidates and
    // fails) leaves nothing behind and the same command can simply be run again.
    let commits = match direction {
        MergeDirection::Up => git.get_commits_between(&primary_branch, &release_branch)?,
        MergeDirection::Down => git.get_backport_candidates(&release_branch, &primary_branch)?,
    };

    if commits.is_empty() {
        ui::info("No new commits found to merge.");
        return Ok(());
    }

    let commits = match direction {
        MergeDirection::Up => {
            ui::info(format!(
                "Found {} commits to cherry-pick into {}:",
                commits.len(),
                merge_branch
            ));
            for (hash, summary) in &commits {
                ui::info(format!("  • {} - {}", &hash[..8], summary));
            }

            if !options.prompt_provider.confirm_cherry_pick(commits.len())? {
                ui::info("Merge cancelled.");
                return Ok(());
            }
            commits
        }
        MergeDirection::Down => {
            ui::info(format!(
                "Found {} commits on {} that {} does not have yet.",
                commits.len(),
                source_branch,
                target_branch
            ));
            let picked = options.prompt_provider.select_commits(&commits)?;
            if picked.is_empty() {
                ui::info("Merge cancelled.");
                return Ok(());
            }
            commits
                .into_iter()
                .filter(|(hash, _)| picked.contains(hash))
                .collect()
        }
    };

    // Set up worktree paths
    let worktree_base = if let Some(m) = &selected_module {
        project_dir.join("releases/vendor").join(m)
    } else {
        project_dir.join("releases")
    };

    let merge_wt_path = worktree_base.join(&merge_branch);

    std::fs::create_dir_all(&worktree_base)?;

    let mode = if options.keep_worktree {
        CleanupMode::Keep
    } else {
        CleanupMode::Always
    };

    // Release worktree, only when merging up. Going down the source is the primary
    // branch, which is usually checked out in the main repo and can't get a worktree.
    let _release_cleanup = if direction == MergeDirection::Up {
        ui::info("Creating separate worktrees for source and merge branches...");
        let release_wt_path = worktree_base.join(&release_branch);
        git.create_worktree(&release_branch, &release_wt_path, Some(&release_branch))?;
        Some(WorktreeCleanup::new(&git_path, release_wt_path, mode))
    } else {
        ui::info("Creating worktree for the merge branch...");
        None
    };

    // Deletes the local merge branch if we leave early. Declared before the worktree guard
    // so it drops after it: git refuses to delete a branch still checked out in a worktree.
    let mut merge_branch_cleanup = BranchCleanup {
        git: &git,
        branch: &merge_branch,
        active: mode == CleanupMode::Always,
    };

    // Merge worktree (created from the target branch)
    git.create_worktree(
        &merge_branch,
        &merge_wt_path,
        Some(&format!("origin/{}", target_branch)),
    )?;
    let mut _merge_cleanup = WorktreeCleanup::new(&git_path, merge_wt_path.clone(), mode);

    let merge_wt_git = GitService::open(&merge_wt_path)?;

    cherry_pick_commits(&merge_wt_path, &commits, options.prompt_provider.as_ref())?;

    ui::success(format!(
        "Successfully prepared merge branch: {}",
        merge_branch
    ));

    if options.prompt_provider.confirm_push(&merge_branch)? {
        ui::info(format!(
            "Pushing merge branch {} to remote repository...",
            merge_branch
        ));

        if let Err(e) = merge_wt_git.push_branch(&merge_branch) {
            ui::critical(format!(
                "Failed to push merge branch to remote repository: {}",
                e
            ));
            ui::info("The local merge branch has been preserved for manual investigation:");
            ui::info(format!("  - Merge branch: {}", merge_branch));
            ui::info(format!("  - Worktree location: {:?}", merge_wt_path));

            // Cancel cleanup for merge worktree so user can investigate
            _merge_cleanup.cancel();
            merge_branch_cleanup.active = false;
            return Err(anyhow!("Failed to push merge branch to remote."));
        } else {
            ui::success(format!(
                "Successfully pushed merge branch {} to remote repository",
                merge_branch
            ));
            ui::info("=== Merge Request Information ===");
            ui::info(format!(
                "Merge branch '{}' has been created and pushed to remote repository",
                merge_branch
            ));
            ui::info(format!("Source branch: {}", merge_branch));
            ui::info(format!("Target branch: {}", target_branch));
            ui::info("\nNext steps:");
            ui::info("1. Go to your Git hosting service web interface");
            ui::info(format!(
                "2. Create a merge/pull request from '{}' to '{}'",
                merge_branch, target_branch
            ));
            ui::info("3. Review the changes and merge when ready");

            // Cleanup on success: worktrees and local merge branch
            // _release_cleanup and merge_cleanup will remove worktrees on drop
            // We also need to remove the local branch from the main repo
            let _ = git.delete_branch(&merge_branch);
        }
    } else {
        ui::info("Push cancelled. Local merge branch preserved:");
        ui::info(format!("  - Merge branch: {}", merge_branch));
        ui::info(format!("  - Worktree location: {:?}", merge_wt_path));
        _merge_cleanup.cancel();
        merge_branch_cleanup.active = false;
    }

    Ok(())
}

/// Deletes a local branch on drop unless deactivated.
struct BranchCleanup<'a> {
    git: &'a GitService,
    branch: &'a str,
    active: bool,
}

impl Drop for BranchCleanup<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.git.delete_branch(self.branch);
        }
    }
}

/// Cherry-picks `commits` in order into the worktree at `merge_wt_path`, letting the user
/// resolve each conflict interactively (merge tool / resolved / abort).
fn cherry_pick_commits(
    merge_wt_path: &Path,
    commits: &[(String, String)],
    prompts: &dyn MergePromptProvider,
) -> Result<()> {
    for (hash, summary) in commits {
        ui::info(format!("Cherry-picking {} - {}...", &hash[..8], summary));

        // Cherry-pick natively if possible, but for interactive conflict resolution,
        // using Command on the worktree is safer and easier.
        let status = Command::new("git")
            .arg("-C")
            .arg(merge_wt_path)
            .arg("cherry-pick")
            .arg(hash)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;

        if !status.success() {
            ui::critical(format!(
                "Cherry-pick failed for commit {}. Conflict detected.",
                &hash[..8]
            ));

            loop {
                let choice = prompts.select_conflict_resolution()?;

                match choice.as_str() {
                    "Start merge tool" => {
                        let _ = Command::new("git")
                            .arg("-C")
                            .arg(merge_wt_path)
                            .arg("mergetool")
                            .stdin(Stdio::inherit())
                            .stdout(Stdio::inherit())
                            .stderr(Stdio::inherit())
                            .status();
                    }
                    "I have resolved it" => {
                        // Check if conflicts still exist
                        let output = Command::new("git")
                            .arg("-C")
                            .arg(merge_wt_path)
                            .arg("status")
                            .arg("--porcelain")
                            .output()?;
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        if stdout.contains("UU") || stdout.contains("AA") || stdout.contains("DD") {
                            ui::warning("Conflicts still exist in the following files:");
                            for line in stdout.lines() {
                                if line.starts_with("UU")
                                    || line.starts_with("AA")
                                    || line.starts_with("DD")
                                {
                                    ui::info(format!("  • {}", &line[3..]));
                                }
                            }
                            continue;
                        }

                        // Commit the resolution
                        let continue_status = Command::new("git")
                            .arg("-C")
                            .arg(merge_wt_path)
                            .arg("cherry-pick")
                            .arg("--continue")
                            .env("GIT_EDITOR", "true")
                            .stdin(Stdio::inherit())
                            .stdout(Stdio::inherit())
                            .stderr(Stdio::inherit())
                            .status()?;

                        if !continue_status.success() {
                            ui::critical(
                                "cherry-pick --continue failed. You may still have unresolved conflicts.",
                            );
                            continue;
                        }
                        break;
                    }
                    _ => {
                        let _ = Command::new("git")
                            .arg("-C")
                            .arg(merge_wt_path)
                            .arg("cherry-pick")
                            .arg("--abort")
                            .status();
                        return Err(anyhow!("Merge aborted by user due to conflicts."));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates() -> Vec<(String, String)> {
        vec![
            ("aaaa1111bbbb".to_string(), "first".to_string()),
            ("aaaa2222cccc".to_string(), "second".to_string()),
            ("dddd3333eeee".to_string(), "third".to_string()),
        ]
    }

    fn wanted(prefixes: &[&str]) -> Vec<String> {
        prefixes.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn commits_come_back_oldest_first_whatever_the_order_given() {
        let picked = match_commits(&candidates(), &wanted(&["dddd3333", "aaaa1111"])).unwrap();
        assert_eq!(picked, vec!["aaaa1111bbbb", "dddd3333eeee"]);
    }

    #[test]
    fn ambiguous_unknown_and_short_prefixes_are_refused() {
        assert!(
            match_commits(&candidates(), &wanted(&["aaaa"]))
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        let unknown = match_commits(&candidates(), &wanted(&["ffff0000"])).unwrap_err();
        assert!(unknown.to_string().contains("third"));
        assert!(match_commits(&candidates(), &wanted(&["aa"])).is_err());
    }

    #[test]
    fn unattended_merge_never_guesses() {
        let provider = FlagMergePromptProvider {
            branch: None,
            commits: None,
            yes: true,
            no_push: false,
        };
        assert_eq!(provider.select_module(vec![]).unwrap(), MAIN_PROJECT);
        assert_eq!(
            provider
                .select_release_branch(vec!["2.8.x".to_string()])
                .unwrap(),
            "2.8.x"
        );
        assert!(
            provider
                .select_release_branch(vec!["2.7.x".to_string(), "2.8.x".to_string()])
                .is_err()
        );
        assert!(provider.select_direction("main", "2.8.x").is_err());
        assert!(provider.select_commits(&candidates()).is_err());
        assert!(provider.confirm_cherry_pick(3).unwrap());
        assert_eq!(provider.select_conflict_resolution().unwrap(), "Abort");
        assert!(provider.confirm_push("x").unwrap());
    }

    #[test]
    fn no_push_wins_over_yes() {
        let provider = FlagMergePromptProvider {
            branch: Some("2.8.x".to_string()),
            commits: None,
            yes: true,
            no_push: true,
        };
        assert!(!provider.confirm_push("x").unwrap());
    }
}
