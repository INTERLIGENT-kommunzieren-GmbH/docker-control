mod common;

use anyhow::Result;
use common::TestRepo;
use docker_control::commands::release::{PromptProvider, ReleaseOptions, execute};
use docker_control::git::GitService;
use std::fs;

struct MockPromptProvider {
    breaking: bool,
    feature: bool,
    patch_branch: Option<String>,
    module: Option<String>,
}

impl PromptProvider for MockPromptProvider {
    fn confirm_breaking_change(&self) -> Result<bool> {
        Ok(self.breaking)
    }
    fn confirm_new_feature(&self) -> Result<bool> {
        Ok(self.feature)
    }
    fn select_patch_branch(&self, _branches: Vec<String>) -> Result<String> {
        Ok(self
            .patch_branch
            .clone()
            .unwrap_or_else(|| "1.0.x".to_string()))
    }
    fn select_module(&self, _modules: Vec<String>) -> Result<String> {
        Ok(self
            .module
            .clone()
            .unwrap_or_else(|| "Main Project".to_string()))
    }
}

#[test]
fn test_initial_release_with_changelog() -> Result<()> {
    let repo = TestRepo::new("initial")?;
    repo.setup_basic_project()?;

    let options = ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: false,
            feature: false,
            patch_branch: None,
            module: None,
        }),
        skip_composer: true,
        keep_worktree: true,
    };

    execute(&repo.root, None, options)?;

    // Verify changelog
    let changelog_content = fs::read_to_string(repo.root.join("releases/1.0.x/CHANGELOG.md"))?;
    assert!(changelog_content.contains("## Release 1.0.x"));
    assert!(changelog_content.contains("Initial commit"));

    Ok(())
}

#[test]
fn test_major_release_with_changelog() -> Result<()> {
    let repo = TestRepo::new("major")?;
    repo.setup_basic_project()?;

    // Create initial release branch and push it to origin
    let htdocs = repo.root.join("htdocs");
    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;

    // Add a breaking change commit
    repo.write_file("htdocs/breaking.txt", "breaking")?;
    repo.commit_all("feat!: breaking change")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main"])?;

    let options = ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: true,
            feature: false,
            patch_branch: None,
            module: None,
        }),
        skip_composer: true,
        keep_worktree: true,
    };

    execute(&repo.root, None, options)?;

    let changelog_content = fs::read_to_string(repo.root.join("releases/2.0.x/CHANGELOG.md"))?;
    assert!(changelog_content.contains("## Release 2.0.x"));
    assert!(changelog_content.contains("feat!: breaking change"));

    Ok(())
}

#[test]
fn test_minor_release_with_changelog() -> Result<()> {
    let repo = TestRepo::new("minor")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;

    // Add a feature commit
    repo.write_file("htdocs/feature.txt", "feature")?;
    repo.commit_all("feat: new feature")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main"])?;

    let options = ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: false,
            feature: true,
            patch_branch: None,
            module: None,
        }),
        skip_composer: true,
        keep_worktree: true,
    };

    execute(&repo.root, None, options)?;

    let changelog_content = fs::read_to_string(repo.root.join("releases/1.1.x/CHANGELOG.md"))?;
    assert!(changelog_content.contains("## Release 1.1.x"));
    assert!(changelog_content.contains("feat: new feature"));

    Ok(())
}

