//! The default-deny RPC table: every tag T3 Code's `/ws` serves (contracts `WS_METHODS` and
//! `ORCHESTRATION_V2_WS_METHODS`) with what a friend may do with it. Tags not listed are
//! refused like blocked ones, so RPCs T3 adds later stay closed until reviewed here.

use crate::grant::Cap;
use crate::scope::Scope;

/// How the proxy treats an RPC, for review and tests; `authorize` implements each.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcClass {
    /// Forwarded as is.
    Read,
    /// Forwarded; the answer is cut down to what the friend may see.
    FilteredRead,
    /// Names a thread the friend must see (and for terminals, the terminal grant).
    ThreadScoped,
    /// Names paths that must lie inside the sandbox.
    PathScoped,
    /// Changes state; needs the project's preset.
    WriteByPreset,
    /// Needs a capability on the one project everything it names belongs to.
    ByCapability,
    /// Answered by the proxy without reaching T3.
    Absorbed,
    /// A client self-report forwarded with only what T3 needs of it.
    Reported,
    /// Never available to friends.
    AlwaysBlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rpc {
    ServerProbe,
    ServerGetConfig,
    SubscribeServerConfig,
    SubscribeServerLifecycle,
    SubscribeShell,
    GetArchivedShellSnapshot,
    SearchThreads,
    GetThreadTitles,
    GetThreadLinkMetadata,
    SubscribeTerminalMetadata,
    SubscribeDiscoveredLocalServers,
    SubscribePreviewEvents,

    SubscribeThread,
    GetThreadProjection,
    GetTurnDiff,
    GetFullThreadDiff,
    GetTurnItem,
    SubscribeCommandOutput,
    SubscribePromptSuggestion,
    SearchThread,
    SearchThreadStream,
    GetThreadFamily,
    GetNativeChildWork,
    PreviewList,
    SubscribeWorktreeSetup,
    McpAppsToolInfo,
    McpAppsReadResource,
    TerminalObserve,
    TerminalOpen,
    TerminalAttach,
    TerminalWrite,
    TerminalResize,
    TerminalClear,
    TerminalClose,

    ProjectsListEntries,
    ProjectsListIgnoredFiles,
    ProjectsReadFile,
    ProjectsSearchContents,
    ProjectsSearchEntries,
    FilesystemBrowse,
    FilesystemGetMetadata,
    SubscribeVcsStatus,
    SubscribeVcsBranch,
    VcsRefreshBranch,
    VcsRefreshStatus,
    VcsListRefs,
    ReviewGetBranchCommits,
    ReviewGetDiffPreview,
    ReviewGetDiffFileContents,
    GetWorktreeThreadIds,
    ServerRefreshProviders,
    AssetsCreateUrl,

    DispatchCommand,
    LaunchThread,
    StopWorkflow,
    ForceStopThread,
    McpAppsCallTool,
    McpAppsUpdateModelContext,
    AssetsPersistChatAttachments,
    AttachmentsCreateUploadUrl,
    AttachmentsDelete,

    /// Client self-reports whose answer is void.
    Report,
    /// Whether the friend's T3 Code is in front of them: T3 only rescans the host's ports (and
    /// refreshes other background state) while some client is.
    ReportActivity,
    /// Automations run with the host's authority and none are the friend's: the truthful answer
    /// is an empty list, which T3 Code shows as nothing instead of an error.
    ScheduledTasksSubscribe,

    /// Allowed where a project grants its capability (`CappedRpc::cap`).
    Capped(CappedRpc),

    /// Refused with a scope friends never hold, close to the feature's own, so T3 Code marks
    /// the feature unavailable instead of retrying it.
    Blocked(Scope),
}

