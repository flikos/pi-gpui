//! Worktrees for new chats: a chat can start in its own `git worktree` on a
//! new `pi-gpui/<slug>` branch, so its changes stay apart from the project's
//! checkout. They live in the app data folder under `worktrees/<repo>/<slug>`.
//! Everything here blocks; run it in the background.

use std::path::{Path, PathBuf};

use crate::diff::{GitError, git};

fn worktrees_directory() -> Option<PathBuf> {
    Some(crate::sessions::app_data_directory()?.join("worktrees"))
}

/// Whether `path` is a worktree pi-gpui made.
pub fn is_managed(path: &Path) -> bool {
    worktrees_directory().is_some_and(|root| path.starts_with(&root) && path != root)
}

/// A short branch-safe name from the first words of a prompt.
pub fn slug(prompt: &str) -> String {
    let mut slug = String::new();
    for word in prompt
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(5)
    {
        if slug.len() + word.len() + 1 > 40 {
            if slug.is_empty() {
                slug = word[..40.min(word.len())].to_ascii_lowercase();
            }
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    if slug.is_empty() {
        "chat".to_string()
    } else {
        slug
    }
}

/// `git worktree add -b pi-gpui/<slug> <worktrees>/<repo>/<slug> HEAD`, with a
/// number added when the name is taken. Returns the new worktree's folder.
pub fn create(workspace: &Path, prompt: &str) -> Result<PathBuf, String> {
    // The main checkout, not a worktree of it: a worktree made from a worktree
    // would land in `worktrees/<slug>/` instead of beside its siblings.
    let common = git(
        workspace,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(GitError::message)?;
    let common = PathBuf::from(common.trim());
    let root = common.parent().ok_or("no main checkout")?.to_path_buf();
    let repo = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let parent = worktrees_directory()
        .ok_or("no app data folder")?
        .join(repo);
    std::fs::create_dir_all(&parent).map_err(|error| error.to_string())?;
    let base = slug(prompt);
    for number in 1..100 {
        let name = if number == 1 {
            base.clone()
        } else {
            format!("{base}-{number}")
        };
        let branch = format!("pi-gpui/{name}");
        let folder = parent.join(&name);
        let taken = folder.exists()
            || git(
                &root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .is_ok();
        if taken {
            continue;
        }
        let folder_text = folder.to_string_lossy().into_owned();
        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &folder_text,
                "HEAD",
            ],
        )
        .map_err(GitError::message)?;
        return Ok(folder);
    }
    Err("every worktree name for this prompt is taken".to_string())
}

/// Whether the worktree has changes that deleting it would lose.
pub fn is_dirty(path: &Path) -> bool {
    git(path, &["status", "--porcelain"]).is_ok_and(|status| !status.trim().is_empty())
}

/// `git worktree remove`, run from the main checkout. Its branch is kept.
pub fn remove(path: &Path, force: bool) -> Result<(), String> {
    let common = git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(GitError::message)?;
    let main = PathBuf::from(common.trim());
    let main = main.parent().ok_or("no main checkout")?;
    let folder = path.to_string_lossy().into_owned();
    let mut arguments = vec!["worktree", "remove"];
    if force {
        arguments.push("--force");
    }
    arguments.push(&folder);
    // pi may still be letting go of the folder after its chat closed.
    let mut result = Ok(());
    for _ in 0..6 {
        result = git(main, &arguments).map(|_| ()).map_err(GitError::message);
        if result.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_short_lowercase_and_branch_safe() {
        assert_eq!(
            slug("Fix the login bug, please!"),
            "fix-the-login-bug-please"
        );
        assert_eq!(
            slug("Add dark mode to settings page today"),
            "add-dark-mode-to-settings"
        );
        assert_eq!(slug("  ¿Qué tal?  "), "qu-tal");
        assert_eq!(slug("!!!"), "chat");
        assert_eq!(slug(""), "chat");
        let long = slug("supercalifragilisticexpialidocious antidisestablishmentarianism");
        assert_eq!(long, "supercalifragilisticexpialidocious");
        assert_eq!(slug(&"a".repeat(60)).len(), 40);
    }
}
