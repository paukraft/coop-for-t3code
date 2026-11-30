//! T3 Code's environment scopes ("permissions") and the subset a friend is granted.

use crate::grant::{Cap, Grant, Preset, TerminalAccess};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    OrchestrationRead,
    OrchestrationOperate,
    SettingsWrite,
    ProvidersManage,
    EnvironmentMaintain,
    PreviewOperate,
    DiagnosticsRead,
    TerminalRead,
    TerminalOperate,
    FilesystemRead,
    FilesystemWrite,
    SourceControlWrite,
    AccessRead,
    AccessWrite,
    RelayRead,
    RelayWrite,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::OrchestrationRead => "orchestration:read",
            Scope::OrchestrationOperate => "orchestration:operate",
            Scope::SettingsWrite => "settings:write",
            Scope::ProvidersManage => "providers:manage",
            Scope::EnvironmentMaintain => "environment:maintain",
            Scope::PreviewOperate => "preview:operate",
            Scope::DiagnosticsRead => "diagnostics:read",
            Scope::TerminalRead => "terminal:read",
            Scope::TerminalOperate => "terminal:operate",
            Scope::FilesystemRead => "filesystem:read",
            Scope::FilesystemWrite => "filesystem:write",
            Scope::SourceControlWrite => "source-control:write",
            Scope::AccessRead => "access:read",
            Scope::AccessWrite => "access:write",
            Scope::RelayRead => "relay:read",
            Scope::RelayWrite => "relay:write",
        }
    }

    /// The scope older clients know this one by. Denials and `scopes` stay in that vocabulary;
    /// `requiredPermission` and `permissions` carry the exact one (T3's `authScopeRequiredResponse`).
    pub fn legacy(self) -> Scope {
        match self {
            Scope::FilesystemRead | Scope::DiagnosticsRead => Scope::OrchestrationRead,
            Scope::SettingsWrite
            | Scope::ProvidersManage
            | Scope::EnvironmentMaintain
            | Scope::PreviewOperate
            | Scope::SourceControlWrite
            | Scope::FilesystemWrite => Scope::OrchestrationOperate,
            Scope::TerminalRead => Scope::TerminalOperate,
            other => other,
        }
    }

    /// Whether older clients know this scope by its own name.
    pub fn in_legacy_vocabulary(self) -> bool {
        self.legacy() == self
    }
}

/// What a friend's T3 Code believes it may do: one set for the whole environment, the union
/// over the project grants in force, "everything" among them ([`Grant::grants`]; T3 Code gates
/// its UI per environment). The client hides or disables UI by these, so they must never claim
/// more than some grant allows; the proxy re-checks every call against the project it targets.
/// Capabilities the approval cap holds off are left out.
pub fn effective_scopes(grant: &Grant) -> Vec<Scope> {
    let mut scopes = vec![Scope::OrchestrationRead, Scope::FilesystemRead];
    let replies = grant.grants().any(|p| p.most().preset >= Preset::Reply);
    if replies || grant.allows_anywhere(Cap::Organize) || grant.allows_anywhere(Cap::GitLocal) {
        scopes.push(Scope::OrchestrationOperate);
    }
    if grant.allows_anywhere(Cap::Files) {
        scopes.push(Scope::FilesystemWrite);
    }
    if grant.allows_anywhere(Cap::GitLocal) {
        scopes.push(Scope::SourceControlWrite);
    }
    if !grant.paused {
        match grant.terminal {
            TerminalAccess::Off => {}
            TerminalAccess::View => scopes.push(Scope::TerminalRead),
            TerminalAccess::Control => scopes.extend([Scope::TerminalRead, Scope::TerminalOperate]),
        }
    }
    scopes.sort();
    scopes
}

/// `scopes` (legacy vocabulary only) and `permissions` (exact), as T3's auth responses carry them.
fn scope_fields(scopes: &[Scope]) -> (Value, Value) {
    let legacy: Vec<_> = scopes
        .iter()
        .filter(|s| s.in_legacy_vocabulary())
        .map(|s| s.as_str())
        .collect();
    let exact: Vec<_> = scopes.iter().map(|s| s.as_str()).collect();
    (json!(legacy), json!(exact))
}