/// RPCs a capability gates. Each names one project's files or repository (and maybe a chat of
/// it); all it names must be that project's, and the project must grant `cap()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CappedRpc {
    WriteFile,
    CreateRef,
    SwitchRef,
    CreateWorktree,
    RemoveWorktree,
    Init,
    CancelWorktreeSetup,
    /// Commits; pushing and opening pull requests need more (see [`stacked_action`]).
    StackedAction,
    Pull,
    /// Looks a pull request up for a local checkout: what preparing it answers, nothing more.
    ResolvePullRequest,
    PreparePullRequestThread,
}

impl CappedRpc {
    /// The capability the RPC needs, with [`stacked_action`] the one place RPCs map to one.
    /// Whatever can reach a remote needs [`Cap::GitPush`]: a new worktree fetches and clones
    /// submodules with the host's credentials.
    pub fn cap(self) -> Cap {
        use CappedRpc::*;
        match self {
            WriteFile => Cap::Files,
            CreateRef | SwitchRef | RemoveWorktree | Init | CancelWorktreeSetup | StackedAction => {
                Cap::GitLocal
            }
            CreateWorktree | Pull | ResolvePullRequest | PreparePullRequestThread => Cap::GitPush,
        }
    }
}

/// What a `git.runStackedAction` action needs: committing is local, anything that pushes or
/// opens a pull request reaches the host's remotes. Unknown actions need what nobody has.
pub fn stacked_action(action: &str) -> Option<Cap> {
    match action {
        "commit" => Some(Cap::GitLocal),
        "push" | "create_pr" | "commit_push" | "commit_push_pr" => Some(Cap::GitPush),
        _ => None,
    }
}

/// Whether a `git.runStackedAction` action opens a pull request, or finds one open.
pub fn opens_pull_request(action: &str) -> bool {
    matches!(action, "create_pr" | "commit_push_pr")
}

#[cfg(test)]
impl Rpc {
    pub fn class(self) -> RpcClass {
        use Rpc::*;
        match self {
            ServerProbe => RpcClass::Read,
            ServerGetConfig
            | SubscribeServerConfig
            | SubscribeServerLifecycle
            | SubscribeShell
            | GetArchivedShellSnapshot
            | SearchThreads
            | GetThreadTitles
            | GetThreadLinkMetadata
            | SubscribeTerminalMetadata
            | SubscribeDiscoveredLocalServers
            | SubscribePreviewEvents => RpcClass::FilteredRead,
            SubscribeThread
            | GetThreadProjection
            | GetTurnDiff
            | GetFullThreadDiff
            | GetTurnItem
            | SubscribeCommandOutput
            | SubscribePromptSuggestion
            | SearchThread
            | SearchThreadStream
            | GetThreadFamily
            | GetNativeChildWork
            | PreviewList
            | SubscribeWorktreeSetup
            | McpAppsToolInfo
            | McpAppsReadResource
            | TerminalObserve
            | TerminalOpen
            | TerminalAttach
            | TerminalWrite
            | TerminalResize
            | TerminalClear
            | TerminalClose => RpcClass::ThreadScoped,
            ProjectsListEntries
            | ProjectsListIgnoredFiles
            | ProjectsReadFile
            | ProjectsSearchContents
            | ProjectsSearchEntries
            | FilesystemBrowse
            | FilesystemGetMetadata
            | SubscribeVcsStatus
            | SubscribeVcsBranch
            | VcsRefreshBranch
            | VcsRefreshStatus
            | VcsListRefs
            | ReviewGetBranchCommits
            | ReviewGetDiffPreview
            | ReviewGetDiffFileContents
            | GetWorktreeThreadIds
            | ServerRefreshProviders
            | AssetsCreateUrl => RpcClass::PathScoped,
            DispatchCommand
            | LaunchThread
            | StopWorkflow
            | ForceStopThread
            | McpAppsCallTool
            | McpAppsUpdateModelContext
            | AssetsPersistChatAttachments
            | AttachmentsCreateUploadUrl
            | AttachmentsDelete => RpcClass::WriteByPreset,
            Report | ScheduledTasksSubscribe => RpcClass::Absorbed,
            ReportActivity => RpcClass::Reported,
            Capped(_) => RpcClass::ByCapability,
            Blocked(_) => RpcClass::AlwaysBlocked,
        }
    }
}

