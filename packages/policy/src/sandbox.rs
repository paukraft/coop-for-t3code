//! Filesystem sandbox. T3 Code's `filesystem:read` is not confined to a project, so every path a
//! friend names must land, after symlinks, inside an allowed root: a shared project's workspace
//! root or a visible thread's worktree.
//!
//! A friend's path is taken only in a form that means the same to every reader: absolute (or
//! relative to an absolute base), with no `.`, `..` or empty segments. T3 hands paths to the OS
//! as written, which resolves `..` after following symlinks, so no lexical folding here could
//! match it. Only a file T3 opens as named may hold `.` segments (see `resolve_file`).
//! Resolution canonicalizes the nearest existing ancestor, so a path that does not exist yet is
//! checked through the directories it would land in.
//!
//! Resolving touches the filesystem before containment can be judged, and on Windows touching a
//! network path signs in to its server with the user's NTLM credentials. So a network path is
//! resolved only where it lies, by name, under a root on that share: a server the host chose
//! (see `reachable`).
//!
//! Each path belongs to the project whose workspace root holds it most closely, shared or not,
//! and is open only if that project is shared. A thread's worktree opens what lies below it, but
//! never inside a project that is not shared: one project's worktree cannot open up another
//! project's files.

use crate::git::holds_repository;
use crate::ids::{ProjectId, ThreadId, is_canonical};
use crate::world::World;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf, is_separator};

#[derive(Clone, Debug, Default)]
pub struct Sandbox {
    /// Canonical root directory → the roots there.
    roots: HashMap<PathBuf, Vec<Root>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub project: ProjectId,
    pub kind: RootKind,
    /// `false` for a project that is not shared: its files stay closed whatever holds them.
    pub shared: bool,
    /// The thread working in a worktree.
    pub thread: Option<ThreadId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RootKind {
    Workspace,
    Worktree,
}

/// Where a canonical path falls: whether it is open, the project it belongs to (`None` when
/// roots of several projects tie), the worktree roots that hold it at what decided and at the
/// nearest folder of worktrees only below that, and the project of every root at the nearest
/// folder of roots holding it (`None` when they are of several).
struct Located<'s> {
    open: bool,
    owner: Option<&'s ProjectId>,
    worktrees: Vec<&'s Root>,
    place_owner: Option<&'s ProjectId>,
}

