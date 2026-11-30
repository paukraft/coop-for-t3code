//! Git answers, confined to the share. Git works on the whole repository whatever folder it
//! starts in, so status, diffs and worktree lists cover whatever the repository holds: the
//! larger repository a project sits in, or a project nested in a shared one that is not
//! shared itself. Each answer keeps what the sandbox opens, path by path: changed files and
//! their counts, a patch's sections, worktrees' folders. The repository's root stays inside the
//! share, or as the top asked about (T3 strips it from diff paths; the friend's own folder
//! lies in it, so it shows nothing more). Commit subjects and branch names stay (the host's
//! call: the panel needs them).
//!
//! What lies inside passes as T3 sent it; totals are recounted only when files were left out.

use super::filter::Filter;
use crate::policy::Policy;
use serde_json::{Map, Value, json};
use std::path::Path;

/// T3's `CHECKPOINT_DIFF_TRUNCATED_MARKER`, ending a turn diff it cut off.
const TRUNCATED_MARKER: &str = "\n\n[truncated]";

/// Which Git answer a filter cuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitAnswer {
    /// `subscribeVcsStatus` events.
    StatusEvents,
    /// `vcs.refreshStatus`.
    Status,
    /// `vcs.listRefs`.
    Refs,
    /// `review.getDiffPreview`.
    DiffPreview,
    /// `orchestration.getTurnDiff`, `orchestration.getFullThreadDiff`.
    TurnDiff,
}

/// The filter for a Git `answer` about the repository whose paths start at `base` (canonical:
/// its top, or the folder asked about outside any repository).
pub(crate) fn git_answer(base: &str, answer: GitAnswer) -> Filter {
    Filter::Repository {
        base: base.to_owned(),
        answer,
    }
}

/// `value` (one answer, or one stream event) with only what the share opens; its paths are
/// relative to `base`.
pub(crate) fn confine(policy: &Policy, base: &str, answer: GitAnswer, value: &mut Value) {
    let sandbox = policy.sandbox();
    let inside = |path: &str| sandbox.resolve_in(base, path).is_some();
    // Totals over the whole repository are true of the share only where it closes nothing.
    let whole = || sandbox.holds(Path::new(base)) && !sandbox.closes_below(Path::new(base));
    let status = match answer {
        GitAnswer::StatusEvents => value.get_mut("local").and_then(Value::as_object_mut),
        GitAnswer::Status => value.as_object_mut(),
        _ => None,
    };
    if let Some(status) = status {
        local_status(status, inside, whole());
        if let Some(tree) = status.get_mut("workingTree").and_then(Value::as_object_mut) {
            let root = tree.get("rootPath").and_then(Value::as_str);
            if root.is_some_and(|root| {
                Path::new(root) != Path::new(base) && sandbox.resolve(root).is_none()
            }) {
                tree.remove("rootPath");
            }
        }
        return;
    }
    match answer {
        GitAnswer::StatusEvents | GitAnswer::Status => {}
        GitAnswer::Refs => {
            for git_ref in rows(value, "refs") {
                let worktree = git_ref.get("worktreePath").and_then(Value::as_str);
                if worktree.is_some_and(|path| sandbox.resolve(path).is_none()) {
                    git_ref.insert("worktreePath".into(), Value::Null);
                }
            }
        }
        GitAnswer::DiffPreview => {
            for source in rows(value, "sources") {
                if let Some(files) = source.get_mut("files").and_then(Value::as_array_mut) {
                    files.retain(|file| {
                        let previous = file["previousPath"].as_str();
                        file["path"].as_str().is_some_and(inside)
                            && (file["previousPath"].is_null() || previous.is_some_and(inside))
                    });
                }
                if let Some(diff) = source.get_mut("diff") {
                    *diff = json!(confined_patch(diff.as_str().unwrap_or_default(), inside));
                }
            }
        }
        GitAnswer::TurnDiff => {
            if let Some(diff) = value.get_mut("diff") {
                let patch = diff.as_str().unwrap_or_default();
                let mut kept = confined_patch(patch, inside);
                if patch.ends_with(TRUNCATED_MARKER) && !kept.ends_with(TRUNCATED_MARKER) {
                    kept.push_str(TRUNCATED_MARKER);
                }
                *diff = json!(kept);
            }
        }
    }
}

fn rows<'v>(value: &'v mut Value, key: &str) -> impl Iterator<Item = &'v mut Map<String, Value>> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

