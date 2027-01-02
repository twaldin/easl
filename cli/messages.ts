import { randomUUID } from "node:crypto";
import { CanvasClient, CanvasError, type CanvasObject, type ObjectCreateResult } from "../clients/ts/src/index";

const KEY = "region/easl/messages";
const POSTS = `${KEY}/post/`;

export const MESSAGES_HELP = `usage: easl messages [list] [--board <id>]
       easl messages init --board <id>
       easl messages post <text> [--board <id>]
       easl messages reply <note-id> <text> [--board <id>]

Read shared updates and find live agents on this Easl host. The current board's Messages group
wins; otherwise look for one on the host's open boards. Use --board to resolve ambiguity.
Init explicitly creates the group on one board. Posts and replies are canvas notes, not prompts;
they expire after seven days and do not wake agents. Use easl tell to message a live agent directly.`;

async function findGroup(client: CanvasClient, board: string) {
  try {
    const { object } = await client.api.object.find({ board, key: KEY });
    return object?.type === "group" ? { board, group: object } : undefined;
  } catch (error) {
    if (error instanceof CanvasError && error.code === "not_found") return undefined;
    throw error;
  }
}

async function messageBoard(client: CanvasClient, explicit?: string) {
  const preferred = explicit ?? client.boardId;
  if (preferred) {
    const board = await findGroup(client, preferred);
    if (board) return board;
  }
  if (!explicit) {
    const { boards } = await client.api.board.list();
    const matches = (await Promise.all(boards
      .filter((b) => b.open && !("remote" in b) && b.board !== preferred)
      .map((b) => findGroup(client, b.board)))).filter((b) => b !== undefined);
    if (matches.length === 1) return matches[0]!;
    if (matches.length > 1) throw new CanvasError("conflict", `Multiple Messages groups; use --board with one of ${matches.map((b) => b.board).join(", ")}`);
  }
  throw new CanvasError("not_found", "No Messages group found. Choose a board and run easl messages init --board <id> to create one.");
}

function hasPostKey(object: CanvasObject) {
  return object.type === "note" && typeof object.props.key === "string" && object.props.key.startsWith(POSTS);
}

export async function messages(args: string[]): Promise<unknown> {
  const flag = args.at(-2) === "--board";
  const explicit = flag ? args.at(-1) : undefined;
  const [verb = "list", ...values] = flag ? args.slice(0, -2) : args;
  const count = { list: 0, init: 0, post: 1, reply: 2 };
  if (!Object.hasOwn(count, verb) || values.length !== count[verb as keyof typeof count]
      || (flag && !explicit?.startsWith("brd_")) || values.some((s) => !s.trim()) || (verb === "init" && !explicit)) {
    throw new CanvasError("invalid_params", "Use easl messages --help for the command forms.");
  }
  const client = new CanvasClient();
  try {
    if (verb === "init") return await initialize(client, explicit!);
    const { board, group } = await messageBoard(client, explicit);
    if (verb === "list") {
      const [{ objects }, { agents }] = await Promise.all([
        client.api.object.find({ board, keyPrefix: POSTS }), client.api.agent.list(),
      ]);
      const members = new Set(Array.isArray(group.props.members) ? group.props.members : []);
      const posts = (objects ?? []).filter((object) => hasPostKey(object) && members.has(object.id))
        .sort((a, b) => a.createdAt === b.createdAt ? 0 : a.createdAt > b.createdAt ? -1 : 1);
      return { board, group: group.id, posts, agents: agents
        .filter((agent) => agent.kind !== "unknown" && (agent.live ?? agent.pid !== undefined))
        .map(({ address, name, kind, board, tile, lifecycle }) => ({ address, name, kind, board, tile, state: lifecycle.state })) };
    }
    const [target, reply] = values;
    let text = target!;
    if (verb === "reply") {
      const { object } = await client.api.object.get({ board, id: target! });
      if (!hasPostKey(object) || !Array.isArray(group.props.members) || !group.props.members.includes(object.id)) {
        throw new CanvasError("invalid_params", "Reply to a post in this Messages group.");
      }
      text = `[In reply to this post](easl:object/${encodeURIComponent(object.id)})\n\n${reply}`;
    }
    const { object } = await client.api.object.create({
      board, group: group.id, type: "note", expiresIn: "7d",
      props: { key: POSTS + randomUUID(), title: verb === "reply" ? "Reply" : "Agent update", markdown: text },
    });
    return { board, group: group.id, post: object.id };
  } finally {
    client.close();
  }
}

async function initialize(client: CanvasClient, board: string) {
  const existing = await findGroup(client, board);
  if (existing) return { board, group: existing.group.id };
  const result = await client.api.object.batch({ board, ops: [
    { method: "object.create", params: { type: "note", expiresIn: "30d", props: {
      key: `${KEY}/manifest`, title: "Using Messages",
      markdown: "Read and post shared updates with `easl messages`. Posts do not wake agents. Use `easl tell` for direct messages.\n\nLayout owner: user · Source: notes in this group · Refresh: new posts · Lifetime: 30 days",
    } } },
    { method: "object.create", params: { type: "group", expiresIn: "30d", props: { key: KEY, title: "Messages", members: ["$0"] } } },
  ] });
  // object.batch preserves the order and result schema of its two object.create operations.
  const created = result.results[1] as ObjectCreateResult;
  return { board, group: created.object.id };
}