#[test]
fn test_patch_release_with_changelog() -> Result<()> {
    let repo = TestRepo::new("patch")?;
    repo.setup_basic_project()?;

    // Setup existing release branch and a tag
    let htdocs = repo.root.join("htdocs");
    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["tag", "1.0.0"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x", "--tags"])?;

    // Add a fix commit to the release branch
    TestRepo::git_run(&htdocs, &["checkout", "1.0.x"])?;
    repo.write_file("htdocs/fix.txt", "fix")?;
    repo.commit_all("fix: patch fix")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["checkout", "main"])?;

    let options = ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: false,
            feature: false,
            patch_branch: Some("1.0.x".to_string()),
            module: None,
        }),
        skip_composer: true,
        keep_worktree: true,
    };

    execute(&repo.root, None, options)?;

    // Patch doesn't create a new directory, it creates a tag on the branch worktree
    let changelog_content = fs::read_to_string(repo.root.join("releases/1.0.x/CHANGELOG.md"))?;
    assert!(changelog_content.contains("## Release 1.0.1"));
    assert!(changelog_content.contains("fix: patch fix"));

    Ok(())
}

fn mock_options(patch_branch: Option<&str>) -> ReleaseOptions {
    ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: false,
            feature: false,
            patch_branch: patch_branch.map(String::from),
            module: None,
        }),
        skip_composer: true,
        keep_worktree: false,
    }
}

fn git_status(path: &std::path::Path) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(path)
        .output()?;
    Ok(String::from_utf8(output.stdout)?)
}

/// Pushes a commit to origin/main from a second clone, so the local main is behind.
fn push_from_another_clone(repo: &TestRepo) -> Result<()> {
    let temp_parent = repo.root.parent().unwrap();
    let origin = temp_parent.join("origin.git");
    let other = temp_parent.join("other");
    TestRepo::git_run(
        temp_parent,
        &["clone", &origin.to_string_lossy(), &other.to_string_lossy()],
    )?;
    fs::write(other.join("ahead.txt"), "ahead")?;
    TestRepo::git_run(&other, &["add", "."])?;
    TestRepo::git_run(
        &other,
        &[
            "-c",
            "user.name=Other",
            "-c",
            "user.email=other@example.com",
            "commit",
            "-m",
            "ahead",
        ],
    )?;
    TestRepo::git_run(&other, &["push", "origin", "main"])?;
    Ok(())
}

#[test]
fn test_release_fast_forwards_a_checked_out_main_without_staging_anything() -> Result<()> {
    let repo = TestRepo::new("ff-main")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    push_from_another_clone(&repo)?;

    execute(&repo.root, None, mock_options(None))?;

    // Previously only the ref moved, which left `D  ahead.txt` staged on main.
    assert_eq!(git_status(&htdocs)?, "");
    assert_eq!(fs::read_to_string(htdocs.join("ahead.txt"))?, "ahead");

    Ok(())
}

#[test]
fn test_release_refuses_to_overwrite_local_changes_on_main() -> Result<()> {
    let repo = TestRepo::new("dirty-main")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    push_from_another_clone(&repo)?;
    fs::write(htdocs.join("ahead.txt"), "mine")?;

    assert!(execute(&repo.root, None, mock_options(None)).is_err());
    assert_eq!(fs::read_to_string(htdocs.join("ahead.txt"))?, "mine");

    Ok(())
}

#[test]
fn test_patch_release_of_a_branch_that_exists_only_on_origin() -> Result<()> {
    let repo = TestRepo::new("remote-only")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    TestRepo::git_run(&htdocs, &["branch", "1.0.x"])?;
    TestRepo::git_run(&htdocs, &["tag", "1.0.0"])?;
    TestRepo::git_run(&htdocs, &["push", "origin", "1.0.x", "--tags"])?;
    TestRepo::git_run(&htdocs, &["branch", "-D", "1.0.x"])?;

    execute(&repo.root, None, mock_options(Some("1.0.x")))?;

    assert_eq!(git_status(&htdocs)?, "");
    let tags = std::process::Command::new("git")
        .args(["tag", "--list", "1.0.1"])
        .current_dir(&htdocs)
        .output()?;
    assert_eq!(String::from_utf8(tags.stdout)?.trim(), "1.0.1");

    Ok(())
}