impl Sandbox {
    /// Roots that do not exist or cannot be resolved are left out: nothing can be inside them.
    pub(crate) fn new<'a>(roots: impl IntoIterator<Item = (&'a str, Root)>) -> Sandbox {
        let mut sandbox = Sandbox::default();
        for (path, root) in roots {
            if let Some(path) =
                host_path(path, Dots::Refused).and_then(|p| dunce::canonicalize(p).ok())
            {
                sandbox.roots.entry(path).or_default().push(root);
            }
        }
        sandbox
    }

    /// Every project's workspace root and every thread's worktree: a root is closed unless
    /// `project_shared` takes its project, a worktree unless `thread_shared` takes its thread.
    pub(crate) fn of_world(
        world: &World,
        project_shared: impl Fn(&ProjectId) -> bool,
        thread_shared: impl Fn(&ThreadId) -> bool,
    ) -> Sandbox {
        let workspaces = world.projects().map(|p| {
            let root = Root {
                project: p.id.clone(),
                kind: RootKind::Workspace,
                shared: project_shared(&p.id),
                thread: None,
            };
            (p.workspace_root.as_str(), root)
        });
        let worktrees = world.threads().filter_map(|t| {
            let root = Root {
                project: t.project_id.clone(),
                kind: RootKind::Worktree,
                shared: thread_shared(&t.id),
                thread: Some(t.id.clone()),
            };
            Some((t.worktree_path.as_deref()?, root))
        });
        Sandbox::new(workspaces.chain(worktrees))
    }

    /// An absolute path, canonical, if it lies inside the sandbox.
    pub fn resolve(&self, path: &str) -> Option<PathBuf> {
        self.contain(&host_path(path, Dots::Refused)?)
    }

    /// `path` as T3 resolves it against `base`: relative to it, or on its own when absolute.
    pub fn resolve_in(&self, base: &str, path: &str) -> Option<PathBuf> {
        self.contain(&joined(base, path, Dots::Refused)?)
    }

    /// A file T3 opens as named (an asset, a file read, its metadata): `path` on `base` as in
    /// `resolve_in`, or an absolute `path` alone. `.` segments are taken: T3 Code joins a chat's
    /// `./x.png` source to the chat's folder as `<cwd>/./x.png`, and a `.` names the folder it
    /// stands in, so lexical and physical resolution agree on it. `..` stays refused: after a
    /// symlink they part.
    pub fn resolve_file(&self, base: Option<&str>, path: &str) -> Option<PathBuf> {
        let full = match base {
            Some(base) => joined(base, path, Dots::Taken)?,
            None => host_path(path, Dots::Taken)?,
        };
        self.contain(&full)
    }

    /// The directory a path completion lists: the path itself when it ends in a separator,
    /// otherwise its parent (`filesystem.browse` completes the last segment). Absolute only: T3
    /// resolves any other path against its own working directory, not the request's.
    pub fn resolve_listing_dir(&self, partial: &str) -> Option<PathBuf> {
        let (named, whole) = match partial.strip_suffix(is_separator) {
            Some(dir) => (dir, true),
            None => (partial, false),
        };
        let full = host_path(named, Dots::Refused)?;
        let dir = if whole {
            full
        } else {
            full.parent()?.to_path_buf()
        };
        self.contain(&dir)
    }

    /// Whether `path` is an open absolute path that belongs to `project` (its root or one of
    /// its visible worktrees).
    pub(crate) fn owns(&self, path: &str, project: &str) -> bool {
        let Some(path) = host_path(path, Dots::Refused).and_then(|path| self.resolved(&path))
        else {
            return false;
        };
        self.locate(&path)
            .is_some_and(|l| l.open && l.owner.is_some_and(|owner| owner.as_str() == project))
    }

    /// The project a canonical path belongs to, if it is open.
    pub(crate) fn owner(&self, canonical: &Path) -> Option<&ProjectId> {
        self.locate(canonical).filter(|l| l.open)?.owner
    }

    /// A root directory itself, if `path` names one that is open and wholly one project's: its
    /// roots there and every root below it are that project's, so nothing in it is another
    /// project's. Canonical path, project, and whether it is a workspace root.
    pub(crate) fn exclusive_root(&self, path: &str) -> Option<(PathBuf, &ProjectId, RootKind)> {
        let dir = self.resolved(&host_path(path, Dots::Refused)?)?;
        let here = self.roots.get(&dir)?;
        let project = self.owner(&dir)?;
        let below = self
            .roots
            .iter()
            .filter(|(root, _)| root.starts_with(&dir))
            .flat_map(|(_, roots)| roots);
        if !below.chain(here).all(|r| &r.project == project) {
            return None;
        }
        let kind = if here.iter().any(|r| r.kind == RootKind::Workspace) {
            RootKind::Workspace
        } else {
            RootKind::Worktree
        };
        Some((dir, project, kind))
    }

    /// Whether some project's workspace or a chat's worktree is rooted at `dir`.
    pub(crate) fn is_root(&self, dir: &Path) -> bool {
        self.roots.contains_key(dir)
    }

    /// Where a canonical path is worked on, open or not: the project of every root at the
    /// nearest folder of roots holding it, with the threads of the worktrees it lies in.
    /// `None` when no root holds it, `Some(None)` when the roots there are of several projects.
    pub(crate) fn place(&self, canonical: &Path) -> Option<Option<(ProjectId, Vec<ThreadId>)>> {
        let located = self.locate(canonical)?;
        let Some(owner) = located.place_owner else {
            return Some(None);
        };
        let mut threads: Vec<ThreadId> = located
            .worktrees
            .iter()
            .filter_map(|root| root.thread.clone())
            .collect();
        threads.sort();
        threads.dedup();
        Some(Some((owner.clone(), threads)))
    }

    /// The folder Git takes as the top of the working tree `file` (canonical) is in: the
    /// nearest one holding a repository, else the nearest root holding `file`.
    pub(crate) fn work_tree_top(&self, file: &Path) -> Option<PathBuf> {
        let mut root = None;
        for dir in file.ancestors().skip(1) {
            if holds_repository(dir) {
                return Some(dir.to_owned());
            }
            if root.is_none() && self.is_root(dir) {
                root = Some(dir);
            }
        }
        root.map(Path::to_owned)
    }

    /// Whether no project's root and no thread's worktree lies at `dir` or below it: a folder
    /// that is nobody's checkout yet.
    pub(crate) fn claims_nothing(&self, dir: &Path) -> bool {
        self.claims_nothing_but(dir, &HashSet::new())
    }

    /// Whether every root at `dir` or below it is the worktree of one of `threads`: a folder
    /// that is nobody's checkout once those threads are gone.
    pub(crate) fn claims_nothing_but(&self, dir: &Path, threads: &HashSet<ThreadId>) -> bool {
        self.roots
            .iter()
            .filter(|(root, _)| root.starts_with(dir))
            .flat_map(|(_, roots)| roots)
            .all(|root| root.thread.as_ref().is_some_and(|t| threads.contains(t)))
    }

    /// Whether something at `dir` (canonical) or below it is closed: a project that is not
    /// shared.
    pub(crate) fn closes_below(&self, dir: &Path) -> bool {
        self.roots
            .iter()
            .any(|(root, roots)| root.starts_with(dir) && roots.iter().any(|r| !r.shared))
    }

    /// Whether a path resolved earlier is still inside, judged by the roots alone.
    pub(crate) fn holds(&self, canonical: &Path) -> bool {
        self.locate(canonical).is_some_and(|l| l.open)
    }

    fn contain(&self, path: &Path) -> Option<PathBuf> {
        let path = self.resolved(path)?;
        self.locate(&path)?.open.then_some(path)
    }

    /// `path` canonical, unless resolving it could reach a server no root is on.
    fn resolved(&self, path: &Path) -> Option<PathBuf> {
        reachable(path, self.roots.keys())
            .then(|| canonical(path))
            .flatten()
    }

    /// The most specific workspace root decides, capped by worktrees there and any deeper
    /// one; with no workspace root, the most specific worktree. Roots tying at one directory
    /// give the least.
    fn locate(&self, path: &Path) -> Option<Located<'_>> {
        let mut below: Option<&[Root]> = None;
        for dir in path.ancestors() {
            let Some(roots) = self.roots.get(dir) else {
                continue;
            };
            let (workspaces, here): (Vec<&Root>, Vec<&Root>) =
                roots.iter().partition(|r| r.kind == RootKind::Workspace);
            if workspaces.is_empty() {
                below = below.or(Some(roots.as_slice()));
                continue;
            }
            let worktrees: Vec<&Root> = here.into_iter().chain(below.unwrap_or_default()).collect();
            return Some(Located {
                open: workspaces.iter().chain(&worktrees).all(|r| r.shared),
                owner: sole_owner(workspaces),
                worktrees,
                place_owner: sole_owner(below.unwrap_or(roots.as_slice())),
            });
        }
        let worktrees: Vec<&Root> = below?.iter().collect();
        let owner = sole_owner(worktrees.iter().copied());
        Some(Located {
            open: worktrees.iter().all(|r| r.shared),
            owner,
            worktrees,
            place_owner: owner,
        })
    }
}

