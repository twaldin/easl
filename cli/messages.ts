import { randomUUID } from "node:crypto";
import {
  CanvasClient,
  CanvasError,
  type CanvasObject,
  type Frame,
  type ObjectCreateResult,
} from "../clients/ts/src/index";

const KEY = "region/easl/messages";
const POSTS = `${KEY}/post/`;
const POST_WIDTH = 280;
const DEFAULT_POST_HEIGHT = 200;
const GROUP_TITLE_HEIGHT = 32;
const GROUP_DEFAULT_PADDING = 24;
const SIBLING_GAP = 20;
const NEIGHBOR_GAPS = [24, 8, 0] as const;

export const MESSAGES_HELP = `usage: easl messages [list] [--board <id>]
       easl messages init --board <id>
       easl messages post <text> [--board <id>]
       easl messages reply <note-id> <text> [--board <id>]

Read shared updates and find live agents on this Easl host. The current board's Messages group
wins; otherwise look for one on the host's open boards. Use --board to resolve ambiguity.
Init explicitly creates the group on one board. Posts and replies are canvas notes, not prompts;
they expire after seven days and do not wake agents. Use easl tell to message a live agent directly.`;

export type MessagePlacementPlan = {
  frame?: Frame;
  moves: Array<{ id: string; frame: Frame }>;
};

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

function groupPadding(group: CanvasObject): number {
  const raw = group.props.padding;
  return typeof raw === "number" && Number.isFinite(raw) ? Math.max(0, raw) : GROUP_DEFAULT_PADDING;
}

function memberList(group: CanvasObject): string[] {
  return Array.isArray(group.props.members)
    ? group.props.members.filter((m): m is string => typeof m === "string")
    : [];
}

function isHidden(object: CanvasObject): boolean {
  return object.type === "question" && object.props.archived === true;
}

function isVisibleMember(object: CanvasObject): boolean {
  if (object.type === "arrow" || isHidden(object)) return false;
  if (object.type === "group" && (object.frame.w <= 0 || object.frame.h <= 0)) return false;
  return true;
}

function countsForOverlaps(object: CanvasObject): boolean {
  if (!isVisibleMember(object)) return false;
  if (object.type === "shape") {
    const kind = object.props.kind;
    if (kind === "ink") return false;
    const fill = object.props.fill;
    if ((kind === "rect" || kind === "ellipse") && (fill === undefined || fill === "none")) return false;
  }
  return true;
}

export function groupFrameAround(frames: Frame[], padding: number): Frame {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const f of frames) {
    if (f.x < minX) minX = f.x;
    if (f.y < minY) minY = f.y;
    if (f.x + f.w > maxX) maxX = f.x + f.w;
    if (f.y + f.h > maxY) maxY = f.y + f.h;
  }
  return {
    x: minX - padding,
    y: minY - padding - GROUP_TITLE_HEIGHT,
    w: maxX - minX + 2 * padding,
    h: maxY - minY + 2 * padding + GROUP_TITLE_HEIGHT,
  };
}

function intersects(a: Frame, b: Frame, gap = 0): boolean {
  return a.x < b.x + b.w + gap && a.x + a.w + gap > b.x && a.y < b.y + b.h + gap && a.y + a.h + gap > b.y;
}

function clearOf(rect: Frame, obstacles: Frame[], gap = 0): boolean {
  for (const o of obstacles) {
    if (intersects(rect, o, gap)) return false;
  }
  return true;
}

function inflate(frame: Frame, gap: number): Frame {
  return { x: frame.x - gap, y: frame.y - gap, w: frame.w + 2 * gap, h: frame.h + 2 * gap };
}

function collectExcludedIds(objects: CanvasObject[], group: CanvasObject): Set<string> {
  const byId = new Map(objects.map((o) => [o.id, o]));
  const excluded = new Set<string>([group.id]);

  // Transitive descendants of this group.
  const queue = [...memberList(group)];
  while (queue.length > 0) {
    const id = queue.pop()!;
    if (excluded.has(id)) continue;
    excluded.add(id);
    const obj = byId.get(id);
    if (obj?.type === "group") queue.push(...memberList(obj));
  }

  // Transitive ancestor groups containing this group.
  const parents = new Map<string, string[]>();
  for (const o of objects) {
    if (o.type !== "group") continue;
    for (const m of memberList(o)) {
      const list = parents.get(m);
      if (list) list.push(o.id);
      else parents.set(m, [o.id]);
    }
  }
  const up = [...(parents.get(group.id) ?? [])];
  while (up.length > 0) {
    const id = up.pop()!;
    if (excluded.has(id)) continue;
    excluded.add(id);
    for (const p of parents.get(id) ?? []) up.push(p);
  }
  return excluded;
}

