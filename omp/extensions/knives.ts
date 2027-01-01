import type {
  ExtensionAPI,
  ExtensionContext,
} from "@oh-my-pi/pi-coding-agent/extensibility/extensions/types";
import type { SessionEntry } from "@oh-my-pi/pi-coding-agent/session/session-entries";

import {
  bundledSkillDirectory,
  createKnivesHooks,
  type KnivesHooks,
  type ModelContext,
  readOptions,
  relevantTools,
} from "../../plugin/lib/internals.ts";

// The envelopes the binary wraps each guidance block and each claims notice in; the nonce is
// unique per tool call, and the guidance and notice one call adds share it.
const blockEnvelope =
  /<knives-(guidance|notice)-([0-9a-f]+) repo="[^"]*"[^>]*>[\s\S]*?<\/knives-\1-\2>/g;

/**
 * What the tool hook needs to know about the model's context at this call: the turn that made it
 * (the id of the assistant message holding the call) and the nonces of the knives guidance blocks
 * and claims notices still in the tool results the model sees. omp's shake, pruning and compaction
 * rewrite those results with no event the binary could key on, so this is what tells it a block
 * was lost: lost guidance is injected again, and a lost notice makes the next notice of its fork
 * the whole roster again.
 *
 * `guidance` lists every block's nonce, as the binaries of 6.1.5 and 6.1.6 read it. `notices` lists
 * the claims notices' again, and its presence tells a later binary that this report covers
 * notices: the extension of 5.1.0 to 6.1.4 reported guidance blocks alone, so a binary never takes
 * a notice missing from a report without `notices` as lost.
 *
 * Only entries after the latest compaction or `/clear` boundary count. A compaction's kept tail
 * may hold a block too; counting it as lost costs one more copy, where counting a lost block as
 * held would leave the session without that guidance or that roster.
 *
 * The search for the turn stops at that boundary too. omp 19.9 keeps messages before the newest
 * compaction's cut, and never one after that compaction, out of memory, and reads a message's
 * stored record back when its content is read. It may also store a reply only after that reply's
 * calls have reported: a search of the whole branch for such a call read back every turn before
 * the cut at each of its results. A call made before the boundary (a tool that ran past its
 * deadline) reports its call id as its turn, as a call whose reply is not stored yet always has.
 * The model sees no more of it: omp discards what a tool reports after its deadline, and the blocks
 * its turn delivered before the boundary, which the old report kept for this one result, count as
 * lost at the next result of a later turn anyway.
 */
function modelContext(branch: readonly SessionEntry[], toolCallId: string): ModelContext {
  let start = 0;
  for (let index = branch.length - 1; index >= 0; index--) {
    const type = branch[index]?.type;
    if (type === "compaction" || type === "reset_boundary") {
      start = index + 1;
      break;
    }
  }
  let turn = toolCallId;
  for (let index = branch.length - 1; index >= start; index--) {
    const entry = branch[index];
    if (
      entry?.type === "message" &&
      entry.message.role === "assistant" &&
      entry.message.content.some((part) => part.type === "toolCall" && part.id === toolCallId)
    ) {
      turn = entry.id;
      break;
    }
  }
  const guidance = new Set<string>();
  const notices = new Set<string>();
  for (const entry of branch.slice(start)) {
    if (entry.type !== "message" || entry.message.role !== "toolResult") continue;
    for (const part of entry.message.content) {
      if (part.type !== "text") continue;
      for (const [, kind, nonce] of part.text.matchAll(blockEnvelope)) {
        if (nonce === undefined) continue;
        guidance.add(nonce);
        if (kind === "notice") notices.add(nonce);
      }
    }
  }
  return { turn, guidance: [...guidance], notices: [...notices] };
}

/** omp 19.9's reader of the branch with its branch-local edits applied. */
type ModelBranchReader = { getModelBranch(): SessionEntry[] };

/**
 * The branch with its branch-local edits applied. omp 19.9 applies a shake, and the pass that prunes
 * stale tool results where each run ends, to that view of the branch alone: `getBranch()`
 * keeps each result they elided as it was stored, so a block the model has lost would count as held
 * and never be given again. The view still lists the entries before the newest compaction and
 * `/clear`, so `modelContext` counts only those after its `start`, as on the stored branch. omp
 * builds the next request from these same entries: nothing here writes into them. omp 18.18.6
 * rewrites the stored entries in place instead, and has no such reader.
 */
