//! A failed answer as the friend sees it. T3's errors carry host paths, other chats' data and
//! internals, so only errors T3 Code's client acts on or shows pass, rebuilt from what is safe
//! of them; every other failure becomes a generic defect.

use super::frame::GENERIC_FAILURE;
use crate::git::{public_remote, repository_top};
use crate::policy::Policy;
use serde_json::{Map, Value, json};
use std::path::Path;

/// How an error that passes is rebuilt.
enum Kept {
    /// With these string fields as T3 sent them, under a message the proxy words from the
    /// error's `failure` (one of T3's fixed reasons) where it has one.
    Fields(&'static [&'static str]),
    /// Git's errors, whose message T3 Code builds from their fields (`operation`, `cwd`,
    /// `detail`, `reason`, and `command` where `command` is set): those, scrubbed.
    Git { command: bool },
}

const CLIENT_ERRORS: &[(&str, Kept)] = &[
    (
        "EnvironmentAuthorizationError",
        Kept::Fields(&["requiredScope", "requiredPermission"]),
    ),
    (
        "OrchestrationDispatchCommandError",
        Kept::Fields(&["bootstrapThreadDisposition"]),
    ),
    ("ProjectReadFileError", Kept::Fields(&["failure"])),
    ("ProjectSearchContentsError", Kept::Fields(&["failure"])),
    (
        "ProjectWriteFileError",
        Kept::Fields(&["failure", "operation"]),
    ),
    ("ProjectListEntriesError", Kept::Fields(&["failure"])),
    ("GitCommandError", Kept::Git { command: true }),
    ("GitManagerError", Kept::Git { command: false }),
];

/// Stands in for a Git error's folder that lies outside the share.
const OUTSIDE_FOLDER: &str = "a folder outside what is shared";
/// Stands in for a Git error's detail that names what the friend may not see.
const WITHHELD_DETAIL: &str = "Git failed; its message names something outside what is shared.";

/// A failed exit as the friend sees it: interruptions as they are, errors on `CLIENT_ERRORS`
/// rebuilt as their entry says, anything else a generic defect.
pub(crate) fn failure(policy: &Policy, exit: &Value) -> Value {
    let reasons: Vec<Value> = match exit["cause"].as_array() {
        Some(reasons) if exit["_tag"] == "Failure" && !reasons.is_empty() => reasons
            .iter()
            .map(|reason| failure_reason(policy, reason))
            .collect(),
        _ => vec![generic_reason()],
    };
    json!({"_tag": "Failure", "cause": reasons})
}

fn failure_reason(policy: &Policy, reason: &Value) -> Value {
    match reason["_tag"].as_str() {
        Some("Interrupt") => {
            let mut interrupt = Map::new();
            interrupt.insert("_tag".into(), json!("Interrupt"));
            if let Some(fiber) = reason["fiberId"].as_u64() {
                interrupt.insert("fiberId".into(), json!(fiber));
            }
            Value::Object(interrupt)
        }
        Some("Fail") => client_error(policy, &reason["error"])
            .map(|error| json!({"_tag": "Fail", "error": error}))
            .unwrap_or_else(generic_reason),
        _ => generic_reason(),
    }
}

fn client_error(policy: &Policy, error: &Value) -> Option<Value> {
    let tag = error["_tag"].as_str()?;
    let (_, kept) = CLIENT_ERRORS.iter().find(|(t, _)| *t == tag)?;
    let mut rebuilt = Map::new();
    rebuilt.insert("_tag".into(), json!(tag));
    match kept {
        Kept::Fields(fields) => {
            let message = error["failure"]
                .as_str()
                .and_then(failure_message)
                .unwrap_or(GENERIC_FAILURE);
            rebuilt.insert("message".into(), json!(message));
            for field in *fields {
                if let Some(value) = error.get(*field).filter(|v| v.is_string()) {
                    rebuilt.insert((*field).into(), value.clone());
                }
            }
        }
        Kept::Git { command } => git_error(policy, error, *command, &mut rebuilt),
    }
    Some(Value::Object(rebuilt))
}