pub fn lookup(tag: &str) -> Option<Rpc> {
    RPC_TABLE
        .iter()
        .find(|(t, _)| *t == tag)
        .map(|(_, rpc)| *rpc)
}

use CappedRpc::*;
use Rpc::*;
use Scope::*;

pub const RPC_TABLE: &[(&str, Rpc)] = &[
    // Orchestration.
    ("orchestration.dispatchCommand", DispatchCommand),
    ("orchestration.launchThread", LaunchThread),
    ("orchestration.subscribeShell", SubscribeShell),
    ("orchestration.subscribeThread", SubscribeThread),
    ("orchestration.getThreadProjection", GetThreadProjection),
    ("orchestration.getTurnDiff", GetTurnDiff),
    ("orchestration.getFullThreadDiff", GetFullThreadDiff),
    ("orchestration.getTurnItem", GetTurnItem),
    (
        "orchestration.subscribeCommandOutput",
        SubscribeCommandOutput,
    ),
    (
        "orchestration.subscribePromptSuggestion",
        SubscribePromptSuggestion,
    ),
    ("orchestration.searchThreads", SearchThreads),
    ("orchestration.searchThread", SearchThread),
    ("orchestration.searchThreadStream", SearchThreadStream),
    (
        "orchestration.getArchivedShellSnapshot",
        GetArchivedShellSnapshot,
    ),
    ("orchestration.getThreadFamily", GetThreadFamily),
    ("orchestration.getThreadTitles", GetThreadTitles),
    ("orchestration.getThreadLinkMetadata", GetThreadLinkMetadata),
    ("orchestration.getWorktreeThreadIds", GetWorktreeThreadIds),
    ("orchestration.getNativeChildWork", GetNativeChildWork),
    ("orchestration.stopWorkflow", StopWorkflow),
    ("orchestration.forceStopThread", ForceStopThread),
    // Rows the shell leaves out only when asked to; the proxy never lets it (see `shell`).
    (
        "orchestration.getOlderSettledThreads",
        Blocked(DiagnosticsRead),
    ),
    // Reads a file by path from a server-wide scripts root, not a thread's workspace.
    ("orchestration.getWorkflowScript", Blocked(SettingsWrite)),
    // Server.
    ("server.probe", ServerProbe),
    ("server.getConfig", ServerGetConfig),
    ("subscribeServerConfig", SubscribeServerConfig),
    ("subscribeServerLifecycle", SubscribeServerLifecycle),
    ("server.refreshProviders", ServerRefreshProviders),
    ("server.reportClientActivity", ReportActivity),
    ("server.getNpmRelease", Blocked(EnvironmentMaintain)),
    ("server.updateProvider", Blocked(ProvidersManage)),
    ("server.updateServer", Blocked(EnvironmentMaintain)),
    (
        "server.updateServerWithProgress",
        Blocked(EnvironmentMaintain),
    ),
    ("server.commitDesktopUpdate", Blocked(EnvironmentMaintain)),
    ("server.upsertKeybinding", Blocked(SettingsWrite)),
    ("server.removeKeybinding", Blocked(SettingsWrite)),
    ("server.runStorageCleanup", Blocked(SettingsWrite)),
    ("server.getStorageCleanupReport", Blocked(SettingsWrite)),
    ("server.getDatabaseStorage", Blocked(DiagnosticsRead)),
    ("server.reclaimDatabaseSpace", Blocked(EnvironmentMaintain)),
    ("server.getSettings", Blocked(SettingsWrite)),
    ("server.updateSettings", Blocked(SettingsWrite)),
    ("server.discoverSourceControl", Blocked(SourceControlWrite)),
    ("server.checkSecretSource", Blocked(SettingsWrite)),
    ("server.searchAcpRegistry", Blocked(ProvidersManage)),
    ("server.prepareAcpRegistryAgent", Blocked(ProvidersManage)),
    (
        "server.uninstallAcpRegistryManagedBinary",
        Blocked(ProvidersManage),
    ),
    ("server.acceptAcpRegistryUrlAuth", Blocked(ProvidersManage)),
    ("server.listAcpRegistrySessions", Blocked(ProvidersManage)),
    ("server.importAcpRegistrySession", Blocked(ProvidersManage)),
    ("server.deleteAcpRegistrySession", Blocked(ProvidersManage)),
    ("server.listAcpRegistryProviders", Blocked(ProvidersManage)),
    ("server.setAcpRegistryProvider", Blocked(ProvidersManage)),
    (
        "server.disableAcpRegistryProvider",
        Blocked(ProvidersManage),
    ),
    ("server.logoutAcpRegistry", Blocked(ProvidersManage)),
    ("server.getTraceDiagnostics", Blocked(DiagnosticsRead)),
    ("server.getProcessDiagnostics", Blocked(DiagnosticsRead)),
    ("server.getHostResources", Blocked(DiagnosticsRead)),
    ("server.getProcessResourceHistory", Blocked(DiagnosticsRead)),
    (
        "server.getResourceTelemetryHistory",
        Blocked(DiagnosticsRead),
    ),
    ("server.retryResourceTelemetry", Blocked(DiagnosticsRead)),
    ("server.checkOtlpEndpoint", Blocked(SettingsWrite)),
    ("server.listTextGeneratorModels", Blocked(SettingsWrite)),
    ("server.prepareTriage", Blocked(DiagnosticsRead)),
    ("server.signalProcess", Blocked(EnvironmentMaintain)),
    ("server.getUsageSummary", Blocked(DiagnosticsRead)),
    ("server.refreshUsageRates", Blocked(DiagnosticsRead)),
    ("subscribeAuthAccess", Blocked(AccessRead)),
    ("subscribeResourceTelemetry", Blocked(DiagnosticsRead)),
    ("peerLinks.list", Blocked(AccessRead)),
    ("peerLinks.link", Blocked(AccessWrite)),
    ("peerLinks.unlink", Blocked(AccessWrite)),
    ("peerLinks.answerRequest", Blocked(AccessWrite)),
    ("guestShare.create", Blocked(AccessWrite)),
    ("cloud.getRelayClientStatus", Blocked(RelayRead)),
    ("cloud.installRelayClient", Blocked(RelayWrite)),
    ("secrets.answerRequest", Blocked(SettingsWrite)),
    // Projects and files.
    ("projects.listEntries", ProjectsListEntries),
    ("projects.listIgnoredFiles", ProjectsListIgnoredFiles),
    ("projects.readFile", ProjectsReadFile),
    ("projects.searchContents", ProjectsSearchContents),
    ("projects.searchEntries", ProjectsSearchEntries),
    ("projects.writeFile", Capped(WriteFile)),
    ("projects.mutate", Blocked(SettingsWrite)),
    ("projects.ensureScratch", Blocked(SettingsWrite)),
    ("projects.createNew", Blocked(SettingsWrite)),
    ("projects.createFromThread", Blocked(SettingsWrite)),
    ("shell.openInEditor", Blocked(EnvironmentMaintain)),
    ("filesystem.browse", FilesystemBrowse),
    ("filesystem.getMetadata", FilesystemGetMetadata),
    ("agentSessions.scan", Blocked(ProvidersManage)),
    ("agentSessions.import", Blocked(ProvidersManage)),
    ("assets.createUrl", AssetsCreateUrl),
    (
        "assets.persistChatAttachments",
        AssetsPersistChatAttachments,
    ),
    ("attachments.createUploadUrl", AttachmentsCreateUploadUrl),
    ("attachments.delete", AttachmentsDelete),
    ("mcpApps.callTool", McpAppsCallTool),
    ("mcpApps.toolInfo", McpAppsToolInfo),
    ("mcpApps.readResource", McpAppsReadResource),
    ("mcpApps.updateModelContext", McpAppsUpdateModelContext),
    // Providers.
    ("provider.uploadFeedback", Blocked(ProvidersManage)),
    ("provider.auth.start", Blocked(ProvidersManage)),
    ("provider.consumeResetCredit", Blocked(ProvidersManage)),
    ("provider.auth.complete", Blocked(ProvidersManage)),
    (
        "provider.chatgpt.reconnect-profile",
        Blocked(ProvidersManage),
    ),
    ("provider.chatgpt.import-profile", Blocked(ProvidersManage)),
    (
        "provider.chatgpt.handoff.subscribe",
        Blocked(ProvidersManage),
    ),
    ("provider.auth.respond", Blocked(ProvidersManage)),
    ("provider.auth.cancel", Blocked(ProvidersManage)),
    ("provider.auth.removeMethod", Blocked(ProvidersManage)),
    ("provider.auth.logout", Blocked(ProvidersManage)),
    ("provider.auth.subscribe", Blocked(ProvidersManage)),
    ("provider.install.start", Blocked(ProvidersManage)),
    ("provider.install.cancel", Blocked(ProvidersManage)),
    ("provider.install.subscribe", Blocked(ProvidersManage)),
    ("provider.install.remove", Blocked(ProvidersManage)),
    // Source control.
    ("subscribeVcsStatus", SubscribeVcsStatus),
    ("subscribeVcsBranch", SubscribeVcsBranch),
    ("vcs.refreshBranch", VcsRefreshBranch),
    ("vcs.refreshStatus", VcsRefreshStatus),
    ("vcs.listRefs", VcsListRefs),
    ("vcs.pull", Capped(Pull)),
    ("vcs.createWorktree", Capped(CreateWorktree)),
    ("vcs.removeWorktree", Capped(RemoveWorktree)),
    ("vcs.createRef", Capped(CreateRef)),
    ("vcs.switchRef", Capped(SwitchRef)),
    ("vcs.init", Capped(Init)),
    ("git.runStackedAction", Capped(StackedAction)),
    ("git.resolvePullRequest", Capped(ResolvePullRequest)),
    (
        "git.preparePullRequestThread",
        Capped(PreparePullRequestThread),
    ),
    ("review.getBranchCommits", ReviewGetBranchCommits),
    ("review.getDiffPreview", ReviewGetDiffPreview),
    ("review.getDiffFileContents", ReviewGetDiffFileContents),
    ("subscribeWorktreeSetup", SubscribeWorktreeSetup),
    ("worktreeSetup.cancel", Capped(CancelWorktreeSetup)),
    (
        "sourceControl.lookupRepository",
        Blocked(SourceControlWrite),
    ),
    ("sourceControl.cloneRepository", Blocked(SourceControlWrite)),
    (
        "sourceControl.publishRepository",
        Blocked(SourceControlWrite),
    ),
    ("sourceControl.signInStart", Blocked(SettingsWrite)),
    ("sourceControl.signInWait", Blocked(SettingsWrite)),
    ("sourceControl.signInCancel", Blocked(SettingsWrite)),
    ("sourceControl.appAccess", Blocked(SourceControlWrite)),
    ("sourceControl.starred", Blocked(SourceControlWrite)),
    ("sourceControl.star", Blocked(SourceControlWrite)),
    ("projectClone.start", Blocked(SourceControlWrite)),
    ("projectClone.cancel", Blocked(SourceControlWrite)),
    ("projectClone.retry", Blocked(SourceControlWrite)),
    ("subscribeProjectClones", Blocked(SourceControlWrite)),
    // Pull requests and issues reach the host's forge credentials and every repository.
    ("pullRequests.list", Blocked(SourceControlWrite)),
    ("pullRequests.listStats", Blocked(SourceControlWrite)),
    ("pullRequests.filterOptions", Blocked(SourceControlWrite)),
    ("pullRequests.summary", Blocked(SourceControlWrite)),
    ("pullRequests.routing", Blocked(SourceControlWrite)),
    ("pullRequests.routingIdentity", Blocked(SourceControlWrite)),
    ("pullRequests.stack", Blocked(SourceControlWrite)),
    ("pullRequests.linkedThreads", Blocked(SourceControlWrite)),
    ("pullRequests.detail", Blocked(SourceControlWrite)),
    ("pullRequests.preview", Blocked(SourceControlWrite)),
    ("pullRequests.checks", Blocked(SourceControlWrite)),
    ("pullRequests.activity", Blocked(SourceControlWrite)),
    ("pullRequests.reviewGuide", Blocked(SourceControlWrite)),
    (
        "pullRequests.generateReviewGuide",
        Blocked(SourceControlWrite),
    ),
    ("pullRequests.threadComments", Blocked(SourceControlWrite)),
    ("pullRequests.diffFileContents", Blocked(SourceControlWrite)),
    ("pullRequests.filesViewed", Blocked(SourceControlWrite)),
    ("pullRequests.changeBreakdown", Blocked(SourceControlWrite)),
    ("pullRequests.setFilesViewed", Blocked(SourceControlWrite)),
    ("pullRequests.runAction", Blocked(SourceControlWrite)),
    ("pullRequests.update", Blocked(SourceControlWrite)),
    ("pullRequests.comment", Blocked(SourceControlWrite)),
    ("pullRequests.updateComment", Blocked(SourceControlWrite)),
    ("pullRequests.submitReview", Blocked(SourceControlWrite)),
    ("pullRequests.replyToThread", Blocked(SourceControlWrite)),
    (
        "pullRequests.setThreadResolution",
        Blocked(SourceControlWrite),
    ),
    ("pullRequests.setReaction", Blocked(SourceControlWrite)),
    ("pullRequests.invalidate", Report),
    ("pullRequests.reportState", Report),
    (
        "pullRequests.subscribeRefreshes",
        Blocked(SourceControlWrite),
    ),
    (
        "pullRequests.subscribeLinkedThreadRefreshes",
        Blocked(SourceControlWrite),
    ),
    (
        "pullRequests.reviewerCandidates",
        Blocked(SourceControlWrite),
    ),
    ("pullRequests.requestReviewers", Blocked(SourceControlWrite)),
    ("pullRequests.labelCandidates", Blocked(SourceControlWrite)),
    ("pullRequests.setLabels", Blocked(SourceControlWrite)),
    ("issues.list", Blocked(SourceControlWrite)),
    ("issues.detail", Blocked(SourceControlWrite)),
    ("issues.comments", Blocked(SourceControlWrite)),
    ("issues.templates", Blocked(SourceControlWrite)),
    ("issues.candidates", Blocked(SourceControlWrite)),
    ("issues.create", Blocked(SourceControlWrite)),
    ("issues.comment", Blocked(SourceControlWrite)),
    ("issues.update", Blocked(SourceControlWrite)),
    ("issues.setState", Blocked(SourceControlWrite)),
    ("issues.react", Blocked(SourceControlWrite)),
    ("issueTrackers.list", Blocked(SettingsWrite)),
    ("issueTrackers.connect", Blocked(SettingsWrite)),
    ("issueTrackers.bindProject", Blocked(SettingsWrite)),
    // Terminals.
    ("subscribeTerminalMetadata", SubscribeTerminalMetadata),
    ("terminal.observe", TerminalObserve),
    ("terminal.open", TerminalOpen),
    ("terminal.attach", TerminalAttach),
    ("terminal.write", TerminalWrite),
    ("terminal.resize", TerminalResize),
    ("terminal.clear", TerminalClear),
    ("terminal.close", TerminalClose),
    // Previews: listing only. Opening one drives a browser on the host.
    ("preview.list", PreviewList),
    ("subscribePreviewEvents", SubscribePreviewEvents),
    (
        "subscribeDiscoveredLocalServers",
        SubscribeDiscoveredLocalServers,
    ),
    ("preview.reportProfiles", Report),
    ("preview.reportStatus", Report),
    ("preview.open", Blocked(PreviewOperate)),
    ("preview.resize", Blocked(PreviewOperate)),
    ("preview.adjust", Blocked(PreviewOperate)),
    ("preview.close", Blocked(PreviewOperate)),
    ("preview.clearProfile", Blocked(PreviewOperate)),
    ("preview.stopLocalServer", Blocked(PreviewOperate)),
    // Devices: simulators and phones attached to the host.
    ("device.configure", Blocked(SettingsWrite)),
    ("device.list", Blocked(SettingsWrite)),
    ("device.testHost", Blocked(SettingsWrite)),
    ("device.easAccount", Blocked(SettingsWrite)),
    ("device.simlockIdentity", Blocked(SettingsWrite)),
    ("device.open", Blocked(SettingsWrite)),
    ("device.close", Blocked(SettingsWrite)),
    ("device.shutdown", Blocked(SettingsWrite)),
    ("device.detail", Blocked(SettingsWrite)),
    ("device.action", Blocked(SettingsWrite)),
    ("subscribeDeviceState", Blocked(SettingsWrite)),
    // Automations run with the host's authority on a schedule or webhook.
    ("scheduledTasks.subscribe", ScheduledTasksSubscribe),
    ("scheduledTasks.upsert", Blocked(SettingsWrite)),
    ("scheduledTasks.setEnabled", Blocked(SettingsWrite)),
    ("scheduledTasks.delete", Blocked(SettingsWrite)),
    ("scheduledTasks.runNow", Blocked(SettingsWrite)),
    ("scheduledTasks.rotateWebhookToken", Blocked(SettingsWrite)),
    (
        "scheduledTasks.listWebhookDeliveries",
        Blocked(SettingsWrite),
    ),
    ("scheduledTasks.getWebhookDelivery", Blocked(SettingsWrite)),
];