/// Rewrites a `GET /api/auth/session` body to the friend's scopes. Fails closed: a body that is
/// not an object becomes an unauthenticated session.
pub fn rewrite_auth_session(body: &mut Value, scopes: &[Scope]) {
    let Some(session) = body.as_object_mut() else {
        *body = json!({"authenticated": false});
        return;
    };
    // The host's own session id names the host's credential, not the friend's.
    session.remove("sessionId");
    if session.get("authenticated") != Some(&Value::Bool(true)) {
        session.remove("scopes");
        session.remove("permissions");
        return;
    }
    let (legacy, exact) = scope_fields(scopes);
    session.insert("scopes".into(), legacy);
    session.insert("permissions".into(), exact);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grant::test_support::everything;
    use crate::grant::test_support::{cap_all, grant_with, project, with_access};
    use crate::grant::{ChatScope, OrganizeAccess, ProjectAccess};

    #[test]
    fn read_only_friend_gets_read_scopes_only() {
        let grant = grant_with([("p1", project(Preset::ReadOnly, ChatScope::All))]);
        assert_eq!(
            effective_scopes(&grant),
            vec![Scope::OrchestrationRead, Scope::FilesystemRead]
        );
    }

    #[test]
    fn reply_adds_operate_but_never_direct_file_writes() {
        let mut grant = grant_with([
            ("p1", project(Preset::ReadOnly, ChatScope::All)),
            ("p2", project(Preset::ReplyAndNewChats, ChatScope::All)),
        ]);
        assert_eq!(
            effective_scopes(&grant),
            vec![
                Scope::OrchestrationRead,
                Scope::OrchestrationOperate,
                Scope::FilesystemRead
            ]
        );
        cap_all(&mut grant);
        assert!(effective_scopes(&grant).contains(&Scope::OrchestrationOperate));
    }

    #[test]
    fn terminal_access_maps_to_terminal_scopes() {
        let mut grant = grant_with([]);
        grant.terminal = TerminalAccess::View;
        assert_eq!(
            effective_scopes(&grant),
            vec![
                Scope::OrchestrationRead,
                Scope::TerminalRead,
                Scope::FilesystemRead
            ]
        );
        grant.terminal = TerminalAccess::Control;
        assert!(effective_scopes(&grant).contains(&Scope::TerminalOperate));
    }

    #[test]
    fn paused_friend_keeps_only_base_reads() {
        let mut grant = grant_with([("p", project(Preset::ReplyAndNewChats, ChatScope::All))]);
        grant.terminal = TerminalAccess::Control;
        grant.paused = true;
        assert_eq!(
            effective_scopes(&grant),
            vec![Scope::OrchestrationRead, Scope::FilesystemRead]
        );
    }

    #[test]
    fn never_grants_management_scopes() {
        let mut grant = grant_with([("p", with_access(everything(), ChatScope::All))]);
        grant.terminal = TerminalAccess::Control;
        let scopes = effective_scopes(&grant);
        for forbidden in [
            Scope::SettingsWrite,
            Scope::ProvidersManage,
            Scope::AccessRead,
            Scope::AccessWrite,
            Scope::RelayRead,
            Scope::RelayWrite,
            Scope::EnvironmentMaintain,
            Scope::DiagnosticsRead,
            Scope::PreviewOperate,
        ] {
            assert!(!scopes.contains(&forbidden), "{forbidden:?}");
        }
    }

    #[test]
    fn capabilities_add_their_scopes_as_a_union() {
        let organize = ProjectAccess {
            organize: OrganizeAccess::Tidy,
            ..ProjectAccess::default()
        };
        let grant = grant_with([
            ("p1", with_access(organize, ChatScope::All)),
            ("p2", project(Preset::ReadOnly, ChatScope::All)),
        ]);
        assert_eq!(
            effective_scopes(&grant),
            vec![
                Scope::OrchestrationRead,
                Scope::OrchestrationOperate,
                Scope::FilesystemRead
            ],
            "organizing operates, without writing anything"
        );
        let grant = grant_with([
            ("p1", project(Preset::ReadOnly, ChatScope::All)),
            ("p2", with_access(everything(), ChatScope::All)),
        ]);
        assert_eq!(
            effective_scopes(&grant),
            vec![
                Scope::OrchestrationRead,
                Scope::OrchestrationOperate,
                Scope::FilesystemRead,
                Scope::FilesystemWrite,
                Scope::SourceControlWrite,
            ]
        );
    }

    #[test]
    fn the_approval_cap_leaves_out_what_bypasses_the_agent() {
        let full = grant_with([("p", with_access(everything(), ChatScope::All))]);
        let mut grant = full.clone();
        cap_all(&mut grant);
        let scopes = effective_scopes(&grant);
        assert!(scopes.contains(&Scope::OrchestrationOperate));
        assert!(!scopes.contains(&Scope::FilesystemWrite));
        assert!(!scopes.contains(&Scope::SourceControlWrite));
        // Another project free of the cap brings them back, for itself.
        let mut grant = grant.join(grant_with([(
            "q",
            with_access(everything(), ChatScope::All),
        )]));
        assert!(effective_scopes(&grant).contains(&Scope::FilesystemWrite));
        grant = full;
        grant.paused = true;
        assert_eq!(
            effective_scopes(&grant),
            vec![Scope::OrchestrationRead, Scope::FilesystemRead]
        );
    }

    #[test]
    fn everything_counts_in_the_union() {
        let mut grant = Grant {
            all_projects: Some(with_access(everything(), ChatScope::All)),
            ..Grant::default()
        };
        assert!(effective_scopes(&grant).contains(&Scope::FilesystemWrite));
        grant.paused = true;
        assert_eq!(
            effective_scopes(&grant),
            vec![Scope::OrchestrationRead, Scope::FilesystemRead]
        );
    }

    #[test]
    fn auth_session_carries_legacy_scopes_and_exact_permissions() {
        let mut body = json!({
            "authenticated": true,
            "auth": {"policy": "loopback-browser"},
            "scopes": ["orchestration:read", "orchestration:operate", "access:write"],
            "permissions": ["orchestration:read", "settings:write"],
            "sessionId": "host-session",
        });
        rewrite_auth_session(
            &mut body,
            &[
                Scope::OrchestrationRead,
                Scope::FilesystemRead,
                Scope::TerminalRead,
            ],
        );
        assert_eq!(body["scopes"], json!(["orchestration:read"]));
        assert_eq!(
            body["permissions"],
            json!(["orchestration:read", "filesystem:read", "terminal:read"])
        );
        assert_eq!(body["auth"]["policy"], "loopback-browser");
        assert!(body.get("sessionId").is_none());
    }

    #[test]
    fn unauthenticated_or_malformed_session_grants_nothing() {
        let mut body = json!({"authenticated": false, "scopes": ["access:write"]});
        rewrite_auth_session(&mut body, &[Scope::OrchestrationRead]);
        assert!(body.get("scopes").is_none());
        let mut body = json!("nope");
        rewrite_auth_session(&mut body, &[Scope::OrchestrationRead]);
        assert_eq!(body, json!({"authenticated": false}));
    }
}
