//! Agents' tool calls. The friend's T3 Code forwards its agents' calls of T3's own tools (MCP
//! `tools/call` on `/mcp`) to the host, which runs them on its own T3 Code. A friend and their
//! agents are one principal: a call may do exactly what the friend may do in the app, judged by
//! the same rules as the app request it equals, and its answer is cut down to what the app shows
//! them.
//!
//! Driving it, for each `POST /mcp` the HTTP policy routes here ([`crate::http::HttpDecision::Mcp`]):
//! - [`judge`] the call's tool name and arguments with the friend's current [`Policy`] and
//!   [`Identity`] and the `t3-mode-limit` header it came with. A [`Judged::Forward`] goes to the
//!   host's `/mcp` with exactly the arguments and mode limit it carries, under the host's own MCP
//!   credential; a [`Judged::Answer`] is the whole answer.
//! - [`answer`] T3's result (its `content[].text` joined, and `isError`) with the call's
//!   [`Pending`] and the policy current then. A list the proxy pages itself may need T3's next
//!   page first ([`Answered::Next`]): send the same tool again with the arguments given, under
//!   the same mode limit, and answer that with the new [`Pending`]. Once [`Answered::Done`],
//!   apply its events before delivering its text.
//! - Deliver a [`ToolResult`] as the result `{"content": [{"type": "text", "text": …}],
//!   "isError": …}` and nothing else: the friend's T3 Code reads only that text, and T3's
//!   `structuredContent` carries everything the filter took out.
//!
//! Default deny (`table`): tools not listed, actions a multi-action tool does not list, and
//! arguments a tool does not list are refused. Refusals name nothing the friend cannot see:
//! a hidden chat or project reads as one that does not exist.

mod answer;
mod call;
mod table;

#[cfg(test)]
mod tests;

use crate::identity::Identity;
use crate::ids::is_canonical;
use crate::policy::{Denial, Policy};
use crate::rpc::{APPROVAL_REQUIRED, Event, GENERIC_FAILURE, Guard, malformed};
use crate::scope::Scope;
use answer::{Expect, Outcome};
use call::Call;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;

/// What becomes of one tool call.
#[derive(Debug, PartialEq)]
pub enum Judged {
    /// Send it to the host's `/mcp` as `tools/call` with these arguments and `t3-mode-limit`, and
    /// pass T3's result through [`answer`] with `pending`.
    Forward {
        arguments: Value,
        mode_limit: String,
        pending: Pending,
    },
    /// The answer, given here; T3 is not involved.
    Answer(ToolResult),
}

/// What a forwarded call's result is judged by: the rule its call was allowed under, and for a
/// list walked page by page, what earlier pages held.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    /// Re-checked against the policy current when the result arrives, as for app answers.
    guard: Guard,
    expect: Expect,
}

/// A tool result for the friend's T3 Code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResult {
    /// For `isError`. The text is then `{"code", "message"}` with one of T3's failure codes.
    pub is_error: bool,
    /// The JSON text, as T3 would put it in `content[0].text`.
    pub text: String,
    /// To apply before the text is delivered, as for a `Session`'s output.
    pub events: Vec<Event>,
}

/// Judges one `tools/call`: the tool's `name`, its `arguments` (an object, `{}` when the call had
/// none) and the request's `t3-mode-limit` header, if any.
pub fn judge(
    policy: &Policy,
    identity: &Identity,
    name: &str,
    arguments: Value,
    mode_limit: Option<&str>,
) -> Judged {
    judged(policy, identity, name, arguments, mode_limit)
        .unwrap_or_else(|failure| Judged::Answer(ToolResult::failure(&failure)))
}

fn judged(
    policy: &Policy,
    identity: &Identity,
    name: &str,
    mut arguments: Value,
    mode_limit: Option<&str>,
) -> Result<Judged, Failure> {
    // Nothing is shared while paused, not even the host's providers.
    if policy.grant.paused {
        return Err(Failure::denied(Denial::not_shared()));
    }
    let tool = table::lookup(name)
        .ok_or_else(|| Failure::denied(Denial::unavailable(Scope::OrchestrationOperate)))?;
    table::accepted(name, tool, &arguments)?;
    let limit = ModeLimit::parse(mode_limit)?;
    match call::authorize(policy, tool, &mut arguments)? {
        Call::Answer(value) => Ok(Judged::Answer(ToolResult::success(&value, Vec::new()))),
        Call::Forward {
            expect,
            guard,
            requires_approval,
        } => {
            scope_request_id(identity, &mut arguments)?;
            // The approval cap holds runs the friend starts in a capped project: T3 keeps them,
            // and the turns they set off, in approval mode. Other calls keep the friend's own
            // limit, so stopping, answering or organizing a chat that runs in a broader mode
            // stays possible, as in the app.
            Ok(Judged::Forward {
                arguments,
                mode_limit: limit.narrowed(requires_approval).to_string(),
                pending: Pending { guard, expect },
            })
        }
    }
}