function balancedScore(frame: Frame): number {
  return Math.max(frame.w / 2, frame.h);
}

function compareTuples(a: number[], b: number[]): number {
  for (let i = 0; i < a.length; i++) {
    if (a[i]! !== b[i]!) return a[i]! - b[i]!;
  }
  return 0;
}

function uniqueSorted(values: number[]): number[] {
  return [...new Set(values.filter(Number.isFinite).map((v) => Math.round(v)))].sort((a, b) => a - b);
}

function findIncrementalSlot(
  memberFrames: Frame[],
  obstacles: Frame[],
  padding: number,
  noteSize: { w: number; h: number },
): Frame | undefined {
  const curGroup = groupFrameAround(memberFrames, padding);
  if (!clearOf(curGroup, obstacles, 0)) return undefined;

  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const m of memberFrames) {
    if (m.x < minX) minX = m.x;
    if (m.y < minY) minY = m.y;
    if (m.x + m.w > maxX) maxX = m.x + m.w;
    if (m.y + m.h > maxY) maxY = m.y + m.h;
  }

  const xs = uniqueSorted([
    minX,
    maxX + SIBLING_GAP,
    ...memberFrames.flatMap((m) => [m.x, m.x + m.w + SIBLING_GAP]),
  ]);
  const ys = uniqueSorted([
    minY,
    maxY + SIBLING_GAP,
    ...memberFrames.flatMap((m) => [m.y, m.y + m.h + SIBLING_GAP]),
  ]);

  for (const gap of NEIGHBOR_GAPS) {
    let best: Frame | undefined;
    let bestScore: number[] | undefined;
    for (const x of xs) {
      for (const y of ys) {
        const cand: Frame = { x, y, w: noteSize.w, h: noteSize.h };
        if (!clearOf(cand, memberFrames, SIBLING_GAP)) continue;
        const nextGroup = groupFrameAround([...memberFrames, cand], padding);
        if (!clearOf(nextGroup, obstacles, gap)) continue;
        const grows =
          nextGroup.x < curGroup.x ||
          nextGroup.y < curGroup.y ||
          nextGroup.x + nextGroup.w > curGroup.x + curGroup.w ||
          nextGroup.y + nextGroup.h > curGroup.y + curGroup.h
            ? 1
            : 0;
        const score = [grows, balancedScore(nextGroup), nextGroup.w * nextGroup.h, y, x];
        if (!bestScore || compareTuples(score, bestScore) < 0) {
          best = cand;
          bestScore = score;
        }
      }
    }
    if (best) return best;
  }
  return undefined;
}

type PackedItem = { id?: string; w: number; h: number };