fn sole_owner<'s>(roots: impl IntoIterator<Item = &'s Root>) -> Option<&'s ProjectId> {
    let mut owners = roots.into_iter().map(|r| &r.project);
    let first = owners.next()?;
    owners.all(|o| o == first).then_some(first)
}

/// An absolute path a client sent, canonical: symlinks of its existing part resolved. Never a
/// network path: with no roots to vouch for its server, resolving it could sign in anywhere.
pub(crate) fn canonical_path(raw: &str) -> Option<PathBuf> {
    host_path(raw, Dots::Refused)
        .filter(|path| reachable(path, []))
        .and_then(|path| canonical(&path))
}

/// The folder a file T3 opens as named (see `Sandbox::resolve_file`) lies in, as named: `path`
/// on `base` without its `.` segments, symlinks unresolved. T3 serves an HTML page's
/// sub-resources from this folder, joined as written.
pub(crate) fn named_folder(base: &str, path: &str) -> Option<PathBuf> {
    let file: PathBuf = joined(base, path, Dots::Taken)?.components().collect();
    file.parent().map(Path::to_path_buf)
}

/// Whether a path may hold `.` segments.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dots {
    Refused,
    /// Only for a file T3 opens as named (see `Sandbox::resolve_file`).
    Taken,
}

/// `path` on `base`: an absolute `path` stands alone, a relative one is appended segment by
/// segment.
fn joined(base: &str, path: &str, dots: Dots) -> Option<PathBuf> {
    let base = host_path(base, Dots::Refused)?;
    if Path::new(path).is_absolute() {
        return host_path(path, dots);
    }
    let relative = plain_form(path, dots)
        && Path::new(path).components().all(|c| match c {
            Component::Normal(_) => true,
            Component::CurDir => dots == Dots::Taken,
            _ => false,
        });
    relative.then(|| base.join(path))
}

/// An absolute path a client sent, in a plain form.
fn host_path(raw: &str, dots: Dots) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    (plain_form(raw, dots) && path.is_absolute() && plain_prefix(&path)).then_some(path)
}

/// Refuses every form T3 or the OS would rewrite before opening a path: home expansion (`~`),
/// untrimmed strings, NUL bytes, drive paths T3 maps itself (see `rewritten_drive`), and any
/// segment that is empty, `..` or, unless `dots` takes it, `.`.
fn plain_form(raw: &str, dots: Dots) -> bool {
    is_canonical(raw)
        && !raw.contains('\0')
        && !raw.starts_with('~')
        && !rewritten_drive(raw)
        && plain_segments(raw, dots)
}