/// What becomes of one of T3's results.
#[derive(Debug, PartialEq)]
pub enum Answered {
    /// The answer for the friend.
    Done(ToolResult),
    /// T3's next page is needed first: call the same tool again with these arguments, under
    /// the call's mode limit, and judge its result with `pending`. They are the arguments
    /// [`judge`] forwarded with only the page cursor changed (no list takes a
    /// `clientRequestId`, so nothing is namespaced twice).
    Next { arguments: Value, pending: Pending },
}

/// Judges T3's result for a call [`judge`] forwarded (or an [`Answered::Next`] page): `text` is
/// its `content[].text` joined, `is_error` its `isError`.
pub fn answer(
    pending: &Pending,
    policy: &Policy,
    identity: &Identity,
    text: &str,
    is_error: bool,
) -> Answered {
    match answered(pending, policy, identity, text, is_error) {
        Ok(Outcome::Done(value, events)) => Answered::Done(ToolResult::success(&value, events)),
        Ok(Outcome::Next(arguments, expect)) => Answered::Next {
            arguments,
            pending: Pending {
                guard: pending.guard.clone(),
                expect,
            },
        },
        Err(failure) => Answered::Done(ToolResult::failure(&failure)),
    }
}

fn answered(
    pending: &Pending,
    policy: &Policy,
    identity: &Identity,
    text: &str,
    is_error: bool,
) -> Result<Outcome, Failure> {
    // The share may have narrowed while the call ran.
    if policy.grant.paused {
        return Err(Failure::denied(Denial::not_shared()));
    }
    pending.guard.check(policy).map_err(Failure::denied)?;
    if is_error {
        return Err(answer::failure(&pending.expect, text));
    }
    let value = serde_json::from_str(text).map_err(|_| Failure::unexpected())?;
    answer::success(policy, identity, &pending.expect, value)
}

impl ToolResult {
    fn success(value: &Value, events: Vec<Event>) -> ToolResult {
        ToolResult {
            is_error: false,
            text: value.to_string(),
            events,
        }
    }

    /// As T3 encodes an `OrchestratorMcpFailure`; the friend's T3 Code reads its `code` and
    /// `message` (`PeerMcpClient`'s `decodeFailure`).
    fn failure(failure: &Failure) -> ToolResult {
        ToolResult {
            is_error: true,
            text: json!({"_tag": "OrchestratorMcpFailure", "code": failure.code,
                "message": failure.message})
            .to_string(),
            events: Vec::new(),
        }
    }
}

/// T3's `OrchestratorMcpFailure` codes, which the friend's T3 Code shows its agent as they are,
/// each with the one message the friend's agent gets for T3's failures of that code (see
/// `answer::failure`). The thread one is T3's own words for a chat a linked caller cannot
/// read, which the proxy also says of chats the friend cannot see.
const FAILURES: [(&str, &str); 16] = [
    (
        "capability_denied",
        "The host's T3 Code does not allow this.",
    ),
    ("parent_not_active", "The calling chat is not active."),
    (
        "provider_unavailable",
        "That provider is not available on the host.",
    ),
    (
        "model_unavailable",
        "That model is not available on the host.",
    ),
    (
        "runtime_mode_escalation_denied",
        "That runtime mode is broader than this call may use.",
    ),
    (
        "interaction_mode_escalation_denied",
        "That interaction mode is broader than this call may use.",
    ),
    ("task_not_found", "The task was not found."),
    ("task_not_cancellable", "The task cannot be cancelled."),
    ("thread_not_found", "The thread was not found."),
    ("run_not_found", "The run was not found."),
    (
        "thread_not_sendable",
        "The thread cannot take a message now.",
    ),
    (
        "thread_not_interruptible",
        "The thread has nothing to interrupt.",
    ),
    (
        "invalid_request",
        "The host's T3 Code refused this request as invalid.",
    ),
    ("orchestration_error", GENERIC_FAILURE),
    (
        "thread_credential_required",
        "This needs a calling T3 thread.",
    ),
    (
        "target_required",
        "Name the thread or project this is about.",
    ),
];