/// Never grantable: settings, providers, access, relay, maintenance and
/// diagnostics, project creation, account-wide forge and the workflow script read stay
/// refused whatever a friend is granted.
#[cfg(test)]
pub const NEVER: &[&str] = &[
    "server.getSettings",
    "server.updateSettings",
    "server.upsertKeybinding",
    "server.removeKeybinding",
    "server.runStorageCleanup",
    "server.getStorageCleanupReport",
    "server.getDatabaseStorage",
    "server.checkOtlpEndpoint",
    "server.checkSecretSource",
    "server.listTextGeneratorModels",
    "secrets.answerRequest",
    "server.updateProvider",
    "server.searchAcpRegistry",
    "server.prepareAcpRegistryAgent",
    "server.uninstallAcpRegistryManagedBinary",
    "server.acceptAcpRegistryUrlAuth",
    "server.listAcpRegistrySessions",
    "server.importAcpRegistrySession",
    "server.deleteAcpRegistrySession",
    "server.listAcpRegistryProviders",
    "server.setAcpRegistryProvider",
    "server.disableAcpRegistryProvider",
    "server.logoutAcpRegistry",
    "agentSessions.scan",
    "agentSessions.import",
    "subscribeAuthAccess",
    "peerLinks.list",
    "peerLinks.link",
    "peerLinks.unlink",
    "peerLinks.answerRequest",
    "guestShare.create",
    "cloud.getRelayClientStatus",
    "cloud.installRelayClient",
    "server.getNpmRelease",
    "server.updateServer",
    "server.updateServerWithProgress",
    "server.commitDesktopUpdate",
    "server.reclaimDatabaseSpace",
    "server.signalProcess",
    "server.getTraceDiagnostics",
    "server.getProcessDiagnostics",
    "server.getHostResources",
    "server.getProcessResourceHistory",
    "server.getResourceTelemetryHistory",
    "server.retryResourceTelemetry",
    "subscribeResourceTelemetry",
    "server.getUsageSummary",
    "server.refreshUsageRates",
    "server.prepareTriage",
    "projects.mutate",
    "projects.createNew",
    "projects.ensureScratch",
    "projects.createFromThread",
    "sourceControl.lookupRepository",
    "sourceControl.cloneRepository",
    "sourceControl.publishRepository",
    "sourceControl.signInStart",
    "sourceControl.signInWait",
    "sourceControl.signInCancel",
    "sourceControl.appAccess",
    "sourceControl.starred",
    "sourceControl.star",
    "projectClone.start",
    "projectClone.cancel",
    "projectClone.retry",
    "subscribeProjectClones",
    "server.discoverSourceControl",
    "shell.openInEditor",
    "orchestration.getWorkflowScript",
    "issueTrackers.list",
    "issueTrackers.connect",
    "issueTrackers.bindProject",
    "device.configure",
    "device.list",
    "device.testHost",
    "device.easAccount",
    "device.simlockIdentity",
    "device.open",
    "device.close",
    "device.shutdown",
    "device.detail",
    "device.action",
    "subscribeDeviceState",
    "preview.clearProfile",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn tags_are_unique() {
        let mut seen = HashSet::new();
        for (tag, _) in RPC_TABLE {
            assert!(seen.insert(*tag), "duplicate {tag}");
        }
    }

    #[test]
    fn unknown_tags_are_not_in_the_table() {
        for tag in [
            "",
            "server.probe ",
            "orchestration.subscribeshell",
            "orchestration.newThing",
            "toString",
            "__proto__",
        ] {
            assert_eq!(lookup(tag), None, "{tag:?}");
        }
    }

    #[test]
    fn never_grantable_rpcs_are_blocked() {
        for tag in NEVER {
            assert!(
                matches!(lookup(tag), Some(Rpc::Blocked(_))),
                "{tag} must be in the table, blocked"
            );
        }
        // Whole families, whatever T3 adds to them.
        for (tag, rpc) in RPC_TABLE {
            let family = [
                "provider.",
                "peerLinks.",
                "cloud.",
                "sourceControl.",
                "projectClone.",
                "issueTrackers.",
                "device.",
            ];
            if family.iter().any(|f| tag.starts_with(f)) || tag.contains("AcpRegistry") {
                assert!(matches!(rpc, Rpc::Blocked(_)), "{tag}");
            }
        }
    }

    #[test]
    fn capped_rpcs_map_to_their_capability() {
        let caps: Vec<_> = RPC_TABLE
            .iter()
            .filter_map(|(tag, rpc)| match rpc {
                Rpc::Capped(capped) => Some((*tag, capped.cap())),
                _ => None,
            })
            .collect();
        assert_eq!(
            caps,
            [
                ("projects.writeFile", Cap::Files),
                ("vcs.pull", Cap::GitPush),
                ("vcs.createWorktree", Cap::GitPush),
                ("vcs.removeWorktree", Cap::GitLocal),
                ("vcs.createRef", Cap::GitLocal),
                ("vcs.switchRef", Cap::GitLocal),
                ("vcs.init", Cap::GitLocal),
                ("git.runStackedAction", Cap::GitLocal),
                ("git.resolvePullRequest", Cap::GitPush),
                ("git.preparePullRequestThread", Cap::GitPush),
                ("worktreeSetup.cancel", Cap::GitLocal),
            ]
        );
        assert_eq!(stacked_action("commit"), Some(Cap::GitLocal));
        for push in ["push", "create_pr", "commit_push", "commit_push_pr"] {
            assert_eq!(stacked_action(push), Some(Cap::GitPush), "{push}");
        }
        assert_eq!(stacked_action("merge"), None);
    }
}
