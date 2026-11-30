//! The fields of a friend's requests that reach T3, as reviewed up to T3 Code v0.1.14. T3 ignores
//! fields it does not know, so its clients already work without those a server lacks. Dropping
//! the rest here does the same: what T3 adds later does nothing until it is reviewed, and newer
//! clients keep working.
//!
//! RPCs a capability gates (`capped`) and the host's organisation of its chats (`commands`)
//! refuse unknown fields instead: one may limit what is written or deleted.

use super::table::Rpc;
use serde_json::Value;

/// Cuts an object to `fields`. The rules check its form.
pub(crate) fn keep(value: &mut Value, fields: &[&str]) {
    if let Some(object) = value.as_object_mut() {
        object.retain(|key, _| fields.contains(&key.as_str()));
    }
}

/// Cuts what `parent` holds as `key` to `fields`.
pub(crate) fn keep_in(parent: &mut Value, key: &str, fields: &[&str]) {
    if let Some(value) = parent.get_mut(key) {
        keep(value, fields);
    }
}

/// Cuts a message's composer context. `guest` is kept only to be refused.
pub(crate) fn keep_context(message: &mut Value) {
    keep_in(message, "context", &["version", "guest", "records"]);
}

/// `ModelSelection`, with the `provider` older clients send for `instanceId`.
pub(crate) fn keep_model_selection(parent: &mut Value) {
    let fields = ["instanceId", "provider", "model", "options"];
    keep_in(parent, "modelSelection", &fields);
}

/// Cuts a request to the fields of its RPC.
pub(crate) fn keep_known(rpc: Rpc, payload: &mut Value) {
    if let Some(fields) = known(rpc) {
        keep(payload, fields);
    }
}

