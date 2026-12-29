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
 */
function modelContext(branch: readonly SessionEntry[], toolCallId: string): ModelContext {
  let turn = toolCallId;
  for (let index = branch.length - 1; index >= 0; index--) {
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
  let start = 0;
  for (let index = branch.length - 1; index >= 0; index--) {
    const type = branch[index]?.type;
    if (type === "compaction" || type === "reset_boundary") {
      start = index + 1;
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

/**
 * omp's session reducer that keeps nothing. Before `session_start` and `resources_discover`, omp
 * reads every entry of a session it resumed from its newest compaction for each extension that
 * handles one and registers no reducer: on a 592 MB session that made a restart take 29-33 s to its
 * first prompt instead of 4-6 s. These handlers read no entry, and the tool hook reads the branch
 * omp holds (`readModelContext`), so the reducer needs no state.
 */
const readsNoHistory = {
  id: "knives.reads-no-history",
  version: 1,
  scope: "path",
  retains: "nothing",
  init: (): Record<string, never> => ({}),
  step: (): void => {},
  read: (): undefined => undefined,
  validate: (state: unknown): state is Record<string, never> =>
    typeof state === "object" &&
    state !== null &&
    !Array.isArray(state) &&
    Object.keys(state).length === 0,
};

/**
 * Registers `readsNoHistory` where omp has session reducers. The pinned omp types and an omp older
 * than session reducers have no `registerSessionReducer`, so it is called by name. omp refuses an
 * id that a copy of this extension loaded from another path registered: the refusal is logged, and
 * resumes then read every entry, as before.
 */
function declareReadsNoHistory(pi: ExtensionAPI): void {
  const register = Reflect.get(pi, "registerSessionReducer");
  if (typeof register !== "function") return;
  try {
    Reflect.apply(register, pi, [readsNoHistory]);
  } catch (error) {
    const logger: unknown = Reflect.get(pi, "logger");
    const warn: unknown = logger === undefined ? undefined : Reflect.get(Object(logger), "warn");
    if (typeof warn === "function") {
      Reflect.apply(warn, logger, [
        "knives: omp refused its session reducer, so a resumed session reads every entry first",
        {
          id: readsNoHistory.id,
          error: error instanceof Error ? error.message : String(error),
        },
      ]);
    }
  }
}

/**
 * The model's context at the call `toolCallId`, from the branch as far back as omp holds it
 * (`getLoadedBranch()`, which never meets omp's fence): the whole branch once the history is
 * loaded; of a session resumed from its newest compaction, the leaf back to the first entry that
 * open read. That part holds every entry this process appended, also those a later compaction left
 * before its own cut. Where it holds a compaction or `/clear`, it holds the newest one on the
 * branch, so the blocks read from it are those of the whole branch. Where it holds none, as after
 * a branch change to an entry before the compaction the session opened from, the whole branch is
 * read, loaded first. Where the walk finds no assistant message holding the call, the turn is the
 * call's id, as on the whole branch: omp appends an assistant message once its request capture
 * settles, so a fast tool's result can come first. An omp without `getLoadedBranch()` reads the
 * whole branch, loaded first where its fence asks for it.
 */
function readModelContext(
  manager: ExtensionContext["sessionManager"],
  toolCallId: string
): ModelContext | Promise<ModelContext> {
  const loadedBranch: unknown = Reflect.get(manager, "getLoadedBranch");
  if (typeof loadedBranch === "function") {
    const held: readonly SessionEntry[] = Reflect.apply(loadedBranch, manager, []);
    const isHistoryLoaded: unknown = Reflect.get(manager, "isHistoryLoaded");
    const whole =
      typeof isHistoryLoaded === "function" && Reflect.apply(isHistoryLoaded, manager, []);
    if (whole === true || held.some((e) => e.type === "compaction" || e.type === "reset_boundary"))
      return modelContext(held, toolCallId);
  }
  try {
    return modelContext(manager.getBranch(), toolCallId);
  } catch (error) {
    const load: unknown = Reflect.get(manager, "loadHistory");
    const fence = error instanceof Error && error.name === "SessionHistoryNotLoadedError";
    if (!fence || typeof load !== "function") throw error;
    const loaded: Promise<void> = Reflect.apply(load, manager, [
      "knives: which of its blocks the model still sees",
    ]);
    return loaded.then(() => modelContext(manager.getBranch(), toolCallId));
  }
}

export default function knivesExtension(pi: ExtensionAPI): void {
  const options = readOptions(undefined);
  let sessionId: string | undefined;
  let hooks: KnivesHooks | undefined;
  declareReadsNoHistory(pi);

  pi.on("resources_discover", async () => {
    if (!options.skills) return {};
    const directory = await bundledSkillDirectory();
    return directory === null ? {} : { skillPaths: [directory] };
  });

  pi.on("session_start", async (_event, ctx: ExtensionContext) => {
    sessionId = ctx.sessionManager.getSessionId();
    hooks = createKnivesHooks(ctx.cwd, options);
  });

  pi.on("tool_result", async (event, ctx: ExtensionContext) => {
    if (!relevantTools.has(event.toolName) || sessionId === undefined || hooks === undefined)
      return;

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
        context: await readModelContext(ctx.sessionManager, event.toolCallId),
      },
      output
    );

    if (output.output.length === 0) return;
    return { content: [...event.content, { type: "text", text: output.output }] };
  });

  pi.on("before_agent_start", async (event) => {
    if (sessionId === undefined || hooks === undefined) return;

    // The turn's freshly built base, not `ctx.getSystemPrompt()`: that still holds the previous
    // turn's prompt with this block in it, and returning nothing publishes the base without it.
    const baseSystem = event.systemPrompt;
    const system = [...baseSystem];
    await hooks["experimental.chat.system.transform"]({ sessionID: sessionId }, { system });
    if (system.length === baseSystem.length) return;
    return { systemPrompt: system };
  });

  pi.on("session.compacting", async () => {
    if (sessionId === undefined || hooks === undefined) return;
    await hooks["experimental.session.compacting"]({ sessionID: sessionId }, { context: [] });
  });
}