/// A status's working tree cut to the files inside, its totals recounted from them when any
/// went. The branch's totals cover the whole repository and can't be recounted: they go unless
/// the repository is `whole`ly open.
fn local_status(status: &mut Map<String, Value>, inside: impl Fn(&str) -> bool, whole: bool) {
    if !whole {
        status.remove("branchChanges");
    }
    let Some(tree) = status.get_mut("workingTree").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(files) = tree.get_mut("files").and_then(Value::as_array_mut) else {
        return;
    };
    let listed = files.len();
    files.retain(|file| file["path"].as_str().is_some_and(&inside));
    if files.len() == listed {
        return;
    }
    let total = |key: &str| files.iter().filter_map(|f| f[key].as_u64()).sum::<u64>();
    let (insertions, deletions, none) = (total("insertions"), total("deletions"), files.is_empty());
    tree.insert("insertions".into(), json!(insertions));
    tree.insert("deletions".into(), json!(deletions));
    if none && let Some(changes) = status.get_mut("hasWorkingTreeChanges") {
        *changes = json!(false);
    }
}

/// A `git diff --patch` (T3's `a/` and `b/` prefixes) with only the files whose every path
/// lies inside. A file's section is everything from its `diff ` line to the next one (no
/// patch line starts so). A section whose paths can't be read, and anything before the
/// first section, is left out.
pub(crate) fn confined_patch(patch: &str, inside: impl Fn(&str) -> bool) -> String {
    let mut starts: Vec<usize> = std::iter::once(0)
        .chain(patch.match_indices('\n').map(|(at, _)| at + 1))
        .filter(|at| patch[*at..].starts_with("diff "))
        .collect();
    starts.push(patch.len());
    starts
        .windows(2)
        .map(|w| &patch[w[0]..w[1]])
        .filter(|section| {
            section_paths(section).is_some_and(|paths| paths.iter().all(|p| inside(p)))
        })
        .collect()
}

/// Every path a file's section names: its `diff --git` line, `---`/`+++` lines and rename or
/// copy lines, before its first hunk. `None` if they can't be read with confidence.
fn section_paths(section: &str) -> Option<Vec<String>> {
    let mut lines = section.lines();
    let names = lines.next()?.strip_prefix("diff --git ")?;
    let mut paths = Vec::new();
    for line in lines.take_while(|line| !line.starts_with("@@")) {
        let path = if let Some(old) = line.strip_prefix("--- ") {
            prefixed(old, "a/")?
        } else if let Some(new) = line.strip_prefix("+++ ") {
            prefixed(new, "b/")?
        } else if let Some(named) = ["rename from ", "rename to ", "copy from ", "copy to "]
            .iter()
            .find_map(|key| line.strip_prefix(key))
        {
            Some(unquoted_whole(named)?)
        } else {
            continue;
        };
        paths.extend(path);
    }
    match git_line_paths(names) {
        Some(named) => paths.extend(named),
        None if paths.is_empty() => return None,
        None => {}
    }
    Some(paths)
}

/// A `---`/`+++` name: `/dev/null` (no path), or `prefix` and the path. Git ends a name
/// holding a space with a tab, which is no part of it (a tab in a name is quoted).
fn prefixed(name: &str, prefix: &str) -> Option<Option<String>> {
    let name = name.strip_suffix('\t').unwrap_or(name);
    if name == "/dev/null" {
        return Some(None);
    }
    unquoted_whole(name)?
        .strip_prefix(prefix)
        .map(|path| Some(path.to_owned()))
}

/// `a/<old> b/<new>`: both quoted, or neither and the same name (a mode or binary change).
fn git_line_paths(names: &str) -> Option<[String; 2]> {
    if names.starts_with('"') {
        let (old, rest) = unquote(names)?;
        let (new, rest) = unquote(rest.strip_prefix(' ')?)?;
        if !rest.is_empty() {
            return None;
        }
        return Some([
            old.strip_prefix("a/")?.to_owned(),
            new.strip_prefix("b/")?.to_owned(),
        ]);
    }
    let len = names.len().checked_sub(5)? / 2;
    let old = names.strip_prefix("a/")?.get(..len)?;
    let new = names.get(len + 2..)?.strip_prefix(" b/")?;
    (old == new && !old.is_empty()).then(|| [old.to_owned(), new.to_owned()])
}

/// A whole name, C-quoted by Git or as is.
fn unquoted_whole(name: &str) -> Option<String> {
    if !name.starts_with('"') {
        return Some(name.to_owned());
    }
    let (name, rest) = unquote(name)?;
    rest.is_empty().then_some(name)
}