/// `None` where the RPC's own rules decide, or nothing of the request reaches T3.
fn known(rpc: Rpc) -> Option<&'static [&'static str]> {
    use Rpc::*;
    Some(match rpc {
        DispatchCommand | Capped(_) => return None,
        Report | ScheduledTasksSubscribe | Blocked(_) => return None,

        ServerProbe
        | ServerGetConfig
        | SubscribeServerLifecycle
        | GetArchivedShellSnapshot
        | SubscribeTerminalMetadata
        | SubscribePreviewEvents => &[],
        // Without `configuredUrls`: probing URLs the friend names would scan the host's network
        // for them.
        SubscribeDiscoveredLocalServers => &[],
        SubscribeServerConfig => &[
            "environmentThemes",
            "usageLimitSources",
            "usageLimitsCommand",
            "workspaceSnapshotsOnDemand",
            "providerCatalogsOnDemand",
            "providerCatalogDigests",
            "providerStatusDeltas",
        ],
        ServerRefreshProviders => &[
            "instanceId",
            "cwd",
            "fresh",
            "refreshModels",
            "modelCatalogOnly",
            "reloadSecrets",
            "workspaceSnapshotsOnDemand",
            "usageLimitsCommand",
            "providerCatalogsOnDemand",
            "omitProviders",
            "machineCatalog",
            "limitsOnly",
        ],
        ReportActivity => &[
            "environmentId",
            "clientId",
            "clientKind",
            "visible",
            "focused",
            "recentlyInteracted",
            "appState",
            "lowPowerMode",
            "scopes",
            "ttlMs",
            "observedAt",
        ],

        // Without what makes T3 send less than the whole visible shell: resuming from a cursor (a
        // resume replays only changes, so a share widened since would never show) and omitting
        // rows that the follow-up reads would then have to fetch past the filter.
        SubscribeShell => &["requestCompletionMarker"],
        SubscribeThread => &[
            "threadId",
            "afterSequence",
            "requestCompletionMarker",
            "acceptBoundedSnapshot",
            "acceptDeferredWork",
            "acceptCompactTurnItems",
            "acceptDedupedBodies",
            "acceptCompactIds",
        ],
        GetThreadProjection
        | SubscribePromptSuggestion
        | GetThreadFamily
        | GetNativeChildWork
        | PreviewList
        | SubscribeWorktreeSetup => &["threadId"],
        GetTurnDiff => &[
            "threadId",
            "fromTurnCount",
            "toTurnCount",
            "ignoreWhitespace",
        ],
        GetFullThreadDiff => &["threadId", "toTurnCount", "ignoreWhitespace"],
        GetTurnItem => &["threadId", "itemId", "revision"],
        SubscribeCommandOutput => &["threadId", "itemId"],
        // Without `olderSettledBefore`, which adds rows to the answer.
        SearchThreads => &[
            "query",
            "limit",
            "projectIds",
            "environmentLabel",
            "titlesOnly",
        ],
        SearchThread | SearchThreadStream => &[
            "threadId", "skills", "query", "index", "offset", "start", "theme",
        ],
        GetThreadTitles | GetThreadLinkMetadata => &["threadIds"],
        GetWorktreeThreadIds => &["worktreePath"],
        StopWorkflow => &["threadId", "subagentId"],
        ForceStopThread => &["threadId", "runId"],
        LaunchThread => &[
            "commandId",
            "createdBy",
            "creationSource",
            "threadId",
            "reuseExistingThread",
            "projectId",
            "title",
            "generateTitle",
            "modelSelection",
            "runtimeMode",
            "interactionMode",
            "workspaceStrategy",
            "initialMessage",
        ],

        ProjectsListEntries => &["cwd", "directoryPath"],
        ProjectsListIgnoredFiles => &["cwd", "query"],
        ProjectsReadFile => &["cwd", "relativePath", "allowMissing"],
        ProjectsSearchContents => &[
            "cwd",
            "query",
            "limit",
            "caseSensitive",
            "wholeWord",
            "useRegex",
        ],
        ProjectsSearchEntries => &["cwd", "query", "limit", "kind", "imageOnly"],
        FilesystemBrowse => &["partialPath", "cwd"],
        FilesystemGetMetadata => &["paths"],
        AssetsCreateUrl => &["resource"],
        AssetsPersistChatAttachments => &["threadId", "messageId", "attachments"],
        AttachmentsCreateUploadUrl => &["type", "name", "mimeType", "sizeBytes"],
        AttachmentsDelete => &["attachmentId"],

        McpAppsCallTool => &["threadId", "itemId", "name", "arguments"],
        McpAppsToolInfo => &["threadId", "itemId", "name"],
        McpAppsReadResource => &["threadId", "itemId", "uri"],
        McpAppsUpdateModelContext => &[
            "threadId",
            "itemId",
            "conversationThreadId",
            "content",
            "structuredContent",
        ],

        SubscribeVcsStatus => &["cwd", "includeRemote"],
        SubscribeVcsBranch | VcsRefreshBranch => &["cwd"],
        VcsRefreshStatus => &["cwd", "localOnly"],
        VcsListRefs => &[
            "cwd",
            "query",
            "cursor",
            "includeMatchingRemoteRefs",
            "refKind",
            "refresh",
            "limit",
        ],
        ReviewGetBranchCommits => &["cwd", "baseRef"],
        ReviewGetDiffPreview => &[
            "cwd",
            "baseRef",
            "commitSha",
            "ignoreWhitespace",
            "sourceKind",
            "trackedOnly",
            "metadataOnly",
            "file",
        ],
        ReviewGetDiffFileContents => &[
            "cwd",
            "sourceKind",
            "changeType",
            "baseRef",
            "headRef",
            "oldPath",
            "newPath",
        ],

        TerminalObserve => &["threadId", "terminalId", "supportsSnapshotSequenceState"],
        TerminalOpen => &[
            "threadId",
            "terminalId",
            "cwd",
            "worktreePath",
            "cols",
            "rows",
            "env",
            "providerInstanceId",
            "stopOnSettle",
        ],
        TerminalAttach => &[
            "threadId",
            "terminalId",
            "cwd",
            "worktreePath",
            "cols",
            "rows",
            "env",
            "providerInstanceId",
            "stopOnSettle",
            "restartIfNotRunning",
            "resume",
            "maxHistoryBytes",
            "supportsSnapshotSequenceState",
        ],
        TerminalWrite => &[
            "threadId",
            "terminalId",
            "data",
            "binary",
            "reply",
            "bracketedPaste",
            "plainWrite",
            "expectedPid",
        ],
        TerminalResize => &["threadId", "terminalId", "cols", "rows"],
        TerminalClear => &["threadId", "terminalId"],
        TerminalClose => &["threadId", "terminalId", "deleteHistory"],
    })
}