/// T3's fixed file and listing reasons (`ProjectFileFailure`, `ProjectEntriesFailure`), worded.
fn failure_message(failure: &str) -> Option<&'static str> {
    Some(match failure {
        "workspace_path_outside_root" | "resolved_path_outside_root" => {
            "That path is outside the project."
        }
        "path_not_file" => "That is not a file.",
        "binary_file" => "That is a binary file.",
        "operation_failed" => "The host's computer could not read or write that file.",
        "workspace_root_not_found" => "The project's folder is missing on the host's computer.",
        "workspace_root_create_failed" => {
            "The host's computer could not create the project's folder."
        }
        "workspace_root_stat_failed" | "workspace_root_not_directory" => {
            "The project's folder can't be read on the host's computer."
        }
        "search_index_create_failed" | "search_index_search_failed" => {
            "The host's computer could not search this project."
        }
        "search_index_scan_timed_out" => {
            "Searching this project took too long on the host's computer."
        }
        "directory_list_failed" => "The host's computer could not list this folder.",
        _ => return None,
    })
}

/// A `GitCommandError` or `GitManagerError`, which T3 Code shows as `Git command failed in
/// <operation> (<cwd>): <detail> (<reason>)`. T3 already keeps Git's output out of `detail`
/// (it can echo credentials), but `detail` and `cwd` still name host paths: a path outside the
/// share, or a remote with credentials, is withheld or stripped; identifiers that are not plain
/// words become `git`; `reason` is one of T3's fixed reasons or left out.
fn git_error(policy: &Policy, error: &Value, command: bool, rebuilt: &mut Map<String, Value>) {
    let text = |key: &str| error[key].as_str().unwrap_or_default();
    let mut keys = vec!["operation"];
    if command {
        keys.push("command");
    }
    for key in keys {
        let word = text(key);
        let plain = !word.is_empty()
            && word.len() <= 120
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c));
        rebuilt.insert(key.into(), json!(if plain { word } else { "git" }));
    }
    let cwd = text("cwd");
    let folder = policy.sandbox().resolve(cwd);
    rebuilt.insert(
        "cwd".into(),
        json!(if folder.is_some() {
            cwd
        } else {
            OUTSIDE_FOLDER
        }),
    );
    let places = Places::new(policy, folder.as_deref());
    let detail = scrubbed(&places, text("detail")).unwrap_or_else(|| WITHHELD_DETAIL.to_owned());
    rebuilt.insert("detail".into(), json!(detail));
    let reason = text("reason");
    if !reason.is_empty() && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        rebuilt.insert("reason".into(), json!(reason));
    }
}

/// What a Git error's paths may name: what the share opens. A relative path is Git's, from its
/// folder or from its repository's top: it must lie inside from both (from neither when the
/// folder is outside).
struct Places<'p, 'a> {
    policy: &'p Policy<'a>,
    bases: Vec<String>,
}

impl<'p, 'a> Places<'p, 'a> {
    fn new(policy: &'p Policy<'a>, folder: Option<&Path>) -> Self {
        let bases = folder
            .into_iter()
            .flat_map(|folder| [Some(folder), repository_top(folder)])
            .flatten()
            .map(|base| base.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        Places { policy, bases }
    }

    fn shows(&self, path: &str) -> bool {
        let sandbox = self.policy.sandbox();
        if host_path(path) {
            sandbox.resolve(path).is_some()
        } else {
            !self.bases.is_empty()
                && self
                    .bases
                    .iter()
                    .all(|base| sandbox.resolve_in(base, path).is_some())
        }
    }
}

/// `detail` token by token (a word, or a quoted span): paths only where they lie inside the
/// share, remotes without their credentials. An unquoted absolute path may go on past a space
/// (`/x/shared Other/y`): with the word after it, it must lie inside too. `None` if some token
/// can't be shown so.
fn scrubbed(places: &Places, detail: &str) -> Option<String> {
    let mut out = String::with_capacity(detail.len());
    let mut rest = detail;
    let mut open_path: Option<&str> = None;
    while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
        let gap = &rest[..start];
        out.push_str(gap);
        rest = &rest[start..];
        let (token, quoted) = next_token(rest);
        rest = &rest[token.len()..];
        let opened = token.trim_start_matches(['(', '[', '{', '<']);
        let core = if quoted {
            &opened[1..opened.len() - 1]
        } else {
            opened
                .trim_start_matches(['\'', '"', '`'])
                .trim_end_matches([
                    '\'', '"', '`', ')', ']', '}', '>', ',', ';', ':', '.', '!', '?',
                ])
        };
        if let Some(path) = open_path.take()
            && !gap.contains('\n')
            && !places.shows(&format!("{path}{gap}{core}"))
        {
            return None;
        }
        let at = token.find(core).unwrap_or_default();
        let shown = scrubbed_word(places, core)?;
        out.push_str(&format!(
            "{}{shown}{}",
            &token[..at],
            &token[at + core.len()..]
        ));
        // Only a path nothing ended goes on.
        if !quoted && host_path(core) && token.ends_with(core) {
            open_path = Some(core);
        }
    }
    out.push_str(rest);
    Some(out)
}