function packInBox(
  leftStack: PackedItem[],
  regularPosts: PackedItem[],
  minX: number,
  minY: number,
  maxWidth: number,
  maxHeight: number,
  padding: number,
): { items: Array<{ id?: string; frame: Frame }>; groupFrame: Frame } | undefined {
  const leftPlaced: Array<{ id?: string; frame: Frame }> = [];
  let leftWidth = 0;
  let leftY = minY;
  for (const item of leftStack) {
    if (item.w > maxWidth) return undefined;
    const frame: Frame = { x: minX, y: leftY, w: item.w, h: item.h };
    leftPlaced.push({ id: item.id, frame });
    leftWidth = Math.max(leftWidth, item.w);
    leftY += item.h + SIBLING_GAP;
  }
  const leftBottom = leftPlaced.length > 0 ? leftY - SIBLING_GAP : minY;
  if (leftBottom - minY > maxHeight) return undefined;

  if (regularPosts.length === 0) {
    return {
      items: leftPlaced,
      groupFrame: groupFrameAround(leftPlaced.map((p) => p.frame), padding),
    };
  }

  const colW = Math.max(POST_WIDTH, ...regularPosts.map((p) => p.w));
  const step = colW + SIBLING_GAP;
  const rightStartX = leftPlaced.length > 0 ? minX + leftWidth + SIBLING_GAP : minX;
  const availRight = Number.isFinite(maxWidth) ? minX + maxWidth - rightStartX : Infinity;
  const maxColsRight = Number.isFinite(availRight)
    ? Math.max(0, Math.floor((availRight + SIBLING_GAP) / step))
    : regularPosts.length;
  const underCols: Array<{ x: number; y: number }> = [];
  if (leftPlaced.length > 0) {
    const underLimit = maxColsRight > 0 ? rightStartX - SIBLING_GAP : minX + maxWidth;
    for (let x = minX; x + colW <= underLimit; x += step) {
      underCols.push({ x, y: leftBottom + SIBLING_GAP });
    }
  }

  const tryColumns = (cols: Array<{ x: number; y: number }>) => {
    if (cols.length === 0) return undefined;
    const heights = cols.map((c) => c.y);
    const placed: Array<{ id?: string; frame: Frame }> = [...leftPlaced];
    for (const item of regularPosts) {
      let bestCol = 0;
      for (let i = 1; i < heights.length; i++) {
        if (heights[i]! < heights[bestCol]!) bestCol = i;
      }
      const x = cols[bestCol]!.x;
      const y = heights[bestCol]!;
      const frame: Frame = { x, y, w: item.w, h: item.h };
      if (y + item.h - minY > maxHeight) return undefined;
      placed.push({ id: item.id, frame });
      heights[bestCol] = y + item.h + SIBLING_GAP;
    }
    return {
      items: placed,
      groupFrame: groupFrameAround(placed.map((p) => p.frame), padding),
    };
  };

  let best: { items: Array<{ id?: string; frame: Frame }>; groupFrame: Frame } | undefined;
  let bestScore: number[] | undefined;

  for (let c = 1; c <= Math.min(maxColsRight, regularPosts.length); c++) {
    const cols = Array.from({ length: c }, (_, i) => ({ x: rightStartX + i * step, y: minY }));
    const res = tryColumns(cols);
    if (!res) continue;
    const score = [balancedScore(res.groupFrame), res.groupFrame.w * res.groupFrame.h];
    if (!bestScore || compareTuples(score, bestScore) < 0) {
      best = res;
      bestScore = score;
    }
  }
  if (best) return best;

  // If right-side columns alone exceed maxHeight, also use space underneath the left stack.
  if (underCols.length > 0) {
    const rightCols = Array.from({ length: maxColsRight }, (_, i) => ({ x: rightStartX + i * step, y: minY }));
    const res = tryColumns([...rightCols, ...underCols]);
    if (res) return res;
  }
  return undefined;
}

function clearOrigin(ideal: Frame, blocked: Frame[]): Frame {
  if (clearOf(ideal, blocked, 0)) return ideal;
  const xs = uniqueSorted([ideal.x, ...blocked.flatMap((o) => [o.x + o.w, o.x - ideal.w])]);
  const ys = uniqueSorted([ideal.y, ...blocked.flatMap((o) => [o.y + o.h, o.y - ideal.h])]);
  let best = ideal;
  let bestDist = Infinity;
  let found = false;
  for (const x of xs) {
    for (const y of ys) {
      const dist = Math.hypot(x - ideal.x, y - ideal.y);
      if (found && (dist > bestDist || (dist === bestDist && (y > best.y || (y === best.y && x >= best.x))))) {
        continue;
      }
      const cand: Frame = { x, y, w: ideal.w, h: ideal.h };
      if (!clearOf(cand, blocked, 0)) continue;
      best = cand;
      bestDist = dist;
      found = true;
    }
  }
  return best;
}

