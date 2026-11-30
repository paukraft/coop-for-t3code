//! What in a working tree Git runs or reads as its own, for the rules that keep a friend's
//! direct writes and ref names away from it: names as the host's filesystems match them, git
//! directories under any name, the folder a repository runs its hooks from, and ref names.
//!
//! Matching is over-inclusive on purpose: a name that matches here on no real filesystem is
//! merely refused.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::sandbox::canonical;

/// T3's `T3_PROJECT_FILE_NAME`: its scripts run on the host when a worktree is created, a
/// thread settles or a pull request thread is prepared.
pub(crate) const PROJECT_FILE: &str = "t3.json";
const GIT_METADATA: &str = ".git";
/// Hook folders of the usual hook managers, refused when the configured one can't be read.
const COMMON_HOOK_DIRS: [&str; 4] = [".husky", ".githooks", ".git-hooks", ".hooks"];
/// husky's folder of generated wrappers (`core.hooksPath = .husky/_`), which run the scripts in
/// the folder above it.
const HUSKY_WRAPPERS: &str = "_";

/// A name as case-insensitive filesystems compare it with an ASCII one: NTFS drops a stream
/// suffix and trailing dots and spaces and upcases per character (`ı` is `I`), HFS+ ignores some
/// invisible code points, APFS and HFS+ fold case by Unicode (`ſ` is `s`). Upcasing and then
/// lowercasing covers both foldings.
pub(crate) fn name_key(segment: &str) -> String {
    let visible: String = segment.chars().filter(|c| !hfs_ignorable(*c)).collect();
    ntfs_name(&visible)
        .chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether `segment` names `protected` (lowercase ASCII) on some filesystem: under its own name
/// as folded there, or as an NTFS 8.3 short name of it.
pub(crate) fn names(segment: &str, protected: &str) -> bool {
    let key = name_key(segment);
    key == protected || short_name_of(&key, protected)
}

/// Whether Git reads this name as its metadata folder (`.git`, T3's `isGitMetadataName`).
pub(crate) fn is_git_metadata_name(segment: &str) -> bool {
    names(segment, GIT_METADATA)
}

/// The code points HFS+ ignores when it compares names (as Git's `is_hfs_dotgit` lists them).
fn hfs_ignorable(c: char) -> bool {
    matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// A file name as NTFS opens it: without a stream suffix or trailing dots and spaces.
fn ntfs_name(segment: &str) -> &str {
    let name = segment.split(':').next().unwrap_or_default();
    name.trim_end_matches(['.', ' '])
}

/// Whether `key` (folded) can be the 8.3 short name NTFS gives `long`: `git~1` for `.git`,
/// `t3~1.jso` for `t3.json`, or the hashed form (`t3a1b2~1.jso`).
fn short_name_of(key: &str, long: &str) -> bool {
    let Some((base, rest)) = key.split_once('~') else {
        return false;
    };
    let (number, ext) = rest.split_once('.').unwrap_or((rest, ""));
    let well_formed = (1..=6).contains(&base.len())
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && ext.len() <= 3;
    let long = long.trim_start_matches('.');
    let (long_base, long_ext) = long.rsplit_once('.').unwrap_or((long, ""));
    let ext_matches = if long_ext.is_empty() {
        ext.is_empty()
    } else {
        !ext.is_empty() && long_ext.starts_with(ext)
    };
    let hashed = base.len() == 6
        && long_base
            .get(..2)
            .is_some_and(|start| base.starts_with(start))
        && base[2..].bytes().all(|b| b.is_ascii_hexdigit());
    well_formed && ext_matches && (long_base.starts_with(base) || hashed)
}

/// Whether writing `file` (canonical) lands in a git directory or completes one: a folder
/// holding `HEAD` with `commondir`, or with `objects` and `refs`, counting the entry the write
/// adds there. Git discovers such a folder as a repository and runs what its `config` names
/// (`core.fsmonitor`), so whichever piece comes last is refused. The walk stops at a checkout's
/// `.git` file, as T3's does. Anything that cannot be checked counts as there.
pub(crate) fn in_or_completes_git_dir(file: &Path) -> bool {
    let mut entry = file;
    for dir in file.ancestors().skip(1) {
        let added = entry
            .file_name()
            .map(|name| name_key(&name.to_string_lossy()));
        let has = |marker: &str| {
            added.as_deref() == Some(marker.to_ascii_lowercase().as_str())
                || present(dir, marker) != Some(false)
        };
        if git_dir_shape(has) {
            return true;
        }
        if matches!(dir.join(GIT_METADATA).symlink_metadata(), Ok(meta) if meta.is_file()) {
            return false;
        }
        entry = dir;
    }
    false
}

/// Whether a folder whose entries `has` tells holds what makes Git take it as a git directory.
fn git_dir_shape(has: impl Fn(&str) -> bool) -> bool {
    has("HEAD") && (has("commondir") || (has("objects") && has("refs")))
}

/// Whether Git takes `dir` as the top of a working tree: its `.git` is a gitfile (Git fails on
/// an invalid one rather than search on) or a git directory with a valid `HEAD`. Git passes
/// over any other `.git`, an empty folder or one whose `HEAD` a crash left empty say, and
/// searches on upward.
pub(crate) fn holds_repository(dir: &Path) -> bool {
    let git = dir.join(GIT_METADATA);
    match git.metadata() {
        Ok(meta) if meta.is_file() => true,
        Ok(meta) if meta.is_dir() => {
            git_dir_shape(|marker| present(&git, marker) == Some(true))
                && valid_head(&git.join("HEAD"))
        }
        _ => false,
    }
}

/// Whether Git takes `head` as a valid `HEAD` (setup.c `validate_headref`): a symlink into
/// `refs/`, or a file naming `ref: refs/...` or starting with a hex object id.
fn valid_head(head: &Path) -> bool {
    if let Ok(target) = fs::read_link(head) {
        return target.as_os_str().as_encoded_bytes().starts_with(b"refs/");
    }
    let Ok(content) = fs::read(head) else {
        return false;
    };
    let symbolic = content
        .strip_prefix(b"ref:")
        .is_some_and(|name| name.trim_ascii_start().starts_with(b"refs/"));
    let detached = content
        .get(..40)
        .is_some_and(|id| id.iter().all(u8::is_ascii_hexdigit));
    symbolic || detached
}

/// Whether `dir/name` exists; `None` when that can't be told.
fn present(dir: &Path, name: &str) -> Option<bool> {
    match dir.join(name).symlink_metadata() {
        Ok(_) => Some(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Some(false)
        }
        Err(_) => None,
    }
}

/// Whether `file` (canonical) lies where the repository whose working tree starts at `top`
/// runs hooks from: its configured `core.hooksPath` (relative to `top`, as Git takes it), and
/// for husky's wrappers the scripts folder above them. Read with `git config`, which runs no
/// hook; when it can't be read, the usual hook folders count. Without `core.hooksPath` the
/// hooks are in the git directory, which is never written anyway.
pub(crate) fn in_hooks_dir(file: &Path, top: &Path) -> bool {
    let hooks = match configured_hooks_path(top) {
        Ok(None) => return false,
        Ok(Some(path)) => canonical(&top.join(path)),
        Err(()) => None,
    };
    match hooks {
        Some(dir) => {
            let husky = dir.file_name().is_some_and(|name| name == HUSKY_WRAPPERS);
            within(file, &dir) || husky && dir.parent().is_some_and(|scripts| within(file, scripts))
        }
        None => COMMON_HOOK_DIRS.iter().any(|d| within(file, &top.join(d))),
    }
}

/// `core.hooksPath` as Git reads it for `top` (every config level, `~` expanded); `Ok(None)`
/// when unset or empty (hooks turned off), `Err` when it can't be told.
fn configured_hooks_path(top: &Path) -> Result<Option<PathBuf>, ()> {
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(top)
        .args(["config", "--get", "--path", "core.hooksPath"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        git.creation_flags(CREATE_NO_WINDOW);
    }
    let output = git.output().map_err(|_| ())?;
    match output.status.code() {
        Some(0) => {
            let value = String::from_utf8(output.stdout).map_err(|_| ())?;
            let value = value.trim_end_matches(['\n', '\r']);
            Ok((!value.is_empty()).then(|| PathBuf::from(value)))
        }
        Some(1) => Ok(None),
        _ => Err(()),
    }
}

/// The top of the working tree Git finds from `dir` (canonical): the nearest folder at or above
/// it holding a repository (see `holds_repository`). Paths Git takes as `:(top)` pathspecs or
/// `<rev>:<path>` start there.
pub(crate) fn repository_top(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| holds_repository(d))
}

/// A remote as a friend may see it: a URL (`scheme://[userinfo@]host/path`) without its
/// userinfo, query and fragment, or an scp-like `[user@]host:path` without its user. `None`
/// for a remote on the host itself (a path, `file://`), which would name a host folder.
pub(crate) fn public_remote(remote: &str) -> Option<String> {
    if let Some((scheme, rest)) = remote.split_once("://") {
        let plain_scheme = !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
        if !plain_scheme || scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        return (!host.is_empty()).then(|| format!("{scheme}://{host}{path}"));
    }
    let (host, path) = remote.split_once(':')?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    // A one-letter "host" is a Windows drive; `user:secret@host` is no scp-like remote.
    let remote_host = host.len() > 1 && !host.contains(['/', '\\', '~']);
    (remote_host && !path.is_empty() && !path.contains('@')).then(|| format!("{host}:{path}"))
}

/// Whether `path` is `dir` or below it, each name compared as filesystems fold it.
pub(crate) fn within(path: &Path, dir: &Path) -> bool {
    let key = |c: Component| name_key(&c.as_os_str().to_string_lossy());
    let mut path = path.components();
    dir.components()
        .all(|d| path.next().is_some_and(|p| key(p) == key(d)))
}

/// A branch or ref name `git check-ref-format --branch` accepts, which Git can read neither as
/// an option nor as revision syntax (`:/text`, `@{-1}`, `a..b`).
pub(crate) fn valid_ref_name(name: &str) -> bool {
    !name.is_empty()
        && name != "@"
        && !name.starts_with(['-', '/'])
        && !name.ends_with(['/', '.'])
        && !["..", "@{", "//"].iter().any(|bad| name.contains(bad))
        && !name.chars().any(|c| {
            c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        && name
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn protected_names_match_as_every_filesystem_folds_them() {
        for git in [
            ".git",
            ".GIT",
            ".git.",
            ".git ",
            ".git::$INDEX_ALLOCATION",
            "git~1",
            "GIT~2",
            ".g\u{200c}it",
            ".gıt",
            "\u{feff}.git",
        ] {
            assert!(is_git_metadata_name(git), "{git:?}");
        }
        for project in [
            "t3.json",
            "T3.JSON",
            "t3.j\u{17f}on",
            "t3.json.",
            "t3.jso\u{200d}n",
            "T3~1.JSO",
            "t3a1b2~1.jso",
            "t3.j\u{17f}on:stream",
        ] {
            assert!(names(project, PROJECT_FILE), "{project:?}");
        }
        assert!(names(".hu\u{17f}ky", ".husky") && names("HUSKY~1", ".husky"));
        for other in [
            ".gitignore",
            "git",
            ".git2",
            "t3.jsonc",
            "t3.js",
            "x~1.jso",
            "t3~.jso",
            "t3.ｊson",
        ] {
            assert!(
                !is_git_metadata_name(other) && !names(other, PROJECT_FILE),
                "{other:?}"
            );
        }
    }

    #[test]
    fn ref_names_follow_check_ref_format() {
        for good in [
            "main",
            "feature/x",
            "origin/main",
            "v1.2",
            "HEAD",
            "0123abcd",
            "fix-ü",
        ] {
            assert!(valid_ref_name(good), "{good}");
        }
        for bad in [
            "",
            "-x",
            "--upload-pack=x",
            "@",
            "a..b",
            ":/fix",
            "HEAD@{1}",
            "@{-1}",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "/a",
            "a/",
            "a//b",
            "a.",
            ".a",
            "a/.b",
            "a.lock",
            "a/b.lock/c",
            "a\u{7f}",
            "a\tb",
        ] {
            assert!(!valid_ref_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_repository_top_is_where_git_finds_one() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dunce::canonicalize(dir.path()).unwrap();
        for git_dir in [".git/objects", ".git/refs"] {
            fs::create_dir_all(outer.join(git_dir)).unwrap();
        }
        fs::write(outer.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let project = outer.join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        assert_eq!(repository_top(&project), Some(outer.as_path()));
        let worktree = outer.join("worktree");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join(".git"), "gitdir: x").unwrap();
        assert_eq!(repository_top(&worktree), Some(worktree.as_path()));
    }

    #[test]
    fn the_last_piece_of_a_git_dir_is_refused_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let fake = base.join("fake");
        fs::create_dir_all(&fake).unwrap();
        assert!(!in_or_completes_git_dir(&fake.join("objects/x")));
        fs::create_dir_all(fake.join("objects")).unwrap();
        assert!(!in_or_completes_git_dir(&fake.join("refs/heads/main")));
        fs::create_dir_all(fake.join("refs")).unwrap();
        assert!(in_or_completes_git_dir(&fake.join("HEAD")));
        assert!(in_or_completes_git_dir(&fake.join("head")));
        assert!(!in_or_completes_git_dir(&fake.join("config")));
        let other = base.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("HEAD"), "ref: x").unwrap();
        fs::write(other.join("commondir"), "..").unwrap();
        assert!(in_or_completes_git_dir(&other.join("config")));
        let order = base.join("order");
        fs::create_dir_all(order.join("objects")).unwrap();
        fs::write(order.join("HEAD"), "ref: x").unwrap();
        assert!(in_or_completes_git_dir(&order.join("refs/heads/main")));
        assert!(in_or_completes_git_dir(&order.join("Refs/x")));
        assert!(!in_or_completes_git_dir(&base.join("plain/file.txt")));
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn the_configured_hooks_folder_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        let top = dunce::canonicalize(dir.path()).unwrap();
        git(&top, &["init", "-q"]);
        git(&top, &["config", "core.hooksPath", "tools/hooks"]);
        assert!(in_hooks_dir(&top.join("tools/hooks/pre-commit"), &top));
        assert!(in_hooks_dir(
            &top.join("TOOLS/HOOK\u{17f}/pre-commit"),
            &top
        ));
        assert!(!in_hooks_dir(&top.join("tools/other.sh"), &top));
        git(&top, &["config", "core.hooksPath", ".husky/_"]);
        assert!(in_hooks_dir(&top.join(".husky/_/pre-commit"), &top));
        assert!(
            in_hooks_dir(&top.join(".husky/pre-commit"), &top),
            "husky's own scripts"
        );
        assert!(!in_hooks_dir(&top.join("src/main.rs"), &top));
        let absolute = top.join("abs-hooks");
        git(
            &top,
            &["config", "core.hooksPath", absolute.to_str().unwrap()],
        );
        assert!(in_hooks_dir(&absolute.join("post-checkout"), &top));
        git(&top, &["config", "core.hooksPath", ""]);
        assert!(!in_hooks_dir(&top.join("src/main.rs"), &top), "hooks off");
    }

    #[test]
    fn unreadable_config_protects_the_usual_hook_folders() {
        let dir = tempfile::tempdir().unwrap();
        let top = dunce::canonicalize(dir.path()).unwrap();
        git(&top, &["init", "-q"]);
        fs::write(top.join(".git/config"), "[core\nbroken").unwrap();
        for hook in [".husky/pre-commit", ".githooks/pre-push", ".GitHooks/x"] {
            assert!(in_hooks_dir(&top.join(hook), &top), "{hook}");
        }
        assert!(!in_hooks_dir(&top.join("src/main.rs"), &top));
    }
}
