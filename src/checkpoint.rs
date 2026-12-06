//! Checkpoints: the project's files as they were before each prompt, kept as
//! commits under `refs/pi-gpui/checkpoints/<session>/<message>`. Snapshots go
//! through a temporary index, so the user's index, branch and stashes stay
//! as they are, and ignored files are never part of one nor touched by a
//! restore. Outside git there are no checkpoints.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

const REF_ROOT: &str = "refs/pi-gpui/checkpoints/";

/// The ref folder of one session, from its file name (`.../<id>/`).
pub fn session_prefix(session_file: &Path) -> String {
    let stem = session_file
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let id: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = if id.is_empty() {
        "session".to_string()
    } else {
        id
    };
    format!("{REF_ROOT}{id}/")
}

/// Names a user message within its session by its text and how many earlier
/// messages had the same text. Survives compaction, which drops early messages
/// from the transcript, unlike a position.
pub fn message_key(text: &str, occurrence: usize) -> String {
    // FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}-{occurrence}")
}

/// The work tree's top folder, `None` outside git (or without git).
pub fn repo_root(workspace: &Path) -> Option<PathBuf> {
    git(workspace, None, &["rev-parse", "--show-toplevel"], None)
        .ok()
        .map(|output| PathBuf::from(output.trim_end()))
}

/// Snapshots the files into a commit; `Ok(None)` outside git.
pub fn snapshot(workspace: &Path) -> Result<Option<String>, String> {
    let Some(root) = repo_root(workspace) else {
        return Ok(None);
    };
    let tree = snapshot_tree(&root)?;
    commit(&root, &tree).map(Some)
}

/// Points `refname` at a snapshot commit.
pub fn save(workspace: &Path, refname: &str, commit: &str) -> Result<(), String> {
    git(workspace, None, &["update-ref", refname, commit], None).map(|_| ())
}

/// The checkpoint refs under `prefix`; empty outside git.
pub fn list(workspace: &Path, prefix: &str) -> HashSet<String> {
    git(
        workspace,
        None,
        &[
            "for-each-ref",
            "--format=%(refname)",
            prefix.trim_end_matches('/'),
        ],
        None,
    )
    .map(|output| output.lines().map(str::to_string).collect())
    .unwrap_or_default()
}

/// What a restore to `target` would do to the files as they are now.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Changed or deleted since: written back from the checkpoint.
    pub write: Vec<String>,
    /// Created since: deleted.
    pub delete: Vec<String>,
}

impl Plan {
    pub fn len(&self) -> usize {
        self.write.len() + self.delete.len()
    }
}

pub fn plan(workspace: &Path, target: &str) -> Result<Plan, String> {
    let root = repo_root(workspace).ok_or("not a git repository")?;
    let now = snapshot_tree(&root)?;
    plan_between(&root, target, &now)
}

fn plan_between(root: &Path, target: &str, now: &str) -> Result<Plan, String> {
    let output = git(
        root,
        None,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            "--ignore-submodules",
            target,
            now,
        ],
        None,
    )?;
    Ok(parse_name_status(&output))
}

/// Puts the files back as they were at `target`, after saving the current
/// files under `undo_ref`. Returns how many files changed and the commit to
/// restore to undo it.
pub fn restore(workspace: &Path, target: &str, undo_ref: &str) -> Result<(usize, String), String> {
    let root = repo_root(workspace).ok_or("not a git repository")?;
    let now = snapshot_tree(&root)?;
    let before = commit(&root, &now)?;
    git(&root, None, &["update-ref", undo_ref, &before], None)?;
    let plan = plan_between(&root, target, &now)?;

    let index = TempIndex::new();
    git(&root, Some(&index.0), &["read-tree", target], None)?;
    let write: Vec<&str> = plan
        .write
        .iter()
        .map(String::as_str)
        .filter(|path| safe_path(path))
        .collect();
    if !write.is_empty() {
        let input = write.join("\0") + "\0";
        git(
            &root,
            Some(&index.0),
            &["checkout-index", "-f", "-z", "--stdin"],
            Some(input.as_bytes()),
        )?;
    }
    for path in plan.delete.iter().filter(|path| safe_path(path)) {
        let full = root.join(path);
        match fs::remove_file(&full) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not delete {path}: {error}")),
        }
        // Folders left empty go too; one still holding ignored files stays.
        let mut folder = full.parent();
        while let Some(dir) = folder.filter(|dir| *dir != root && dir.starts_with(&root)) {
            if fs::remove_dir(dir).is_err() {
                break;
            }
            folder = dir.parent();
        }
    }
    Ok((plan.len(), before))
}

/// `git diff --name-status -z <target> <now>`: added since target means
/// delete, deleted, modified or retyped means write back.
fn parse_name_status(output: &str) -> Plan {
    let mut plan = Plan::default();
    let mut fields = output.split('\0');
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        match status.chars().next() {
            Some('A') => plan.delete.push(path.to_string()),
            Some('D' | 'M' | 'T') => plan.write.push(path.to_string()),
            _ => {}
        }
    }
    plan
}

/// A relative path inside the work tree that is not in `.git`.
fn safe_path(path: &str) -> bool {
    !(path.is_empty() || path.starts_with('/') || cfg!(windows) && path.contains(':'))
        && path
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != ".." && !part.eq_ignore_ascii_case(".git"))
}