/// The token `text` starts with: a span quoted with `'`, `"` or `` ` `` that closes on its
/// line (whether it was), else a word.
fn next_token(text: &str) -> (&str, bool) {
    let opener = text.trim_start_matches(['(', '[', '{', '<']);
    let skipped = text.len() - opener.len();
    if let Some(quote) = opener
        .chars()
        .next()
        .filter(|c| ['\'', '"', '`'].contains(c))
    {
        let line = &opener[1..opener.find('\n').unwrap_or(opener.len())];
        if let Some(close) = line.find(quote) {
            return (&text[..skipped + close + 2], true);
        }
    }
    (
        &text[..text.find(char::is_whitespace).unwrap_or(text.len())],
        false,
    )
}

/// A token as shown: a remote without its credentials (anything with `@` that is not one is
/// withheld), a path only inside the share, anything else as is.
fn scrubbed_word(places: &Places, core: &str) -> Option<String> {
    if core.contains('@') || core.contains("://") {
        return public_remote(core);
    }
    let path_like = host_path(core) || core.contains(['/', '\\']) || core.starts_with('.');
    (!path_like || places.shows(core)).then(|| core.to_owned())
}

/// Whether `word` reads as a path on the host: absolute, home-relative or a network path.
fn host_path(word: &str) -> bool {
    let bytes = word.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    word.starts_with(['/', '~', '\\']) || drive
}