/// A refusal, in T3's own terms.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Failure {
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Failure {
        debug_assert!(FAILURES.iter().any(|(known, _)| *known == code));
        Failure {
            code,
            message: message.into(),
        }
    }

    /// `code` with its one message ([`FAILURES`]).
    fn fixed(code: &'static str) -> Failure {
        let (code, message) = FAILURES
            .iter()
            .find(|(known, _)| *known == code)
            .copied()
            .unwrap_or(("orchestration_error", GENERIC_FAILURE));
        Failure::new(code, message)
    }

    fn invalid(message: impl Into<String>) -> Failure {
        Failure::new("invalid_request", message)
    }

    /// An app rule's refusal: malformed input as T3 says it, anything else as denied.
    fn denied(denial: Denial) -> Failure {
        let code = if denial == malformed() {
            "invalid_request"
        } else {
            "capability_denied"
        };
        Failure::new(code, denial.message)
    }

    /// A chat the friend cannot see, said as of one that does not exist.
    fn thread_not_found() -> Failure {
        Failure::fixed("thread_not_found")
    }

    /// What T3 says of a project that does not exist, also said of one not shared.
    fn project_not_found(id: &str) -> Failure {
        Failure::invalid(format!("Project {id} was not found."))
    }

    /// T3 answered what the tool's success schema does not describe: refused, never passed on.
    fn unexpected() -> Failure {
        Failure::new(
            "orchestration_error",
            "The host's T3 Code answered in a form this share cannot check.",
        )
    }
}

/// `t3-mode-limit`: the runtime and interaction mode a call may at most use. It only narrows
/// what the credential carrying it allows, and the friend's T3 Code sends its calling agent's
/// own modes with every call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModeLimit<'a> {
    runtime: &'a str,
    interaction: &'a str,
}

/// T3's `RuntimeMode` values, from the narrowest.
const RUNTIME_MODES: [&str; 4] = [
    APPROVAL_REQUIRED,
    "auto-accept-edits",
    "auto",
    "full-access",
];
/// T3's `ProviderInteractionMode` values.
const INTERACTION_MODES: [&str; 2] = ["plan", "default"];

impl<'a> ModeLimit<'a> {
    /// No header narrows nothing: the host's credential is full access. A malformed one is
    /// refused, as T3 refuses it (`invalid_mode_limit`).
    fn parse(header: Option<&'a str>) -> Result<ModeLimit<'a>, Failure> {
        let Some(header) = header else {
            return Ok(ModeLimit {
                runtime: "full-access",
                interaction: "default",
            });
        };
        header
            .split_once('/')
            .filter(|(runtime, interaction)| {
                RUNTIME_MODES.contains(runtime) && INTERACTION_MODES.contains(interaction)
            })
            .map(|(runtime, interaction)| ModeLimit {
                runtime,
                interaction,
            })
            .ok_or_else(|| {
                Failure::invalid("t3-mode-limit must be <runtimeMode>/<interactionMode>.")
            })
    }

    /// Under the approval cap, runs go no further than approval mode, the narrowest there is.
    fn narrowed(self, requires_approval: bool) -> ModeLimit<'a> {
        if requires_approval {
            ModeLimit {
                runtime: APPROVAL_REQUIRED,
                ..self
            }
        } else {
            self
        }
    }
}

impl fmt::Display for ModeLimit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.runtime, self.interaction)
    }
}

/// T3 replays a call whose `clientRequestId` its MCP client used before: a launch answers with
/// the thread the first one made, a send with the first message. Every friend reaches T3 as the
/// host's one MCP client, so a friend reusing another friend's key would get that friend's
/// thread back. Keys are made the friend's own: a hash of their environment and the key, stable
/// for their retries and out of reach for anyone else's.
fn scope_request_id(identity: &Identity, arguments: &mut Value) -> Result<(), Failure> {
    let Some(arguments) = arguments.as_object_mut() else {
        return Err(Failure::denied(malformed()));
    };
    match arguments.get("clientRequestId") {
        None => Ok(()),
        // T3 reads a null optional field as absent.
        Some(Value::Null) => {
            arguments.remove("clientRequestId");
            Ok(())
        }
        Some(key) => {
            let key = key
                .as_str()
                .filter(|key| is_canonical(key))
                .ok_or_else(|| Failure::denied(malformed()))?;
            let scoped = scoped_request_id(identity, key);
            arguments.insert("clientRequestId".into(), Value::String(scoped));
            Ok(())
        }
    }
}

fn scoped_request_id(identity: &Identity, key: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"coop-for-t3code/client-request/v1");
    for part in [identity.environment_id.as_bytes(), key.as_bytes()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("coop:{hex}")
}
