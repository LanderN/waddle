# What Paseo's protocol carries for Paddock's chat

Paddock's chat items (`src/chat.rs`) mapped to the Paseo daemon's WebSocket protocol, which
`src/paseo.rs` speaks (ADR-0001). Paths are in the Paseo repository at tag `v0.20.2`, the daemon
this was checked against; `messages.ts` and `agent-types.ts` are in `packages/protocol/src/`, and
`claude/agent.ts` is `packages/server/src/server/agent/providers/claude/agent.ts`. "Live" means
seen working against a running daemon with a Claude agent, through Paddock or a raw socket.

## Connection

- **Endpoint and credential**: the address in `$PASEO_HOME/paseo.pid` (`listen`), WebSocket path
  `/ws`; the token in `$PASEO_HOME/local-credential` goes in hello as
  `auth: {kind: "localCredential", token}` (`packages/server/src/server/local-credential.ts`,
  `session-admission-auth.ts`). Live.
- **Hello**: `{type: "hello", clientId, clientType, protocolVersion: 1, clientInfo, capabilities}`
  (`WSHelloMessageSchema`, `messages.ts`). Paddock sends `clientType: "browser"` and
  `clientInfo {name: "Paddock", platform: "linux", appKind: "desktop"}`, and no `appVersion`: the
  daemon reads `appVersion` as a Paseo app release and gates on it (`packages/server/src/server/session.ts`).
  Without the `all_providers` capability, a client with no `appVersion` or one below 0.1.45 sees
  only Claude, Codex and OpenCode agents (`isProviderVisibleToClient`); a client with an
  `appVersion` below 0.1.105 gets the legacy workspace restore (`clientUsesLegacyWorkspaceRestore`). Paseo's SDK leaves `appVersion` out
  likewise unless configured; the CLI sends its own Paseo version. The daemon answers with a `status` message whose payload
  is `server_info` (version, `protocolVersion`, `features`). It closes the socket (4002) on any
  session message sent before that answer. Every later frame is `{type: "session", message}`.
  Negotiated protocol version: **1**, the only one (`WS_PROTOCOL_VERSION`,
  `packages/server/src/server/websocket-server.ts`). Live.
- **Capabilities** gate newer shapes per socket (`packages/protocol/src/client-capabilities.ts`).
  Paddock advertises the ones it implements: `owned_subscriptions`, `selective_agent_timeline`,
  `explicit_event_subscriptions`, `terminal_chunked_replay`, `hello_rejection`,
  `evolvable_hello_rejection`, `agent_active_turn_behaviors`, `provider_subagents`,
  `projected_subagent_timeline`, `timeline_notifications`, and `all_providers` (list agents of
  every provider).
- **Reconnecting**: every connection Paddock holds (the directory, each chat pane, each terminal
  pane) is opened again every 3 s while it is down, which also covers a daemon still starting
  (`paseo.pid` with `listen: null`). A chat loads its history afresh; a terminal attaches again and
  is replayed. Live: a second daemon (`--home`, own port) stopped and started under an open chat
  and terminal.
- **Tolerant reading**: wire objects ignore unknown keys and an unknown variant inside a list
  costs one element (`docs/protocol-compatibility.md`). `paseo.rs` does the same with serde:
  only the fields it reads, `#[serde(other)]` for unknown item, detail and event types.

## Opening a chat

1. `agent.timeline.set_subscription.request {agentIds: [id]}`: with `selective_agent_timeline`,
   live `agent_stream` events reach only a socket that asked for the agent.
2. `fetch_agent_timeline_request {direction: "tail", projection: "projected", wholeTurns: true}`:
   the latest whole turns, merged per message and per tool call, with the agent's snapshot
   (`status`, `pendingPermissions`, `lastUsage`) and `endCursor.seq`.