fn generic_reason() -> Value {
    json!({"_tag": "Die", "defect": GENERIC_FAILURE})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::Host;

    fn fail(error: Value) -> Value {
        json!({"_tag": "Failure", "cause": [{"_tag": "Fail", "error": error}]})
    }

    fn shown(host: &Host, error: Value) -> Value {
        failure(&host.policy(), &fail(error))["cause"][0]["error"].clone()
    }

    #[test]
    fn failures_keep_only_what_the_client_acts_on() {
        let host = Host::new();
        let exit = json!({"_tag": "Failure", "cause": [
            {"_tag": "Fail", "error": {"_tag": "ProjectReadFileError", "failure": "path_not_file",
                "message": "Failed to read '/Users/host/secret' resolved to /etc/x", "resolvedPath": "/etc/x", "cause": {"stack": "s"}}},
            {"_tag": "Fail", "error": {"_tag": "OrchestrationSearchThreadsError", "message": "secret of t-hidden"}},
            {"_tag": "Die", "defect": "TypeError at /Users/host/app.js"},
            {"_tag": "Interrupt", "fiberId": 12},
            {"_tag": "Mystery", "data": "x"},
        ]});
        assert_eq!(
            failure(&host.policy(), &exit),
            json!({"_tag": "Failure", "cause": [
                {"_tag": "Fail", "error": {"_tag": "ProjectReadFileError", "message": "That is not a file.", "failure": "path_not_file"}},
                {"_tag": "Die", "defect": GENERIC_FAILURE},
                {"_tag": "Die", "defect": GENERIC_FAILURE},
                {"_tag": "Interrupt", "fiberId": 12},
                {"_tag": "Die", "defect": GENERIC_FAILURE},
            ]})
        );
        for malformed in [
            json!({"_tag": "Failure", "cause": []}),
            json!({"_tag": "Other"}),
            json!(null),
        ] {
            assert_eq!(
                failure(&host.policy(), &malformed),
                json!({"_tag": "Failure", "cause": [{"_tag": "Die", "defect": GENERIC_FAILURE}]})
            );
        }
    }

    #[test]
    fn write_and_listing_failures_say_why_without_paths() {
        let host = Host::new();
        let write = shown(
            &host,
            json!({"_tag": "ProjectWriteFileError", "cwd": "/Users/host/p", "relativePath": "a",
                "failure": "operation_failed", "operation": "make-directory", "operationPath": "/Users/host/p/a",
                "resolvedPath": "/Users/host/p/a", "message": "Failed to write '/Users/host/p/a'.", "cause": {"code": "EACCES"}}),
        );
        assert_eq!(
            write,
            json!({"_tag": "ProjectWriteFileError", "message": "The host's computer could not read or write that file.",
                "failure": "operation_failed", "operation": "make-directory"})
        );
        let list = shown(
            &host,
            json!({"_tag": "ProjectListEntriesError", "cwd": "/Users/host/p", "failure": "directory_list_failed",
                "normalizedCwd": "/Users/host/p", "detail": "EACCES /Users/host/p/x", "message": "Failed in '/Users/host/p'."}),
        );
        assert_eq!(
            list,
            json!({"_tag": "ProjectListEntriesError", "message": "The host's computer could not list this folder.",
                "failure": "directory_list_failed"})
        );
        // A reason T3 adds later reads as the generic failure.
        let future = shown(
            &host,
            json!({"_tag": "ProjectListEntriesError", "failure": "new_reason", "message": "/Users/host"}),
        );
        assert_eq!(future["message"], GENERIC_FAILURE);
    }

    /// Git names files from its repository's top: for a project inside a larger repository, or
    /// a project nesting an unshared one, a relative path can lie outside the share.
    #[test]
    fn git_failures_judge_relative_paths_from_the_repository() {
        let mut host = Host::new();
        host.repository("");
        let shared = host.path("shared");
        let git = |host: &Host, detail: &str| {
            shown(
                host,
                json!({"_tag": "GitCommandError", "operation": "GitVcsDriver.commit", "command": "git commit",
                    "cwd": shared, "detail": detail}),
            )["detail"]
                .clone()
        };
        let outer = "Cannot commit with unresolved merge conflicts in services/secret/x.rs.";
        assert_eq!(git(&host, outer), WITHHELD_DETAIL);
        let inner = "Cannot commit with unresolved merge conflicts in shared/src/lib.rs.";
        assert_eq!(git(&host, inner), inner);

        host.repository("shared");
        std::fs::create_dir_all(host.root.join("shared/payments")).unwrap();
        let nested = crate::fixtures::project_shell("p-payments", &host.path("shared/payments"));
        host.world
            .apply_shell_item(
                &json!({"kind": "project.updated", "sequence": 30, "project": nested}),
            )
            .unwrap();
        assert_eq!(
            git(&host, "conflicts in payments/ledger.rs"),
            WITHHELD_DETAIL
        );
        assert_eq!(
            git(&host, "conflicts in src/lib.rs"),
            "conflicts in src/lib.rs"
        );
        // From a folder outside the share, no relative path shows.
        let outside = shown(
            &host,
            json!({"_tag": "GitManagerError", "operation": "x", "cwd": host.path("other"),
                "detail": "conflicts in src/lib.rs"}),
        );
        assert_eq!(outside["detail"], WITHHELD_DETAIL);
    }

    #[test]
    fn git_failures_keep_their_message_scrubbed() {
        let host = Host::new();
        let shared = host.path("shared");
        let git = |cwd: &str, detail: &str| {
            shown(
                &host,
                json!({"_tag": "GitCommandError", "operation": "GitVcsDriver.commit", "command": "git commit",
                    "cwd": cwd, "argumentCount": 4, "exitCode": 1, "reason": "push_rejected_non_fast_forward",
                    "detail": detail, "cause": {"stderr": "https://user:token@forge/x"}}),
            )
        };
        assert_eq!(
            git(
                &shared,
                "Cannot commit with unresolved merge conflicts in src/lib.rs. Resolve them, then commit."
            ),
            json!({"_tag": "GitCommandError", "operation": "GitVcsDriver.commit", "command": "git commit",
                "cwd": shared, "detail": "Cannot commit with unresolved merge conflicts in src/lib.rs. Resolve them, then commit.",
                "reason": "push_rejected_non_fast_forward"})
        );
        let inside = format!("fatal: '{shared}/src' contains modified or untracked files.");
        assert_eq!(git(&shared, &inside)["detail"], inside);
        for outside in [
            format!("fatal: '{}' contains modified files.", host.path("other")),
            format!("fatal: '{shared}/../other/secret.txt' is dirty"),
            "fatal: '/Users/host/My Project/wt' is locked".to_owned(),
            "is already used by worktree at ~/elsewhere".to_owned(),
            "fatal: '\\\\server\\share\\x' is locked".to_owned(),
            "remote file:///Users/host/mirror.git rejected".to_owned(),
        ] {
            assert_eq!(
                git(&shared, &outside)["detail"],
                WITHHELD_DETAIL,
                "{outside}"
            );
        }
        assert_eq!(
            git(
                &shared,
                "Could not push to https://user:token@forge.example/x/y.git?auth=1 (rejected)."
            )["detail"],
            "Could not push to https://forge.example/x/y.git (rejected)."
        );
        assert_eq!(
            git(&shared, "Could not reach deploy@forge.example:x/y.git.")["detail"],
            "Could not reach forge.example:x/y.git."
        );
        assert_eq!(git(&host.path("other"), "x")["cwd"], OUTSIDE_FOLDER);
        assert_eq!(git("/Users/host", "x")["cwd"], OUTSIDE_FOLDER);

        // Relative paths are Git's, judged from its folder; `..` never passes.
        for relative in ["conflicts in ../other/secret.txt", "see ./../other"] {
            assert_eq!(
                git(&shared, relative)["detail"],
                WITHHELD_DETAIL,
                "{relative}"
            );
        }
        let quoted = format!("fatal: '{shared}/src/a b.rs' is dirty");
        assert_eq!(git(&shared, &quoted)["detail"], quoted);
        // A folder beside the share whose name starts like it, quoted or not.
        for beside in [
            format!("fatal: {shared} Other/x is locked"),
            format!("fatal: '{shared} Other/x' is locked"),
        ] {
            assert_eq!(git(&shared, &beside)["detail"], WITHHELD_DETAIL, "{beside}");
        }
        let ended = format!("fatal: {shared}: not clean, see src/lib.rs");
        assert_eq!(git(&shared, &ended)["detail"], ended);
        // Anything with `@` that is no remote the parser understood.
        for secret in [
            "auth failed for user:token@forge.example",
            "auth failed for token@forge.example",
            "contact host@example.com",
            "fatal: 'user:token@forge.example' denied",
        ] {
            assert_eq!(git(&shared, secret)["detail"], WITHHELD_DETAIL, "{secret}");
        }

        let manager = shown(
            &host,
            json!({"_tag": "GitManagerError", "operation": "runStackedAction", "cwd": shared,
                "detail": "main is the base branch. Check out a feature branch to create a pull request.",
                "cause": {"x": 1}}),
        );
        assert_eq!(
            manager,
            json!({"_tag": "GitManagerError", "operation": "runStackedAction", "cwd": shared,
                "detail": "main is the base branch. Check out a feature branch to create a pull request."})
        );
        let odd = shown(
            &host,
            json!({"_tag": "GitCommandError", "operation": "op /Users/host", "command": "git -c x=/tmp/y",
                "cwd": shared, "detail": "x", "reason": "Not A Reason"}),
        );
        assert_eq!(
            odd,
            json!({"_tag": "GitCommandError", "operation": "git", "command": "git", "cwd": shared, "detail": "x"})
        );
    }
}