function findLocalPocketLayout(
  leftStack: PackedItem[],
  regularPosts: PackedItem[],
  anchor: { x: number; y: number },
  obstacles: Frame[],
  padding: number,
  gap: number,
): { items: Array<{ id?: string; frame: Frame }>; groupFrame: Frame } | undefined {
  const topInset = padding + GROUP_TITLE_HEIGHT;
  const inflated = obstacles.map((o) => inflate(o, gap));
  const near = inflated.filter(
    (o) =>
      o.x < anchor.x + 6000 &&
      o.x + o.w > anchor.x - 2000 &&
      o.y < anchor.y + 4000 &&
      o.y + o.h > anchor.y - 2000,
  );

  const candLefts = uniqueSorted([
    anchor.x,
    ...near.filter((o) => o.x + o.w <= anchor.x + 600).map((o) => o.x + o.w + padding),
  ]);
  const candTops = uniqueSorted([
    anchor.y,
    ...near.filter((o) => o.y + o.h <= anchor.y + 600).map((o) => o.y + o.h + topInset),
  ]);

  let best: { items: Array<{ id?: string; frame: Frame }>; groupFrame: Frame } | undefined;
  let bestScore: number[] | undefined;

  for (const minX of candLefts) {
    for (const minY of candTops) {
      const gx = minX - padding;
      const gy = minY - topInset;
      // Right bounds from obstacles that sit to the right of gx and reach below gy.
      const rightBounds = uniqueSorted([
        ...inflated
          .filter((o) => o.x > gx && o.y + o.h > gy)
          .map((o) => o.x - padding),
      ]);
      const candidateMaxXs = [...rightBounds, Infinity];
      for (const maxX of candidateMaxXs) {
        if (maxX <= minX) continue;
        const gMaxX = Number.isFinite(maxX) ? maxX + padding : Infinity;
        let blockedAtTop = false;
        let gMaxY = Infinity;
        for (const o of inflated) {
          if (o.x >= gMaxX || o.x + o.w <= gx) continue;
          if (o.y + o.h <= gy) continue;
          if (o.y <= gy) {
            blockedAtTop = true;
            break;
          }
          if (o.y < gMaxY) gMaxY = o.y;
        }
        if (blockedAtTop) continue;
        const maxWidth = Number.isFinite(maxX) ? maxX - minX : Infinity;
        const maxHeight = Number.isFinite(gMaxY) ? gMaxY - padding - minY : Infinity;
        if (maxHeight <= 0) continue;

        const packed = packInBox(leftStack, regularPosts, minX, minY, maxWidth, maxHeight, padding);
        if (!packed || !clearOf(packed.groupFrame, obstacles, gap)) continue;

        const shift = Math.hypot(minX - anchor.x, minY - anchor.y);
        const score = [shift, balancedScore(packed.groupFrame), packed.groupFrame.w * packed.groupFrame.h];
        if (!bestScore || compareTuples(score, bestScore) < 0) {
          best = packed;
          bestScore = score;
        }
      }
    }
  }
  return best;
}

export function planMessagePlacement(
  objects: CanvasObject[],
  group: CanvasObject,
  noteSize?: { w: number; h: number },
): MessagePlacementPlan | undefined {
  const byId = new Map(objects.map((o) => [o.id, o]));
  const directMembers = memberList(group)
    .map((id) => byId.get(id))
    .filter((o): o is CanvasObject => o !== undefined && isVisibleMember(o));
  if (directMembers.length === 0) return undefined;

  const padding = groupPadding(group);
  const excluded = collectExcludedIds(objects, group);
  const obstacles = objects.filter((o) => !excluded.has(o.id) && countsForOverlaps(o)).map((o) => o.frame);
  const memberFrames = directMembers.map((m) => m.frame);

  // Fast path: if the current group is clear and a new note fits cleanly without moving anything.
  if (noteSize) {
    const slot = findIncrementalSlot(memberFrames, obstacles, padding, noteSize);
    if (slot) return { frame: slot, moves: [] };
  } else if (clearOf(groupFrameAround(memberFrames, padding), obstacles, NEIGHBOR_GAPS[0])) {
    return { moves: [] };
  }

  // Partition members so pinned/wide notes anchor the left stack and regular posts pack cleanly.
  const pinned = directMembers
    .filter((m) => !hasPostKey(m))
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x || a.createdAt - b.createdAt || a.id.localeCompare(b.id));
  const posts = directMembers
    .filter((m) => hasPostKey(m))
    .sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id));
  const widePosts = posts.filter((p) => p.frame.w > POST_WIDTH + 40);
  const regularPosts: PackedItem[] = posts
    .filter((p) => p.frame.w <= POST_WIDTH + 40)
    .map((p) => ({ id: p.id, w: p.frame.w, h: p.frame.h }));
  if (noteSize) regularPosts.push({ w: noteSize.w, h: noteSize.h });

  const leftStack: PackedItem[] = [...pinned, ...widePosts].map((m) => ({
    id: m.id,
    w: m.frame.w,
    h: m.frame.h,
  }));

  const anchorSource = pinned[0] ?? posts[0] ?? directMembers[0]!;
  const anchor = { x: Math.round(anchorSource.frame.x), y: Math.round(anchorSource.frame.y) };

  let chosen: { items: Array<{ id?: string; frame: Frame }>; groupFrame: Frame } | undefined;
  for (const gap of NEIGHBOR_GAPS) {
    chosen = findLocalPocketLayout(leftStack, regularPosts, anchor, obstacles, padding, gap);
    if (chosen) break;
  }

  if (!chosen) {
    // Pocket is full: pack into a balanced rectangle and move to the nearest clear canvas space.
    const packed = packInBox(leftStack, regularPosts, 0, 0, Infinity, Infinity, padding);
    if (!packed) return undefined;
    const idealGroup: Frame = {
      x: anchor.x - padding,
      y: anchor.y - padding - GROUP_TITLE_HEIGHT,
      w: packed.groupFrame.w,
      h: packed.groupFrame.h,
    };
    let placedGroup = idealGroup;
    for (const gap of NEIGHBOR_GAPS) {
      const candidate = clearOrigin(idealGroup, obstacles.map((o) => inflate(o, gap)));
      if (clearOf(candidate, obstacles, gap)) {
        placedGroup = candidate;
        break;
      }
    }
    const dx = Math.round(placedGroup.x - packed.groupFrame.x);
    const dy = Math.round(placedGroup.y - packed.groupFrame.y);
    chosen = {
      items: packed.items.map((it) => ({
        id: it.id,
        frame: { x: it.frame.x + dx, y: it.frame.y + dy, w: it.frame.w, h: it.frame.h },
      })),
      groupFrame: { ...packed.groupFrame, x: packed.groupFrame.x + dx, y: packed.groupFrame.y + dy },
    };
  }

  const moves: Array<{ id: string; frame: Frame }> = [];
  let newFrame: Frame | undefined;
  for (const item of chosen.items) {
    if (!item.id) {
      newFrame = item.frame;
      continue;
    }
    const cur = byId.get(item.id)?.frame;
    if (!cur || cur.x !== item.frame.x || cur.y !== item.frame.y || cur.w !== item.frame.w || cur.h !== item.frame.h) {
      moves.push({ id: item.id, frame: item.frame });
    }
  }
  return { frame: newFrame, moves };
}

