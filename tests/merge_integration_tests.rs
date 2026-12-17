mod common;

use anyhow::Result;
use common::TestRepo;
use docker_control::commands::merge::{MergeDirection, MergeOptions, MergePromptProvider, execute};
use std::process::Command;

struct MockMergePromptProvider {
    module: Option<String>,
    release_branch: String,
    confirm_cherry_pick: bool,
    conflict_resolution: String,
    confirm_push: bool,
    /// Summaries to pick when backporting.
    select_summaries: Vec<String>,
    /// Summaries that must not be offered when backporting.
    not_offered: Vec<String>,
}

impl MergePromptProvider for MockMergePromptProvider {
    fn select_module(&self, _modules: Vec<String>) -> Result<String> {
        Ok(self
            .module
            .clone()
            .unwrap_or_else(|| "Main Project".to_string()))
    }
    fn select_release_branch(&self, _branches: Vec<String>) -> Result<String> {
        Ok(self.release_branch.clone())
    }
    fn select_direction(&self, _primary: &str, _release: &str) -> Result<MergeDirection> {
        panic!("direction is passed through MergeOptions in these tests")
    }
    fn select_commits(&self, commits: &[(String, String)]) -> Result<Vec<String>> {
        for (_, summary) in commits {
            assert!(
                !self.not_offered.contains(summary),
                "{summary:?} should not be offered"
            );
        }
        Ok(commits
            .iter()
            .filter(|(_, summary)| self.select_summaries.contains(summary))
            .map(|(hash, _)| hash.clone())
            .collect())
    }
    fn confirm_cherry_pick(&self, _count: usize) -> Result<bool> {
        Ok(self.confirm_cherry_pick)
    }
    fn select_conflict_resolution(&self) -> Result<String> {
        Ok(self.conflict_resolution.clone())
    }
    fn confirm_push(&self, _branch: &str) -> Result<bool> {
        Ok(self.confirm_push)
    }
}

#[test]
fn test_successful_merge() -> Result<()> {
    let repo = TestRepo::new("merge_success")?;
    repo.setup_basic_project()?;

    let htdocs = repo.root.join("htdocs");

    // Create release branch and add commits
    TestRepo::git_run(&htdocs, &["checkout", "-b", "1.0.x"])?;
    repo.write_file("htdocs/feature1.txt", "content1")?;
    repo.commit_all("feat: feature 1")?;
    repo.write_file("htdocs/feature2.txt", "content2")?;
    repo.commit_all("feat: feature 2")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;

    // Go back to main
    TestRepo::git_run(&htdocs, &["checkout", "main"])?;

    let options = MergeOptions {
        prompt_provider: Box::new(MockMergePromptProvider {
            module: None,
            release_branch: "1.0.x".to_string(),
            confirm_cherry_pick: true,
            conflict_resolution: "Abort".to_string(),
            confirm_push: true,
            select_summaries: vec![],
            not_offered: vec![],
        }),
        keep_worktree: true,
        direction: Some(MergeDirection::Up),
    };

    execute(&repo.root, None, options)?;

    // Verify branch was created and pushed to origin
    let remote_branches = repo_list_remote_branches(&htdocs)?;
    assert!(remote_branches.contains(&"origin/1.0.x-merge".to_string()));

    // Verify commits were cherry-picked (should have 2 commits ahead of origin/main on the merge branch)
    // We can't easily check local branch because it's deleted after push in the command logic
    // but we can check the remote origin.

    Ok(())
}

#[test]
fn test_merge_vendor_module() -> Result<()> {
    let repo = TestRepo::new("merge_vendor")?;
    repo.setup_basic_project()?;

    // Setup vendor module
    let temp_parent = repo.root.parent().unwrap();
    let vendor_origin = temp_parent.join("vendor_origin.git");
    std::fs::create_dir_all(&vendor_origin)?;
    TestRepo::git_run(&vendor_origin, &["init", "--bare", "--initial-branch=main"])?;

    let vendor_path = repo.root.join("htdocs/vendor/test/module");
    std::fs::create_dir_all(&vendor_path)?;
    TestRepo::git_run(&vendor_path, &["init", "--initial-branch=main"])?;
    TestRepo::git_run(&vendor_path, &["config", "user.email", "test@example.com"])?;
    TestRepo::git_run(&vendor_path, &["config", "user.name", "Test User"])?;
    TestRepo::git_run(
        &vendor_path,
        &["remote", "add", "origin", &vendor_origin.to_string_lossy()],
    )?;

    std::fs::write(
        vendor_path.join("composer.json"),
        r#"{"name": "test/module", "version": "1.0.0"}"#,
    )?;
    TestRepo::git_run(&vendor_path, &["add", "."])?;
    TestRepo::git_run(&vendor_path, &["commit", "-m", "Initial vendor commit"])?;
    TestRepo::git_run(&vendor_path, &["push", "origin", "main"])?;

    // Create release branch in vendor
    TestRepo::git_run(&vendor_path, &["checkout", "-b", "1.0.x"])?;
    std::fs::write(vendor_path.join("fix.txt"), "fixed")?;
    TestRepo::git_run(&vendor_path, &["add", "."])?;
    TestRepo::git_run(&vendor_path, &["commit", "-m", "fix: vendor fix"])?;
    TestRepo::git_run(&vendor_path, &["push", "origin", "1.0.x"])?;
    TestRepo::git_run(&vendor_path, &["checkout", "main"])?;

    let options = MergeOptions {
        prompt_provider: Box::new(MockMergePromptProvider {
            module: Some("test/module".to_string()),
            release_branch: "1.0.x".to_string(),
            confirm_cherry_pick: true,
            conflict_resolution: "Abort".to_string(),
            confirm_push: true,
            select_summaries: vec![],
            not_offered: vec![],
        }),
        keep_worktree: true,
        direction: Some(MergeDirection::Up),
    };

    execute(&repo.root, Some("test/module".to_string()), options)?;

    let remote_branches = repo_list_remote_branches(&vendor_path)?;
    assert!(remote_branches.contains(&"origin/1.0.x-merge".to_string()));

    Ok(())
}