3. Live `agent_stream {seq, epoch, event}` follows. Rows with `seq` up to the page's end are
   already in the page; Paddock holds events that arrive before the page and applies the newer
   ones after it. Older history pages backward with `direction: "before"`; a gap or epoch
   change is recovered with `direction: "after"` (Paseo's `docs/timeline-sync.md`). Paddock
   loads one page and does neither.

Live, for all three.

## Chat items

| Paddock item | Paseo source | Live | Notes |
|---|---|---|---|
| Streaming text | `timeline` event with `assistant_message {text, messageId}` (`AgentTimelineItem`, `agent-types.ts`) | yes | Each live row is a delta; consecutive rows of one `messageId` append, and a new `messageId` starts a new block. History pages hold the merged message. |
| Thinking | `reasoning {text}` | yes | Arrives as a few large pieces, not token deltas. |
| Tool calls with input and result | `tool_call {callId, name, status, detail, error}` | yes | The same `callId` is re-sent as input, output and status change (`running` → `completed`/`failed`/`canceled`), so input streams as whole snapshots, not JSON deltas. `detail` is Paseo's provider-neutral `ToolCallDetail` (`shell`, `read`, `edit`, `write`, `search`, `fetch`, `sub_agent`, `plain_text`, `plan`, `unknown`), not Claude Code's tool input; `paseo_tool` in `chat.rs` maps it back. Tools Paseo does not model (e.g. `AskUserQuestion`, a finished `Agent`) arrive as `unknown {input, output}` with the raw input. A denied call is `failed` with the rejection in `error`. A `search` detail holds Grep's output in `content`, but the file list of Glob or Grep's `files_with_matches` in `filePaths`/`numFiles` and WebSearch's hits in `webResults {title, url}`; its `toolName` tells `web_search` from the rest. |
| Edit diffs | `edit {filePath, oldString, newString, unifiedDiff?}`, `write {filePath, content}` | yes (Edit, Write) | MultiEdit not exercised. |
| Images in user messages | `user_message.images: UploadedImage[] {path, mimeType}` | partly | Images sent inline (`send_agent_message_request.images`, base64) reach Claude but are not stored: the row has no `images` (`resolveAgentPrompt` in `packages/server/src/server/agent/prompt-attachments.ts` records only uploaded-file attachments). Keeping them in history needs the file upload path first. `path` is on the daemon's host. |
| Images in tool results | `assistant_message` whose text is `![Image](file:///…/.paseo/paseo-attachments/<hash>.png)`; the tool's `read.content` is `[image]` | yes | A markdown image with a local `file://` URL; Paddock's markdown view does not load it yet. |
| Subagent messages | Parent: `tool_call` with `detail.type == "sub_agent"` (history) or `unknown` (live, once finished). Child rows: `agent.provider_subagents.timeline.get.request {parentAgentId, subagentId: <the Agent call's callId>}` → `rows` (`messages.ts`); `agent.provider_subagents.list.request` lists them | yes | Paddock fetches a subagent's rows when its Agent call finishes. Live child rows come as `agent.provider_subagents.update` events, a category subscribed with `session.events.set_subscription.request`; not implemented. |
| Permission request | `permission_requested {request}` event and the agent's `pendingPermissions` (`AgentPermissionRequest`: `id`, `name`, `kind`, `input`, `detail`, `suggestions`) | yes | `suggestions` are Claude Code's permission suggestions passed through unchanged (`handlePermissionRequest`, `claude/agent.ts`); seen `setMode`, `addRules`, `addDirectories` with their `destination`. Requests are not timeline rows: once answered they leave no trace in history except the tool call, so a reopened chat shows no answered cards. |
| Permission answer | `agent_permission_response {agentId, requestId, response}`; `response` is Claude Code's shape `{behavior: "allow", updatedInput?, updatedPermissions?}` or `{behavior: "deny", message?, interrupt?}` (`AgentPermissionResponse`). Resolution: `permission_resolved {requestId, resolution}` | yes | `updatedPermissions` reach Claude Code after a type filter (`normalizePermissionUpdates`, `claude/agent.ts`). After "Yes, and switch to accept edits" the agent's `currentModeId` stayed `default`, and an Edit in a later turn asked again; cause not traced. Deny with a message ("No, and tell Claude what to do differently") works. |
| AskUserQuestion | `permission_requested` with `kind: "question"`, `name: "AskUserQuestion"`, `input.questions` (Paseo adds `allowOther: true`) | yes | Answer: `allow` with `updatedInput.answers` keyed by question text or header, **each value a string** (`resolveClaudeAskUserQuestionAnswers`, `claude/agent.ts`). An array (Paddock's multi-select shape) is refused with `rpc_error` "requires updatedInput.answers … with a non-empty string value" and the question stays pending; Paddock joins picks with ", " (`AgentFeed::respond`). The finished tool call shows the answers as `plain_text`. |
| Interrupt | `cancel_agent_request {agentId}` → `turn_canceled {reason: "Interrupted"}` | yes | Pending permissions are denied with `permission_resolved {behavior: "deny", message: "Permission request canceled"}` before `turn_canceled` (`rejectAllPendingPermissions` and the abort handler, `claude/agent.ts`); closing the agent denies them with "Claude session closed". Nothing else marks such a deny, so Paddock tells it from the owner's No by these two messages and shows the request as withdrawn. `turn_canceled` is an event, not a row, so the interruption is not in history. |
| Sending a message | `send_agent_message_request {agentId, text, messageId, activeTurnBehavior, images?, attachments?}` → `send_agent_message_response {accepted, error}`; the prompt comes back as a `user_message` row with `clientMessageId == messageId` | yes | See *Mid-turn* below. Paddock keeps a message until it is accepted: refused (`accepted: false`, or `rpc_error` for its `requestId`) or lost with the connection, it goes back into the composer with a notice. |
| Context usage | `AgentUsage.contextWindowUsedTokens` / `contextWindowMaxTokens` on `turn_completed.usage`, `usage_updated` and the snapshot's `lastUsage` | yes | Also cost and token totals (`sessionMetrics`). |
| Session status | Snapshot `status`: `initializing`, `idle`, `running`, `error`, `closed`; `pendingPermissions`; `requiresAttention` + `attentionReason` (`finished`, `error`, `permission`); events `turn_started`, `turn_completed`, `turn_failed`, `turn_canceled`, `attention_required` | yes (running, waiting on a permission or question, done) | Waiting is `running` with a non-empty `pendingPermissions`. The sidebar reads the snapshot; a chat follows the turn events. |
| Errors and notices | `error {message}`, `notification {level, message}` rows; `turn_failed {error}` | no | Mapped to Paddock's notice and info rows. |

## Mid-turn sends

`activeTurnBehavior` (`AgentActiveTurnBehaviorSchema`, `messages.ts`):

- **steer**: the message joins the running turn (Claude reads it at its next step). Live. While a
  permission is pending, the daemon denies it with its own text, "The user answered with a
  message instead of approving. Their message follows." (`STEER_SUPERSEDED_PERMISSION_MESSAGE`,
  `claude/agent.ts`), and the turn continues with the message. Live. Claude Code's own wording
  for this case differs; Paddock answers a pending request itself before sending, so it does not
  hit this path.
- **queue**: waits for the turn to end; the response says `deliveryStatus: "queued"`. The queue
  is a sync collection, `agent.queue.sync.request {args: {agentId}}` (`QueuedAgentMessagePayloadSchema`,
  `messages.ts`). Live. After an interrupt the queue is **held** (`held: true`) and its message
  is not sent; it went out after the next turn finished.
- **interrupt**: cancels the turn (`turn_canceled`) and starts a new one with the message. Live.
- **Default**: interrupt for a person, queue for an agent (comment on
  `SendAgentMessageRequestSchema`). Typing into Claude Code mid-turn steers, so Paddock sends
  `steer`.

## Terminals

| What | Paseo source | Live |
|---|---|---|
| List and create | `list_terminals_request {workspaceId}`, `create_terminal_request {cwd, workspaceId, size?}` → `terminal.id` (`messages.ts`). `workspaceId` is optional in the schema, but without it the daemon looks for the workspace holding `cwd` and refuses with "workspaceId is required" when there is none (`handleCreateTerminalRequest`, `terminal-session-controller.ts`): every terminal belongs to a workspace, so there is no shell outside one | yes |
| Attach and replay | `subscribe_terminal_request {terminalId, restore: {mode: "full-snapshot", size}}` → `slot`. Binary frames `[opcode, slot, payload]` (`packages/protocol/src/binary-frames/terminal-wire.ts`): with `terminal_chunked_replay`, `ReplayBegin` (0x06, JSON `{rows, cols, retainedHistoryLines}`), `ReplayData` (0x07, ANSI), `ReplayEnd` (0x08); without it, one `Restore` (0x05) (`packages/server/src/terminal/terminal-restore.ts`). Then `Output` (0x01). The replay is drawn for the PTY's size, which can differ from the pane's: Paddock resets its screen and sizes it to `ReplayBegin`'s rows and cols, then on `ReplayEnd` goes back to the pane's size and claims it, as Paseo's app does | yes: a pane closed and reopened, or reattached after the daemon restarted, shows the earlier screen and scrollback |
| Input | binary `Input` (0x02), UTF-8 (`handleBinaryFrame`, `packages/server/src/terminal/terminal-session-controller.ts`) | yes |
| Resize | binary `Resize` (0x03) with `{rows, cols, intent: "claim"}`; the PTY follows the last viewer that claims a size. The daemon sends no size to clients and does not say who holds the claim, so a pane whose size another client took over draws the program's output at the wrong width until it claims again (on resize or reattach) | yes |
| End | `terminal_stream_exit {terminalId}` when the program exited; with an `error` when the daemon dropped the stream (e.g. its live tail overflowed during replay), which Paddock answers by attaching again | no |
| End a terminal | `kill_terminal_request {terminalId}` → `kill_terminal_response {success}`; Paddock shows `success: false` as an error | yes |

## Directory, tasks and bots

| What | Paseo source | Live |
|---|---|---|
| Workspaces, kept current | `fetch_workspaces_request {subscribe: {}}` → the list, then `workspace_update` upserts and removes (`messages.ts`) | yes |
| Agents, kept current | `fetch_agents_request {subscribe: {}, includeBackground: true}` → the list, then `agent_update` upserts and removes. Without `includeBackground` the Bots plugin's agents are missing: they live in background workspaces | yes |
| A workspace's terminals, kept current | `subscribe_terminals_request {workspaceId}` → `terminals_changed` with the full list, again on every change | yes |
| A task folder as a workspace | `workspace.create.request {title, source: {kind: "directory", path}}` → `workspace.create.response {workspace}`. A folder that is not a git repo is accepted, as `projectKind: "non_git"`, `workspaceKind: "directory"` | yes |
| An agent in it | `agent.create.request {workspaceId, config: {provider: "claude", cwd}, initialPrompt}` → `agent.create.response {agent}`; with no `modeId` or `model` the provider's defaults apply | yes |
| Which agents are bots | The Bots plugin creates each bot's chat agent with `metadata: {"personal-assistants.bot-id": <bot id>}` and the bot's name as title (`index.server.ts` in the plugin); the agent snapshot carries `metadata` | yes |
| Bots that were never opened | Only through the plugin's own RPC (`plugin.rpc.invoke.request`, the plugin's `list` and `open` operations), which is the plugin's private API; Paddock does not use it, so such a bot is not listed until it has an agent | no |
| Starting the daemon | `paseo daemon start` (waits until the daemon is ready) | no: the daemon was running throughout |

## Gaps that matter for the swap

- Answered permission and question cards are not in history (only the tool call is).
- An interruption is not in history.
- Inline user images are not kept; uploaded attachments are.
- Tool-result images are `file://` markdown links on the daemon's host.
- Live subagent steps need the `agent.provider_subagents.update` event subscription.
- AskUserQuestion multi-select answers must be joined strings.
- Approving a plan (`kind: "plan"`) with a plain allow switches the agent to `acceptEdits`
  (`claude/agent.ts`, the `respondToPermission` plan branch); only `selectedActionId:
  "implement_resume"` returns to a prior `bypassPermissions` or `auto` mode. Claude Code's "Yes,
  and manually approve edits" has no equivalent.
- Not implemented: daemons that listen on a Unix socket (`listen` a path, not `host:port`), and
  the pump thread's 5 ms read timeout, which polls instead of waking on a queued send.
- A `setMode` permission suggestion did not show in the agent's mode, and did not stop an Edit
  in a later turn from asking.