/// Stages every file but ignored ones into a copy of the index and writes
/// the tree. The copy keeps tracked files that match `.gitignore`.
fn snapshot_tree(root: &Path) -> Result<String, String> {
    let index = TempIndex::new();
    if let Ok(real) = git(root, None, &["rev-parse", "--git-path", "index"], None) {
        let _ = fs::copy(root.join(real.trim_end()), &index.0);
    }
    git(root, Some(&index.0), &["add", "--all"], None)?;
    git(root, Some(&index.0), &["write-tree"], None).map(|tree| tree.trim().to_string())
}

fn commit(root: &Path, tree: &str) -> Result<String, String> {
    git(
        root,
        None,
        &["commit-tree", tree, "-m", "crust checkpoint"],
        None,
    )
    .map(|commit| commit.trim().to_string())
}

/// A throwaway index file, removed when dropped.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "crust-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn git(
    directory: &Path,
    index: Option<&Path>,
    arguments: &[&str],
    input: Option<&[u8]>,
) -> Result<String, String> {
    let mut command = std::process::Command::new("git");
    command
        .current_dir(directory)
        .args(arguments)
        // commit-tree needs an identity; checkpoints must not depend on the user's.
        .env("GIT_AUTHOR_NAME", "Crust")
        .env("GIT_AUTHOR_EMAIL", "crust@localhost")
        .env("GIT_COMMITTER_NAME", "Crust")
        .env("GIT_COMMITTER_EMAIL", "crust@localhost")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not run git: {error}"))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(input)
            .map_err(|error| format!("git: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("git: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git exited with {}", output.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `git diff` from `since` to the files as they are now, untracked included.
///
// Used by the restore test; the Changes panel's "Last turn" filter will use it.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn diff_since(root: &Path, since: &str) -> Result<String, String> {
    let now = snapshot_tree(root)?;
    git(
        root,
        None,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--find-renames",
            since,
            &now,
        ],
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_refs_safely_and_stably() {
        let file = Path::new("/x/2026-12-02T10:00:00.000Z_ab12 cd.jsonl");
        assert_eq!(
            session_prefix(file),
            "refs/pi-gpui/checkpoints/2026-12-02T10-00-00-000Z_ab12-cd/"
        );
        assert_eq!(
            session_prefix(Path::new("")),
            "refs/pi-gpui/checkpoints/session/"
        );
        assert_eq!(message_key("", 0), "cbf29ce484222325-0");
        assert_eq!(message_key("fix it", 2), message_key("fix it", 2));
        assert_ne!(message_key("fix it", 0), message_key("fix it", 1));
    }

    #[test]
    fn reads_name_status_and_rejects_unsafe_paths() {
        let plan = parse_name_status("A\0new.txt\0M\0src/a b.rs\0D\0gone.txt\0T\0link\0");
        assert_eq!(plan.delete, ["new.txt"]);
        assert_eq!(plan.write, ["src/a b.rs", "gone.txt", "link"]);
        assert!(safe_path("src/main.rs"));
        // No `C:/x`: on macOS and Linux that is a plain relative file name.
        for path in ["", ".git/config", "a/.GIT/x", "../x", "/etc/x", "a//b"] {
            assert!(!safe_path(path), "{path}");
        }
    }

    /// Needs git on PATH.
    #[test]
    fn restores_files_and_keeps_ignored_ones() {
        let root =
            std::env::temp_dir().join(format!("crust-checkpoint-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        git(&root, None, &["init", "--quiet"], None).unwrap();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        };
        let read = |path: &str| fs::read_to_string(root.join(path)).ok();
        write(".gitignore", "*.log\n");
        write("kept.txt", "one");
        write("removed.txt", "bye");
        git(&root, None, &["add", "--all"], None).unwrap();
        git(&root, None, &["commit", "--quiet", "-m", "base"], None).unwrap();
        write("draft.txt", "untracked before");
        git(&root, None, &["add", "kept.txt"], None).unwrap();
        let staged = git(&root, None, &["diff", "--cached", "--name-only"], None).unwrap();

        let checkpoint = snapshot(&root).unwrap().unwrap();
        save(&root, "refs/pi-gpui/checkpoints/t/k-0", &checkpoint).unwrap();
        assert_eq!(
            list(&root, "refs/pi-gpui/checkpoints/t/"),
            HashSet::from(["refs/pi-gpui/checkpoints/t/k-0".to_string()])
        );

        write("kept.txt", "two");
        fs::remove_file(root.join("removed.txt")).unwrap();
        write("new/deep/file.txt", "new");
        write("debug.log", "ignored");
        assert_eq!(plan(&root, &checkpoint).unwrap().len(), 3);

        let (changed, undo) =
            restore(&root, &checkpoint, "refs/pi-gpui/checkpoints/t/undo").unwrap();
        assert_eq!(changed, 3);
        assert_eq!(read("kept.txt").as_deref(), Some("one"));
        assert_eq!(read("removed.txt").as_deref(), Some("bye"));
        assert_eq!(read("draft.txt").as_deref(), Some("untracked before"));
        assert!(!root.join("new").exists());
        assert_eq!(read("debug.log").as_deref(), Some("ignored"));
        assert!(root.join(".git/HEAD").exists());
        assert_eq!(
            git(&root, None, &["diff", "--cached", "--name-only"], None).unwrap(),
            staged
        );
        assert!(diff_since(&root, &checkpoint).unwrap().is_empty());

        restore(&root, &undo, "refs/pi-gpui/checkpoints/t/undo").unwrap();
        assert_eq!(read("kept.txt").as_deref(), Some("two"));
        assert_eq!(read("new/deep/file.txt").as_deref(), Some("new"));
        assert!(diff_since(&root, &checkpoint).unwrap().contains("+new"));
        let _ = fs::remove_dir_all(&root);
    }
}