#[test]
fn test_merge_down() -> Result<()> {
    let repo = TestRepo::new("merge_down")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    // Release branch cut from main
    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;

    // main moves on: a fix, a feature, a release commit
    repo.write_file("htdocs/fix.txt", "fixed")?;
    repo.commit_all("fix: a")?;
    repo.write_file("htdocs/feature.txt", "feature")?;
    repo.commit_all("feat: b")?;
    repo.write_file("htdocs/version.txt", "1.1.0")?;
    repo.commit_all("release: 1.1.0")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main"])?;

    let options = MergeOptions {
        prompt_provider: Box::new(MockMergePromptProvider {
            module: None,
            release_branch: "1.0.x".to_string(),
            confirm_cherry_pick: true,
            conflict_resolution: "Abort".to_string(),
            confirm_push: true,
            select_summaries: vec!["fix: a".to_string()],
            not_offered: vec!["release: 1.1.0".to_string()],
        }),
        keep_worktree: true,
        direction: Some(MergeDirection::Down),
    };

    execute(&repo.root, None, options)?;

    let remote_branches = repo_list_remote_branches(&htdocs)?;
    assert!(remote_branches.contains(&"origin/main-into-1.0.x".to_string()));

    let log = log_summaries(&htdocs, "origin/1.0.x..origin/main-into-1.0.x")?;
    assert_eq!(log, vec!["fix: a".to_string()]);

    Ok(())
}

#[test]
fn test_merge_down_skips_already_backported_and_merge_commits() -> Result<()> {
    let repo = TestRepo::new("merge_down_skip")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;

    // A fix on main that was already cherry-picked onto 1.0.x by hand
    repo.write_file("htdocs/fix.txt", "fixed")?;
    repo.commit_all("fix: already there")?;
    TestRepo::git_run(&htdocs, &["checkout", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["cherry-pick", "main"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;

    // A merged side branch on main: the merge commit itself must not be offered
    TestRepo::git_run(&htdocs, &["checkout", "-b", "side", "main"])?;
    repo.write_file("htdocs/side.txt", "side")?;
    repo.commit_all("feat: side")?;
    TestRepo::git_run(&htdocs, &["checkout", "main"])?;
    TestRepo::git_run(&htdocs, &["merge", "--no-ff", "-m", "Merge side", "side"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main"])?;

    let options = MergeOptions {
        prompt_provider: Box::new(MockMergePromptProvider {
            module: None,
            release_branch: "1.0.x".to_string(),
            confirm_cherry_pick: true,
            conflict_resolution: "Abort".to_string(),
            confirm_push: true,
            select_summaries: vec!["feat: side".to_string()],
            not_offered: vec!["fix: already there".to_string(), "Merge side".to_string()],
        }),
        keep_worktree: true,
        direction: Some(MergeDirection::Down),
    };

    execute(&repo.root, None, options)?;

    let log = log_summaries(&htdocs, "origin/1.0.x..origin/main-into-1.0.x")?;
    assert_eq!(log, vec!["feat: side".to_string()]);

    Ok(())
}

fn log_summaries(path: &std::path::Path, range: &str) -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(["log", "--format=%s", range])
        .current_dir(path)
        .output()?;
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(|s| s.to_string())
        .collect())
}

fn repo_list_remote_branches(path: &std::path::Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(["branch", "-r", "--format=%(refname:short)"])
        .current_dir(path)
        .output()?;

    let branches = String::from_utf8(output.stdout)?
        .lines()
        .map(|s| s.to_string())
        .collect();
    Ok(branches)
}

/// A merge that fails after creating its branch (here: a cherry-pick conflict, aborted)
/// must not leave the branch behind, or running it again stops at "already exists".
#[test]
fn test_failed_merge_down_can_be_retried() -> Result<()> {
    let repo = TestRepo::new("merge_down_retry")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    TestRepo::git_run(&htdocs, &["checkout", "-b", "1.0.x"])?;
    repo.write_file("htdocs/shared.txt", "release")?;
    repo.commit_all("release side")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["checkout", "main"])?;

    repo.write_file("htdocs/shared.txt", "main")?;
    repo.commit_all("fix: conflicting")?;
    repo.write_file("htdocs/clean.txt", "clean")?;
    repo.commit_all("fix: clean")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main"])?;

    let options = |pick: &str| MergeOptions {
        prompt_provider: Box::new(MockMergePromptProvider {
            module: None,
            release_branch: "1.0.x".to_string(),
            confirm_cherry_pick: true,
            conflict_resolution: "Abort".to_string(),
            confirm_push: true,
            select_summaries: vec![pick.to_string()],
            not_offered: vec![],
        }),
        keep_worktree: false,
        direction: Some(MergeDirection::Down),
    };

    assert!(execute(&repo.root, None, options("fix: conflicting")).is_err());
    let branches = Command::new("git")
        .args(["branch", "--list", "main-into-1.0.x"])
        .current_dir(&htdocs)
        .output()?;
    assert!(
        String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
        "the failed merge left its branch behind"
    );

    execute(&repo.root, None, options("fix: clean"))?;
    let log = log_summaries(&htdocs, "origin/1.0.x..origin/main-into-1.0.x")?;
    assert_eq!(log, vec!["fix: clean".to_string()]);

    Ok(())
}