async function measureNote(client: CanvasClient, board: string, text: string): Promise<{ w: number; h: number }> {
  try {
    const { sizes } = await client.api.text.measure({
      board,
      items: [{ kind: "note", text, width: POST_WIDTH }],
    });
    const first = sizes?.[0];
    if (first && Number.isFinite(first.w) && Number.isFinite(first.h) && first.w > 0 && first.h > 0) {
      return { w: Math.ceil(first.w), h: Math.ceil(first.h) };
    }
  } catch {
    // Fall back to estimated size if text.measure is unavailable on an older host.
  }
  const lines = Math.max(2, Math.ceil(text.length / 34) + (text.match(/\n/g)?.length ?? 0));
  return { w: POST_WIDTH, h: Math.max(DEFAULT_POST_HEIGHT, Math.min(600, 64 + lines * 18)) };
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
      const members = new Set(memberList(group));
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
      if (!hasPostKey(object) || !memberList(group).includes(object.id)) {
        throw new CanvasError("invalid_params", "Reply to a post in this Messages group.");
      }
      text = `[In reply to this post](easl:object/${encodeURIComponent(object.id)})\n\n${reply}`;
    }

    const [{ objects }, noteSize] = await Promise.all([
      client.api.board.get({ board }),
      measureNote(client, board, text),
    ]);
    const liveGroup = objects.find((o) => o.id === group.id) ?? group;
    const plan = planMessagePlacement(objects, liveGroup, noteSize);
    const props = { key: POSTS + randomUUID(), title: verb === "reply" ? "Reply" : "Agent update", markdown: text };

    if (plan && plan.moves.length > 0 && plan.frame) {
      const ops = [
        ...plan.moves.map((move) => ({ method: "object.update", params: { id: move.id, frame: move.frame } })),
        { method: "object.create", params: { group: group.id, type: "note", expiresIn: "7d", frame: plan.frame, props } },
      ];
      const batch = await client.api.object.batch({ board, ops });
      const created = batch.results[batch.results.length - 1] as ObjectCreateResult;
      return { board, group: group.id, post: created.object.id };
    }

    const { object } = await client.api.object.create({
      board,
      group: group.id,
      type: "note",
      expiresIn: "7d",
      ...(plan?.frame ? { frame: plan.frame } : {}),
      props,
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