fn plain_segments(raw: &str, dots: Dots) -> bool {
    let prefix = match Path::new(raw).components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().len(),
        _ => 0,
    };
    let Some(rest) = raw.get(prefix..) else {
        return false;
    };
    let rest = rest.strip_prefix(is_separator).unwrap_or(rest);
    rest.split(is_separator)
        .all(|segment| (segment == "." && dots == Dots::Taken) || plain_segment(segment))
}

#[cfg(not(windows))]
fn plain_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
}

/// Win32 also drops trailing dots and spaces (`.. ` is `..`) and reads `:` as a stream name.
#[cfg(windows)]
fn plain_segment(segment: &str) -> bool {
    !segment.is_empty() && !segment.ends_with(['.', ' ']) && !segment.contains(':')
}

/// Drive paths T3 maps through `wslpath` off Windows (`C:\x`).
#[cfg(not(windows))]
fn rewritten_drive(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Git Bash drive paths T3 maps on Windows (`/c/x`).
#[cfg(windows)]
fn rewritten_drive(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && (bytes.len() == 2 || bytes[2] == b'/')
}

/// A path as T3 maps it before opening a file a chat names (`toHostDrivePath`: media and draft
/// assets, file reads and metadata, not workspace files). On Windows that turns Git Bash's
/// `/c/x`, which Claude Code's Bash tool prints, into `C:/x`.
#[cfg(windows)]
pub(crate) fn host_drive_path(raw: &str) -> std::borrow::Cow<'_, str> {
    if !rewritten_drive(raw) {
        return raw.into();
    }
    let drive = char::from(raw.as_bytes()[1]).to_ascii_uppercase();
    format!("{drive}:/{}", raw.get(3..).unwrap_or_default()).into()
}

/// Off Windows T3 maps drive paths only through `wslpath`, which can't be told here: they stay
/// refused (`rewritten_drive`).
#[cfg(not(windows))]
pub(crate) fn host_drive_path(raw: &str) -> std::borrow::Cow<'_, str> {
    raw.into()
}

#[cfg(not(windows))]
fn plain_prefix(_: &Path) -> bool {
    true
}

/// Drive and UNC paths only: no verbatim (`\\?\`) or device (`\\.\`) namespaces.
#[cfg(windows)]
fn plain_prefix(path: &Path) -> bool {
    use std::path::Prefix;
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..))
        }
        _ => false,
    }
}

/// Whether resolving `path` reaches no server but one a root lies on. Windows opens a network
/// path (`\\server\share\…`, `//server/share/…`, WebDAV's `\\server@SSL\…`) by signing in to
/// its server, so it is taken only where it lies, by name, under a root on that share. A drive
/// mapped to a share is the host's own setup, not a server a client names.
fn reachable<'r>(path: &Path, roots: impl IntoIterator<Item = &'r PathBuf>) -> bool {
    let Some(names) = share_names(path) else {
        return true;
    };
    roots
        .into_iter()
        .any(|root| share_names(root).is_some_and(|root| names_within(&names, &root)))
}

/// Whether `path`'s names start with all of `root`'s, ASCII case aside. Windows matches server,
/// share and file names case-insensitively; folding only ASCII never takes two servers for one
/// (Unicode folding takes the Kelvin sign for `k`), it only refuses a name written in another
/// non-ASCII case.
fn names_within(path: &[&OsStr], root: &[&OsStr]) -> bool {
    path.len() >= root.len()
        && path.iter().zip(root).all(|(p, r)| {
            p.as_encoded_bytes()
                .eq_ignore_ascii_case(r.as_encoded_bytes())
        })
}

/// No network paths off Windows: `//x` is a local path, and refused anyway (empty segment).
#[cfg(not(windows))]
fn share_names(_: &Path) -> Option<Vec<&OsStr>> {
    None
}

/// A network path's server, share and the names below them; `None` for any other path. Rust
/// also reads `\\?/x/y` as server `?` and share `x`, which Win32 opens as the device path
/// `\\?\x\y` (`\\?/UNC/server/share` reaching a server too): no root is on server `?`, so it
/// is never taken. A `..` (refused before) stays a name: no root holds one, and Win32 never
/// climbs above `\\server\share`.
#[cfg(windows)]
fn share_names(path: &Path) -> Option<Vec<&OsStr>> {
    use std::path::Prefix;
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let Prefix::UNC(server, share) = prefix.kind() else {
        return None;
    };
    let below = components
        .filter(|c| *c != Component::RootDir)
        .map(|c| c.as_os_str());
    Some([server, share].into_iter().chain(below).collect())
}