function modelBranch(sessionManager: ExtensionContext["sessionManager"]): readonly SessionEntry[] {
  // A test of the property, not a type guard: once omp's type declares the reader, a guard would
  // leave `never` for an omp without it.
  const reader = sessionManager as typeof sessionManager & Partial<ModelBranchReader>;
  return typeof reader.getModelBranch === "function" ? reader.getModelBranch() : reader.getBranch();
}

export default function knivesExtension(pi: ExtensionAPI): void {
  const options = readOptions(undefined);
  // The hooks for the session and directory omp is in now. omp keeps this one extension instance
  // when /new, /resume, /fork or /branch moves it to another session file, and a switch whose
  // later step fails rolls back to the old session without another event, so each hook reads the
  // session from its own context instead of from the last session event.
  let bound:
    | { readonly sessionId: string; readonly cwd: string; readonly hooks: KnivesHooks }
    | undefined;
  const hooksFor = (
    ctx: ExtensionContext
  ): { readonly sessionId: string; readonly hooks: KnivesHooks } => {
    const sessionId = ctx.sessionManager.getSessionId();
    if (bound?.sessionId !== sessionId || bound.cwd !== ctx.cwd)
      bound = { sessionId, cwd: ctx.cwd, hooks: createKnivesHooks(ctx.cwd, options) };
    return bound;
  };
  // The session each relevant tool call started in. A result that settles after a switch (a tool
  // that ran past its deadline) reaches the new session, whose model never sees it.
  const callSessions = new Map<string, string>();

  pi.on("resources_discover", async () => {
    if (!options.skills) return {};
    const directory = await bundledSkillDirectory();
    return directory === null ? {} : { skillPaths: [directory] };
  });

  // Handling these with no session reducer registered makes omp read the whole history before
  // each of them, so the tool hook's read of the branch never meets a partially read session.
  const bindSession = async (_event: unknown, ctx: ExtensionContext): Promise<void> => {
    hooksFor(ctx);
  };
  pi.on("session_start", bindSession);
  pi.on("session_switch", bindSession);
  pi.on("session_branch", bindSession);

  pi.on("tool_call", async (event, ctx: ExtensionContext) => {
    if (!relevantTools.has(event.toolName)) return;
    callSessions.set(event.toolCallId, ctx.sessionManager.getSessionId());
    // An abandoned call leaves its entry behind, so the oldest go once the map is larger than any
    // turn's calls.
    for (const id of callSessions.keys()) {
      if (callSessions.size <= 256) break;
      callSessions.delete(id);
    }
  });

  pi.on("tool_result", async (event, ctx: ExtensionContext) => {
    if (!relevantTools.has(event.toolName)) return;
    const origin = callSessions.get(event.toolCallId);
    callSessions.delete(event.toolCallId);
    const { sessionId, hooks } = hooksFor(ctx);
    if (origin !== undefined && origin !== sessionId) return;

    const output = { title: "", output: "", metadata: {} };
    await hooks["tool.execute.after"](
      {
        tool: event.toolName,
        sessionID: sessionId,
        // OMP assigns this opaque id to the actual tool call, so preserve it for the hook boundary.
        callID: event.toolCallId,
        args: event.input,
        // What the session already holds — its AGENTS.md, CLAUDE.md, this plugin's own
        // chat guidance — so the binary injects none of it into a tool result again.
        system: ctx.getSystemPrompt(),
        // Which of the blocks it injected the model still sees, so it injects a lost one again.
        context: modelContext(modelBranch(ctx.sessionManager), event.toolCallId),
      },
      output
    );

    if (output.output.length === 0) return;
    return { content: [...event.content, { type: "text", text: output.output }] };
  });

  pi.on("before_agent_start", async (event, ctx: ExtensionContext) => {
    const { sessionId, hooks } = hooksFor(ctx);

    // The turn's freshly built base, not `ctx.getSystemPrompt()`: that still holds the previous
    // turn's prompt with this block in it, and returning nothing publishes the base without it.
    const baseSystem = event.systemPrompt;
    const system = [...baseSystem];
    await hooks["experimental.chat.system.transform"]({ sessionID: sessionId }, { system });
    if (system.length === baseSystem.length) return;
    return { systemPrompt: system };
  });

  pi.on("session.compacting", async (_event, ctx: ExtensionContext) => {
    const { sessionId, hooks } = hooksFor(ctx);
    await hooks["experimental.session.compacting"]({ sessionID: sessionId }, { context: [] });
  });
}