/// A Git C-quoted name at the start of `text`, and what follows it.
fn unquote(text: &str) -> Option<(String, &str)> {
    let body = text.strip_prefix('"')?.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    loop {
        match *body.get(i)? {
            b'"' => break,
            b'\\' => {
                let escaped = *body.get(i + 1)?;
                i += 2;
                bytes.push(match escaped {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'v' => 0x0b,
                    b'"' | b'\\' => escaped,
                    b'0'..=b'3' => {
                        let digits = body.get(i..i + 2)?;
                        if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                            return None;
                        }
                        i += 2;
                        (escaped - b'0') * 64 + (digits[0] - b'0') * 8 + (digits[1] - b'0')
                    }
                    _ => return None,
                });
            }
            byte => {
                bytes.push(byte);
                i += 1;
            }
        }
    }
    let rest = std::str::from_utf8(&body[i + 1..]).ok()?;
    Some((String::from_utf8(bytes).ok()?, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside(path: &str) -> bool {
        path.starts_with("app/")
    }

    const IN: &str = "diff --git a/app/x.rs b/app/x.rs\nindex 1..2 100644\n--- a/app/x.rs\n+++ b/app/x.rs\n@@ -1 +1 @@\n-a\n+diff --git a/secret b/secret\n";
    const OUT: &str = "diff --git a/secret.env b/secret.env\nindex 1..2 100644\n--- a/secret.env\n+++ b/secret.env\n@@ -1 +1 @@\n-KEY=1\n+KEY=2\n";

    #[test]
    fn patches_keep_the_sections_of_files_inside() {
        assert_eq!(
            confined_patch(&format!("{IN}{OUT}{IN}"), inside),
            format!("{IN}{IN}")
        );
        assert_eq!(confined_patch(OUT, inside), "");
        assert_eq!(confined_patch("", inside), "");
        // Renames and copies count both names; new and deleted files their one.
        let rename = |from: &str, to: &str| {
            format!(
                "diff --git a/{from} b/{to}\nsimilarity index 90%\nrename from {from}\nrename to {to}\n"
            )
        };
        assert_eq!(
            confined_patch(&rename("app/a", "app/b"), inside),
            rename("app/a", "app/b")
        );
        assert_eq!(confined_patch(&rename("secret", "app/b"), inside), "");
        assert_eq!(confined_patch(&rename("app/a", "out/b"), inside), "");
        let new = "diff --git a/app/n b/app/n\nnew file mode 100644\n--- /dev/null\n+++ b/app/n\n@@ -0,0 +1 @@\n+x\n";
        let gone =
            "diff --git a/out/n b/out/n\ndeleted file mode 100644\n--- a/out/n\n+++ /dev/null\n";
        assert_eq!(confined_patch(&format!("{new}{gone}"), inside), new);
        // Mode and binary changes name their file only on the `diff` line.
        let mode = "diff --git a/app/run.sh b/app/run.sh\nold mode 100644\nnew mode 100755\n";
        let binary = "diff --git a/out/a b.png b/out/a b.png\nBinary files a/out/a b.png and b/out/a b.png differ\n";
        assert_eq!(confined_patch(&format!("{mode}{binary}"), inside), mode);
        // Quoted names, decoded as Git encodes them.
        let quoted = "diff --git \"a/app/\\303\\251\\\"t\" \"b/app/\\303\\251\\\"t\"\n--- \"a/app/\\303\\251\\\"t\"\n+++ \"b/app/\\303\\251\\\"t\"\n";
        assert_eq!(confined_patch(quoted, inside), quoted);
        let quoted_out = quoted.replace("app/", "out/");
        assert_eq!(confined_patch(&quoted_out, inside), "");
        // What can't be read is left out: a preamble, combined diffs, odd names.
        assert_eq!(confined_patch(&format!("preamble\n{IN}"), inside), IN);
        assert_eq!(
            confined_patch("diff --git a/app/x b/app/y z\nold mode 1\n", inside),
            ""
        );
        assert_eq!(
            confined_patch("diff --cc app/x.rs\n--- a/app/x.rs\n", inside),
            ""
        );
        assert_eq!(
            confined_patch("diff --git \"a/app/\\q\" \"b/app/\\q\"\n", inside),
            ""
        );
        assert_eq!(
            confined_patch("diff --git a/app/x b/app/x\n--- x/app/x\n", inside),
            ""
        );
    }

    #[test]
    fn a_name_with_a_space_keeps_its_patch() {
        // As `git diff` writes it: the `---`/`+++` names end with a tab.
        let spaced = "diff --git a/app/meeting notes.txt b/app/meeting notes.txt\nindex 7898192..6178079 100644\n--- a/app/meeting notes.txt\t\n+++ b/app/meeting notes.txt\t\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(confined_patch(spaced, inside), spaced);
        let quoted = "diff --git \"a/app/q\\\"x y\" \"b/app/q\\\"x y\"\n--- \"a/app/q\\\"x y\"\t\n+++ \"b/app/q\\\"x y\"\t\n";
        assert_eq!(confined_patch(quoted, inside), quoted);
        let out = spaced.replace("app/", "out/");
        assert_eq!(confined_patch(&out, inside), "");
    }
}