/// Resolves symlinks of the longest existing prefix and appends the rest, which holds only plain
/// names. Any failure other than a missing entry refuses the path, and so does a dangling
/// symlink: its target, not its name, is what gets written. Only for a path the host
/// chose: a client's goes through `Sandbox::resolved` or `canonical_path` (see `reachable`).
pub(crate) fn canonical(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::new();
    loop {
        match dunce::canonicalize(existing) {
            // Nothing lies below a file; Windows says it is missing.
            Ok(resolved) if !missing.is_empty() && !resolved.is_dir() => return None,
            Ok(mut resolved) => {
                resolved.extend(missing.iter().rev());
                return Some(resolved);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if existing.symlink_metadata().is_ok() {
                    return None;
                }
                missing.push(existing.file_name()?);
                existing = existing.parent()?;
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::link_dir;
    use std::fs;

    struct Fixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
    }

    fn workspace(project: &str, shared: bool) -> Root {
        Root {
            project: ProjectId::new(project),
            kind: RootKind::Workspace,
            shared,
            thread: None,
        }
    }

    /// A visible thread's worktree.
    fn worktree(project: &str) -> Root {
        Root {
            project: ProjectId::new(project),
            kind: RootKind::Worktree,
            shared: true,
            thread: None,
        }
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let base = dunce::canonicalize(dir.path()).unwrap();
            for d in ["proj/src", "proj-evil", "outside/secret", "wt"] {
                fs::create_dir_all(base.join(d)).unwrap();
            }
            fs::write(base.join("proj/src/main.rs"), "fn main() {}").unwrap();
            fs::write(base.join("outside/secret/key"), "k").unwrap();
            Fixture { _dir: dir, base }
        }

        fn p(&self, rel: &str) -> String {
            self.base.join(rel).to_str().unwrap().to_owned()
        }

        fn sandbox(&self) -> Sandbox {
            Sandbox::new([
                (self.p("proj").as_str(), workspace("p", true)),
                (self.p("wt").as_str(), worktree("p")),
            ])
        }
    }

    #[test]
    fn paths_inside_a_root_resolve() {
        let f = Fixture::new();
        let s = f.sandbox();
        assert_eq!(s.resolve(&f.p("proj")).unwrap(), f.base.join("proj"));
        assert_eq!(
            s.resolve(&f.p("proj/src/main.rs")).unwrap(),
            f.base.join("proj/src/main.rs")
        );
        assert!(s.resolve(&f.p("wt")).is_some());
        assert_eq!(
            s.resolve_in(&f.p("proj"), "src/main.rs").unwrap(),
            f.base.join("proj/src/main.rs")
        );
    }

    #[test]
    fn dot_segments_are_refused_wherever_they_appear() {
        let f = Fixture::new();
        let s = f.sandbox();
        assert!(s.resolve(&f.p("proj/../outside/secret/key")).is_none());
        assert!(s.resolve(&f.p("proj/./src")).is_none());
        assert!(s.resolve(&format!("{}/", f.p("proj/src"))).is_none());
        assert!(s.resolve(&f.p("proj//src")).is_none());
        for relative in [
            "../outside/secret/key",
            "src/../../outside",
            "src/../src/main.rs",
            "./src",
            "src/.",
            "src//main.rs",
            "src/",
        ] {
            assert!(s.resolve_in(&f.p("proj"), relative).is_none(), "{relative}");
        }
        assert!(s.resolve_in(&f.p("proj/../proj"), "src").is_none());
        assert!(s.resolve_listing_dir(&f.p("proj/../out")).is_none());
        assert!(s.resolve_listing_dir(&f.p("proj/src/../")).is_none());
    }

    /// T3 Code writes a chat's `./x.png` source as `<cwd>/./x.png`.
    #[test]
    fn files_t3_opens_as_named_take_dot_segments() {
        let f = Fixture::new();
        let s = f.sandbox();
        let main = f.base.join("proj/src/main.rs");
        for (base, path) in [
            (Some(f.p("proj")), f.p("proj/./src/main.rs")),
            (Some(f.p("proj")), "./src/main.rs".to_owned()),
            (Some(f.p("proj")), "src/./main.rs".to_owned()),
            (None, f.p("proj/./src/./main.rs")),
        ] {
            assert_eq!(
                s.resolve_file(base.as_deref(), &path).as_ref(),
                Some(&main),
                "{path}"
            );
        }
        for path in [
            "../outside/secret/key",
            "./../outside/secret/key",
            "src/./../main.rs",
            ".//src/main.rs",
            "./src/",
            "~/x",
        ] {
            assert!(s.resolve_file(Some(&f.p("proj")), path).is_none(), "{path}");
        }
        assert!(s.resolve_file(None, &f.p("outside/./secret/key")).is_none());
        assert!(s.resolve_file(None, "./src/main.rs").is_none(), "relative");
        assert!(
            s.resolve_file(Some(&f.p("proj/.")), "src/main.rs")
                .is_none(),
            "the base is no file"
        );
    }

    #[test]
    fn sibling_with_common_prefix_is_outside() {
        let f = Fixture::new();
        assert!(f.sandbox().resolve(&f.p("proj-evil")).is_none());
    }

    #[test]
    fn absolute_relative_path_replaces_the_base() {
        let f = Fixture::new();
        let s = f.sandbox();
        assert!(
            s.resolve_in(&f.p("proj"), &f.p("outside/secret/key"))
                .is_none()
        );
        assert!(s.resolve_in(&f.p("outside"), &f.p("proj/src")).is_some());
    }

    #[test]
    fn missing_files_resolve_through_their_existing_parent() {
        let f = Fixture::new();
        let s = f.sandbox();
        let created = s.resolve(&f.p("proj/src/new/deep/file.rs")).unwrap();
        assert_eq!(created, f.base.join("proj/src/new/deep/file.rs"));
        assert!(s.resolve(&f.p("outside/new.txt")).is_none());
    }

    #[test]
    fn a_file_used_as_a_directory_is_refused() {
        let f = Fixture::new();
        assert!(f.sandbox().resolve(&f.p("proj/src/main.rs/x")).is_none());
    }

    #[test]
    fn forms_t3_would_rewrite_are_refused() {
        let f = Fixture::new();
        let s = f.sandbox();
        let inside = f.p("proj/src/main.rs");
        for bad in [
            format!(" {inside}"),
            format!("{inside} "),
            format!("{inside}\0"),
            "~/proj".to_owned(),
            "~".to_owned(),
            "src/main.rs".to_owned(),
            String::new(),
        ] {
            assert!(s.resolve(&bad).is_none(), "{bad:?}");
        }
        assert!(s.resolve_in(&f.p("proj"), "~/x").is_none());
        assert!(s.resolve_in(&f.p("proj"), " src").is_none());
        assert!(s.resolve_in("relative/base", "x").is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn windows_drive_paths_are_refused_off_windows() {
        let s = Fixture::new().sandbox();
        assert!(s.resolve("C:\\Users\\x").is_none());
        assert!(s.resolve("c:/x").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_device_and_win32_rewritten_paths_are_refused_on_windows() {
        let f = Fixture::new();
        let s = f.sandbox();
        assert!(s.resolve("/c/Users").is_none());
        assert!(s.resolve(&format!("\\\\?\\{}", f.p("proj"))).is_none());
        assert!(s.resolve("\\\\.\\PhysicalDrive0").is_none());
        assert!(s.resolve(&f.p("proj\\src.")).is_none());
        assert!(s.resolve(&f.p("proj\\src\\.. ")).is_none());
        assert!(s.resolve(&f.p("proj\\src\\main.rs:stream")).is_none());
        assert!(s.resolve_in(&f.p("proj"), "\\outside").is_none());
        assert!(
            s.resolve(&f.p("proj").to_uppercase()).is_some(),
            "case-insensitive volume"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn drive_paths_stay_as_written_off_windows() {
        assert_eq!(host_drive_path("/c/Users/x"), "/c/Users/x");
        assert_eq!(host_drive_path("C:\\x"), "C:\\x");
    }

    /// As T3's `toHostDrivePath`, and `.\x` as T3 Code joins it to a Windows folder.
    #[cfg(windows)]
    #[test]
    fn git_bash_drive_paths_and_backslash_dots_resolve_as_t3_maps_them_on_windows() {
        assert_eq!(host_drive_path("/c/Users/x"), "C:/Users/x");
        assert_eq!(host_drive_path("/d"), "D:/");
        for unmapped in ["/cd/x", "/c:x", "C:\\x", "x/c/y"] {
            assert_eq!(host_drive_path(unmapped), unmapped);
        }
        let f = Fixture::new();
        let s = f.sandbox();
        let main = f.base.join("proj\\src\\main.rs");
        let posix = f.p("proj\\src\\main.rs").replace('\\', "/");
        let (drive, rest) = posix.split_once(':').unwrap();
        let git_bash = format!("/{}{rest}", drive.to_lowercase());
        assert_eq!(
            s.resolve_file(None, &host_drive_path(&git_bash)),
            Some(main.clone())
        );
        assert!(s.resolve_file(None, &git_bash).is_none(), "unmapped");
        assert_eq!(
            s.resolve_file(None, &f.p("proj\\.\\src\\main.rs")),
            Some(main.clone())
        );
        assert_eq!(
            s.resolve_file(Some(&f.p("proj")), ".\\src\\main.rs"),
            Some(main)
        );
        for trailing in ["src\\.. \\main.rs", "src\\. \\main.rs", "src.\\main.rs"] {
            assert!(
                s.resolve_file(Some(&f.p("proj")), trailing).is_none(),
                "{trailing}"
            );
        }
    }

    /// The rule a network path's server, share and names meet on Windows, run everywhere.
    #[test]
    fn share_names_are_within_a_root_only_name_by_name() {
        let names = |path: &'static str| path.split('\\').map(OsStr::new).collect::<Vec<_>>();
        let root = names("srv\\share\\proj");
        for inside in [
            "srv\\share\\proj",
            "SRV\\Share\\PROJ\\src",
            "srv\\share\\proj\\new\\file",
        ] {
            assert!(names_within(&names(inside), &root), "{inside}");
        }
        for outside in [
            "srv\\share",
            "srv\\share\\proj-evil",
            "srv\\other\\proj",
            "attacker\\share\\proj",
            "srv@SSL\\share\\proj",
            "srv@8080\\share\\proj",
            "srv.\\share\\proj",
            "localhost\\c$\\proj",
            "?\\UNC\\srv\\share\\proj",
            "srv\\share\\..\\proj",
        ] {
            assert!(!names_within(&names(outside), &root), "{outside}");
        }
        assert!(
            !names_within(&names("\u{212A}\\share"), &names("k\\share")),
            "Kelvin sign"
        );
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_resolve_only_under_a_root_on_their_share() {
        let root = PathBuf::from(r"\\srv\share\proj");
        for inside in [
            r"\\srv\share\proj",
            r"\\SRV\Share\proj\src\x",
            "//srv/share/proj/x",
            r"\/srv\share/proj\x",
        ] {
            assert!(reachable(Path::new(inside), [&root]), "{inside}");
        }
        for outside in [
            r"\\attacker\share\x",
            "//attacker/share/x",
            r"\\srv\share",
            r"\\srv\share\other",
            r"\\srv\share\proj-evil",
            r"\\srv@SSL\share\proj",
            r"\\srv@SSL@443\share\proj",
            r"\\localhost\c$\proj",
            r"\\127.0.0.1\share\proj",
            r"\\?/UNC/srv/share/proj",
        ] {
            assert!(!reachable(Path::new(outside), [&root]), "{outside}");
        }
        assert!(reachable(Path::new(r"C:\x"), []));
        let s = Sandbox {
            roots: HashMap::from([(root, vec![workspace("p", true)])]),
        };
        assert!(s.resolve(r"\\attacker\share\x").is_none());
        assert!(s.resolve_in(r"\\attacker\share", "x").is_none());
        assert!(s.resolve_file(None, "//attacker/share/x").is_none());
        assert!(s.resolve_listing_dir(r"\\attacker\share\").is_none());
        assert!(!s.owns(r"\\attacker\share\x", "p"));
        assert!(s.exclusive_root(r"\\attacker\share").is_none());
        assert!(canonical_path(r"\\srv\share\proj").is_none(), "no roots");
    }

    #[test]
    fn listing_dir_is_the_parent_of_a_partial_name() {
        let f = Fixture::new();
        let s = f.sandbox();
        assert_eq!(
            s.resolve_listing_dir(&f.p("proj/sr")).unwrap(),
            f.base.join("proj")
        );
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            s.resolve_listing_dir(&format!("{}{sep}", f.p("proj/src")))
                .unwrap(),
            f.base.join("proj/src")
        );
        // Completing a sibling of the root lists the root's parent: outside.
        assert!(s.resolve_listing_dir(&f.p("pro")).is_none());
        assert!(s.resolve_listing_dir("src/ma").is_none(), "relative");
        assert!(s.resolve_listing_dir("~/").is_none());
    }

    #[test]
    fn missing_roots_hold_nothing() {
        let f = Fixture::new();
        let s = Sandbox::new([
            (f.p("gone").as_str(), workspace("p", true)),
            ("~/x", workspace("p", true)),
            ("rel", workspace("p", true)),
        ]);
        assert!(s.resolve(&f.p("gone/x")).is_none());
        assert!(Sandbox::default().resolve(&f.p("proj")).is_none());
    }

    #[test]
    fn the_most_specific_project_root_decides() {
        let f = Fixture::new();
        let unshared_inner = Sandbox::new([
            (f.p("proj").as_str(), workspace("outer", true)),
            (f.p("proj/src").as_str(), workspace("inner", false)),
        ]);
        assert!(unshared_inner.resolve(&f.p("proj/src/main.rs")).is_none());
        assert!(unshared_inner.resolve(&f.p("proj")).is_some());
        let shared_inner = Sandbox::new([
            (f.p("proj").as_str(), workspace("outer", false)),
            (f.p("proj/src").as_str(), workspace("inner", true)),
        ]);
        assert!(shared_inner.resolve(&f.p("proj/src/main.rs")).is_some());
        assert!(shared_inner.resolve(&f.p("proj")).is_none());
    }

    #[test]
    fn worktrees_never_open_up_another_projects_files() {
        let f = Fixture::new();
        let s = Sandbox::new([
            (f.p("proj").as_str(), workspace("shared", true)),
            // Another project's thread working in (and below) a shared and a hidden root.
            (f.p("proj/src").as_str(), worktree("other")),
            (f.p("outside").as_str(), workspace("hidden", false)),
            (f.p("outside/secret").as_str(), worktree("other")),
            (f.p("wt").as_str(), worktree("other")),
        ]);
        assert!(s.resolve(&f.p("proj/src/main.rs")).is_some());
        assert!(s.resolve(&f.p("outside/secret/key")).is_none());
        assert!(s.resolve(&f.p("wt")).is_some());
        assert!(s.owns(&f.p("wt"), "other"));
        assert!(!s.owns(&f.p("proj/src"), "other"), "owned by shared");
        assert!(s.owns(&f.p("proj"), "shared"));
        assert!(!s.owns(&f.p("outside/secret"), "other"));
    }

    #[test]
    fn a_hidden_worktree_at_a_shared_root_closes_it() {
        let f = Fixture::new();
        let hidden = Root {
            project: ProjectId::new("other"),
            kind: RootKind::Worktree,
            shared: false,
            thread: Some(ThreadId::new("t-hidden")),
        };
        let s = Sandbox::new([
            (f.p("proj").as_str(), workspace("p", true)),
            (f.p("proj").as_str(), hidden),
        ]);
        assert!(s.resolve(&f.p("proj/src/main.rs")).is_none());
        // Roots of two projects at one folder: no one's place.
        assert_eq!(s.place(&f.base.join("proj/src")), Some(None));
    }

    #[test]
    fn links_are_followed_before_the_check() {
        let f = Fixture::new();
        link_dir(f.base.join("outside/secret"), f.base.join("proj/escape"));
        link_dir(f.base.join("proj/src"), f.base.join("outside/into-proj"));
        let s = f.sandbox();
        assert!(s.resolve(&f.p("proj/escape/key")).is_none());
        assert!(s.resolve(&f.p("proj/escape")).is_none());
        assert!(
            s.resolve(&f.p("proj/escape/new-file")).is_none(),
            "missing file under an escaping link"
        );
        assert!(s.resolve_in(&f.p("proj"), "escape/key").is_none());
        assert!(
            s.resolve_file(Some(&f.p("proj")), "./escape/./key")
                .is_none()
        );
        assert_eq!(
            s.resolve(&f.p("outside/into-proj/main.rs")).unwrap(),
            f.base.join("proj/src/main.rs")
        );
    }

    #[test]
    fn dangling_links_are_refused() {
        let f = Fixture::new();
        link_dir(f.base.join("outside/new"), f.base.join("proj/dangling"));
        let s = f.sandbox();
        assert!(s.resolve(&f.p("proj/dangling")).is_none());
        assert!(s.resolve(&f.p("proj/dangling/x")).is_none());
        assert!(
            s.resolve(&f.p("proj/new-file")).is_some(),
            "plain missing name"
        );
    }

    /// The OS resolves `link/..` to the link target's parent, not to the directory holding the
    /// link, so such a path can never be judged lexically.
    #[cfg(unix)]
    #[test]
    fn dot_dot_after_a_symlink_is_refused() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        symlink(f.base.join("outside/secret"), f.base.join("proj/link")).unwrap();
        let escaping = f.p("proj/link/../secret/key");
        assert_eq!(
            fs::canonicalize(&escaping).unwrap(),
            f.base.join("outside/secret/key")
        );
        let s = f.sandbox();
        assert!(s.resolve(&escaping).is_none());
        assert!(s.resolve_in(&f.p("proj"), "link/../secret/key").is_none());
        assert!(s.resolve_listing_dir(&f.p("proj/link/../")).is_none());
    }

    #[test]
    fn a_linked_root_is_resolved_too() {
        let f = Fixture::new();
        link_dir(f.base.join("proj"), f.base.join("proj-link"));
        let s = Sandbox::new([(f.p("proj-link").as_str(), workspace("p", true))]);
        assert!(s.resolve(&f.p("proj/src/main.rs")).is_some());
        assert!(s.resolve(&f.p("proj-link/src/main.rs")).is_some());
        assert!(s.resolve(&f.p("outside")).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn case_variants_resolve_on_case_insensitive_volumes() {
        let f = Fixture::new();
        let upper = f.p("PROJ/SRC/MAIN.RS");
        if fs::metadata(&upper).is_err() {
            return; // case-sensitive volume
        }
        assert_eq!(
            f.sandbox().resolve(&upper).unwrap(),
            f.base.join("proj/src/main.rs")
        );
        assert!(f.sandbox().resolve(&f.p("OUTSIDE/secret")).is_none());
    }
}