fn git_output(path: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(path)
        .output()?;
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn test_release_commits_the_changelog_with_the_version() -> Result<()> {
    let repo = TestRepo::new("changelog-commit")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    execute(&repo.root, None, mock_options(None))?;

    // The worktree is gone, so the changelog must be in the pushed branch.
    let changelog = git_output(&htdocs, &["show", "origin/1.0.x:CHANGELOG.md"])?;
    assert!(changelog.contains("## Release 1.0.x"));
    assert!(changelog.contains("Initial commit"));
    let files = git_output(
        &htdocs,
        &["show", "--name-only", "--format=", "origin/1.0.x"],
    )?;
    assert!(files.contains("CHANGELOG.md"));

    Ok(())
}

#[test]
fn test_patch_changelog_leaves_out_release_commits() -> Result<()> {
    let repo = TestRepo::new("changelog-patch")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    execute(&repo.root, None, mock_options(None))?;
    execute(&repo.root, None, mock_options(Some("1.0.x")))?;

    let changelog = git_output(&htdocs, &["show", "1.0.0:CHANGELOG.md"])?;
    assert!(changelog.contains("## Release 1.0.0"));
    assert!(!changelog.contains("* release:"), "{changelog}");
    // The previous branch release section is kept below the new one.
    assert!(changelog.contains("## Release 1.0.x"));

    Ok(())
}

/// Commits a fix to `branch` from a separate clone and pushes it, like a teammate would.
fn push_fix_to(repo: &TestRepo, branch: &str, message: &str) -> Result<()> {
    let temp_parent = repo.root.parent().unwrap();
    let origin = temp_parent.join("origin.git");
    let other = temp_parent.join(format!("fix-{}", message.replace(' ', "-")));
    TestRepo::git_run(
        temp_parent,
        &[
            "clone",
            "-b",
            branch,
            &origin.to_string_lossy(),
            &other.to_string_lossy(),
        ],
    )?;
    fs::write(
        other.join(format!("{}.txt", message.replace(' ', "-"))),
        message,
    )?;
    TestRepo::git_run(&other, &["add", "."])?;
    TestRepo::git_run(
        &other,
        &[
            "-c",
            "user.name=Other",
            "-c",
            "user.email=other@example.com",
            "commit",
            "-m",
            message,
        ],
    )?;
    TestRepo::git_run(&other, &["push", "origin", branch])?;
    Ok(())
}

#[test]
fn test_patch_changelogs_build_on_each_other() -> Result<()> {
    let repo = TestRepo::new("changelog-chain")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");

    execute(&repo.root, None, mock_options(None))?;
    push_fix_to(&repo, "1.0.x", "first fix")?;
    execute(&repo.root, None, mock_options(Some("1.0.x")))?;
    push_fix_to(&repo, "1.0.x", "second fix")?;
    execute(&repo.root, None, mock_options(Some("1.0.x")))?;

    // The branch on origin carries the release commit of the last patch.
    assert_eq!(
        git_output(&htdocs, &["rev-parse", "origin/1.0.x"])?,
        git_output(&htdocs, &["rev-parse", "1.0.1^{commit}"])?
    );

    let changelog = git_output(&htdocs, &["show", "1.0.1:CHANGELOG.md"])?;
    let sections: Vec<&str> = changelog
        .lines()
        .filter(|l| l.starts_with("## Release"))
        .collect();
    assert_eq!(
        sections,
        ["## Release 1.0.1", "## Release 1.0.0", "## Release 1.0.x"],
        "{changelog}"
    );
    // Each fix is listed once, under the release that shipped it.
    let (newest, older) = changelog.split_once("## Release 1.0.0").unwrap();
    assert!(
        newest.contains("second fix") && !newest.contains("first fix"),
        "{changelog}"
    );
    assert!(
        older.contains("first fix") && !older.contains("second fix"),
        "{changelog}"
    );

    Ok(())
}

#[test]
fn test_first_patch_changelog_ignores_an_old_tag_from_before_the_branch() -> Result<()> {
    let repo = TestRepo::new("changelog-old-tag")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    // A `1.0.0` tag from before release branches were used, as in older projects.
    TestRepo::git_run(&htdocs, &["tag", "1.0.0"])?;
    repo.write_file("htdocs/feature.txt", "feature")?;
    repo.commit_all("Feature before the branch")?;
    TestRepo::git_run(&htdocs, &["push", "origin", "main", "1.0.0"])?;

    execute(&repo.root, None, mock_options(None))?;
    push_fix_to(&repo, "1.0.x", "the fix")?;
    execute(&repo.root, None, mock_options(Some("1.0.x")))?;

    let changelog = git_output(&htdocs, &["show", "1.0.1:CHANGELOG.md"])?;
    let (newest, branch) = changelog.split_once("## Release 1.0.x").unwrap();
    assert!(newest.contains("the fix"), "{changelog}");
    assert!(!newest.contains("Feature before the branch"), "{changelog}");
    assert!(branch.contains("Feature before the branch"), "{changelog}");

    Ok(())
}

#[test]
fn test_push_branch_fails_when_origin_rejects_it() -> Result<()> {
    let repo = TestRepo::new("push-rejected")?;
    repo.setup_basic_project()?;
    let htdocs = repo.root.join("htdocs");
    push_from_another_clone(&repo)?;
    // Local main now diverges from origin/main, so the push is not a fast-forward.
    repo.write_file("htdocs/local.txt", "local")?;
    repo.commit_all("Local change")?;

    assert!(GitService::open(&htdocs)?.push_branch("main").is_err());

    Ok(())
}

#[test]
fn test_vendor_module_release() -> Result<()> {
    let repo = TestRepo::new("vendor")?;
    repo.setup_basic_project()?;

    // Setup a vendor module with its own origin
    let temp_parent = repo.root.parent().unwrap();
    let vendor_origin = temp_parent.join("vendor_origin.git");
    fs::create_dir_all(&vendor_origin)?;
    TestRepo::git_run(&vendor_origin, &["init", "--bare", "--initial-branch=main"])?;

    let vendor_path = repo.root.join("htdocs/vendor/test/module");
    fs::create_dir_all(&vendor_path)?;
    TestRepo::git_run(&vendor_path, &["init", "--initial-branch=main"])?;
    TestRepo::git_run(&vendor_path, &["config", "user.email", "test@example.com"])?;
    TestRepo::git_run(&vendor_path, &["config", "user.name", "Test User"])?;
    TestRepo::git_run(
        &vendor_path,
        &["remote", "add", "origin", &vendor_origin.to_string_lossy()],
    )?;

    fs::write(
        vendor_path.join("composer.json"),
        r#"{"name": "test/module", "version": "1.0.0"}"#,
    )?;
    TestRepo::git_run(&vendor_path, &["add", "."])?;
    TestRepo::git_run(&vendor_path, &["commit", "-m", "Initial vendor commit"])?;
    TestRepo::git_run(&vendor_path, &["push", "origin", "main"])?;

    let options = ReleaseOptions {
        prompt_provider: Box::new(MockPromptProvider {
            breaking: false,
            feature: false,
            patch_branch: None,
            module: Some("test/module".to_string()),
        }),
        skip_composer: true,
        keep_worktree: true,
    };

    execute(&repo.root, Some("test/module".to_string()), options)?;

    // Verify branch was created in vendor repo
    let branches = repo_list_branches(&vendor_path)?;
    assert!(branches.contains(&"1.0.x".to_string()));

    Ok(())
}

fn repo_list_branches(path: &std::path::Path) -> Result<Vec<String>> {
    let output = std::process::Command::new("git")
        .args(["branch", "--format=%(refname:short)"])
        .current_dir(path)
        .output()?;

    let branches = String::from_utf8(output.stdout)?
        .lines()
        .map(|s| s.to_string())
        .collect();
    Ok(branches)
}
