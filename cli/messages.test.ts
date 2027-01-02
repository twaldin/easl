import { describe, expect, test } from "bun:test";
import type { CanvasObject, Frame } from "../clients/ts/src/index";
import { buildMoveBatchOps, groupFrameAround, planMessagePlacement } from "./messages";

function obj(
  id: string,
  type: CanvasObject["type"],
  frame: Frame,
  props: Record<string, unknown> = {},
  createdAt: number | string = 1,
): CanvasObject {
  return {
    id,
    type,
    frame,
    z: 1,
    rev: 1,
    createdAt,
    updatedAt: createdAt,
    createdBy: { kind: "user" },
    props,
  } as unknown as CanvasObject;
}

function overlaps(a: Frame, b: Frame, gap = 0): boolean {
  const ax = a.w < 0 ? a.x + a.w : a.x;
  const ay = a.h < 0 ? a.y + a.h : a.y;
  const aw = Math.abs(a.w);
  const ah = Math.abs(a.h);
  const bx = b.w < 0 ? b.x + b.w : b.x;
  const by = b.h < 0 ? b.y + b.h : b.y;
  const bw = Math.abs(b.w);
  const bh = Math.abs(b.h);
  return ax < bx + bw + gap && ax + aw + gap > bx && ay < by + bh + gap && ay + ah + gap > by;
}

function applyPlan(
  objects: CanvasObject[],
  groupId: string,
  noteSize: { w: number; h: number },
  nextId: string,
  createdAt: number,
): { objects: CanvasObject[]; groupFrame: Frame } {
  const group = objects.find((o) => o.id === groupId)!;
  const plan = planMessagePlacement(objects, group, noteSize);
  expect(plan).toBeDefined();
  expect(plan!.frame).toBeDefined();

  const movedById = new Map(plan!.moves.map((m) => [m.id, m.frame]));
  const updated = objects.map((o) => {
    const moved = movedById.get(o.id);
    return moved ? { ...o, frame: moved } : o;
  });
  const created = obj(
    nextId,
    "note",
    plan!.frame!,
    { key: `region/easl/messages/post/${nextId}`, title: "Agent update", markdown: "update" },
    createdAt,
  );
  updated.push(created);

  const members = [...((group.props.members as string[]) ?? []), nextId];
  const memberFrames = members
    .map((id) => updated.find((o) => o.id === id)!)
    .map((o) => o.frame);
  const padding = typeof group.props.padding === "number" ? group.props.padding : 24;
  const groupFrame = groupFrameAround(memberFrames, padding);
  const finalObjects = updated.map((o) =>
    o.id === groupId ? { ...o, frame: groupFrame, props: { ...o.props, members } } : o,
  );
  return { objects: finalObjects, groupFrame };
}

function liveBoardNeighbors(): CanvasObject[] {
  return [
    obj("obj_wifi", "group", { x: 11856, y: 5760, w: 1132, h: 592 }, { key: "region/home-wifi/performance", title: "Home Wi-Fi", members: [] }),
    obj("obj_yours", "group", { x: 11856, y: 6942, w: 4100, h: 1370 }, { key: "region/easl/board-1126/yours", title: "Yours: job, income, money", members: [] }),
    obj("obj_kpis", "group", { x: 11856, y: 8364, w: 3096, h: 600 }, { key: "region/first-principles/live-kpis", title: "Live project KPIs (auto-updating)", members: [] }),
    obj("obj_sky_fin", "group", { x: 17216, y: 3684, w: 5424, h: 3214 }, { key: "region/easl/board-1126/sky-finished", title: "SkyAgent, finished", members: [] }),
    obj("obj_other_fin", "group", { x: 17216, y: 6914, w: 5144, h: 2494 }, { key: "region/easl/board-1126/finished", title: "Everything else, finished", members: [] }),
    obj("obj_t3_browser", "browser", { x: 15664, y: 4430, w: 1200, h: 750 }, { key: "region/tstack/orchestrator-pilot/browser", title: "T3 Code" }),
    obj("obj_assistant", "terminal", { x: 12620, y: 3930, w: 1000, h: 1110 }, { title: "assistant" }),
  ];
}

describe("planMessagePlacement", () => {
  test("heals an overlapping Messages group on the live board geometry", () => {
    const neighbors = liveBoardNeighbors();
    const manifest = obj("obj_manifest", "note", { x: 13064, y: 5432, w: 740, h: 190 }, { key: "region/easl/messages/manifest", title: "Shared project updates" }, 1);
    const rules = obj("obj_rules", "note", { x: 13348, y: 5792, w: 480, h: 344 }, { key: "rules", title: "Project agent workflow" }, 2);
    const widePost = obj("obj_wide", "note", { x: 13064, y: 5638, w: 740, h: 134 }, { key: "region/easl/messages/post/sessions-jan1", title: "Easl" }, 3);
    const badPosts = [
      obj("obj_p1", "note", { x: 13852, y: 5376, w: 280, h: 182 }, { key: "region/easl/messages/post/p1" }, 4),
      obj("obj_p2", "note", { x: 16804, y: 5488, w: 280, h: 324 }, { key: "region/easl/messages/post/p2" }, 5),
      obj("obj_p3", "note", { x: 12992, y: 6468, w: 280, h: 358 }, { key: "region/easl/messages/post/p3" }, 6),
      obj("obj_p4", "note", { x: 15980, y: 7939, w: 280, h: 426 }, { key: "region/easl/messages/post/p4" }, 7),
    ];
    const members = [manifest, rules, widePost, ...badPosts];
    const group = obj(
      "obj_messages",
      "group",
      groupFrameAround(members.map((m) => m.frame), 24),
      { key: "region/easl/messages", title: "Messages", padding: 24, members: members.map((m) => m.id) },
    );

    const { objects, groupFrame } = applyPlan([...neighbors, ...members, group], "obj_messages", { w: 280, h: 280 }, "obj_p5", 8);

    for (const neighbor of neighbors) {
      expect(overlaps(groupFrame, neighbor.frame, 20)).toBe(false);
    }
    const finalMembers = (objects.find((o) => o.id === "obj_messages")!.props.members as string[])
      .map((id) => objects.find((o) => o.id === id)!);
    for (let i = 0; i < finalMembers.length; i++) {
      for (let j = i + 1; j < finalMembers.length; j++) {
        expect(overlaps(finalMembers[i]!.frame, finalMembers[j]!.frame, 0)).toBe(false);
      }
    }
  });

  test("stays clear of Home Wi-Fi, Yours, and Live project KPIs across 70 sequential posts", () => {
    const neighbors = liveBoardNeighbors();
    const manifest = obj("obj_manifest", "note", { x: 13064, y: 5264, w: 740, h: 190 }, { key: "region/easl/messages/manifest" }, 1);
    const rules = obj("obj_rules", "note", { x: 13064, y: 5474, w: 480, h: 344 }, { key: "rules" }, 2);
    const group = obj(
      "obj_messages",
      "group",
      groupFrameAround([manifest.frame, rules.frame], 24),
      { key: "region/easl/messages", title: "Messages", padding: 24, members: [manifest.id, rules.id] },
    );

    let state = [...neighbors, manifest, rules, group];
    for (let i = 1; i <= 70; i++) {
      const h = 220 + ((i * 53) % 180);
      const next = applyPlan(state, "obj_messages", { w: 280, h }, `obj_post_${i}`, 10 + i);
      state = next.objects;
      for (const neighbor of neighbors) {
        expect(overlaps(next.groupFrame, neighbor.frame, 0)).toBe(false);
      }
    }
  });

  test("packs new posts inside existing group bounds without leftward drift", () => {
    const manifest = obj("obj_manifest", "note", { x: 1000, y: 1000, w: 740, h: 190 }, { key: "region/easl/messages/manifest" }, 1);
    const post1 = obj("obj_p1", "note", { x: 1760, y: 1000, w: 280, h: 200 }, { key: "region/easl/messages/post/1" }, 2);
    const post2 = obj("obj_p2", "note", { x: 1760, y: 1220, w: 280, h: 200 }, { key: "region/easl/messages/post/2" }, 3);
    const group = obj(
      "obj_messages",
      "group",
      groupFrameAround([manifest.frame, post1.frame, post2.frame], 24),
      { key: "region/easl/messages", title: "Messages", padding: 24, members: [manifest.id, post1.id, post2.id] },
    );
    const leftWall = obj("obj_left", "group", { x: 500, y: 900, w: 452, h: 600 }, { title: "Left neighbor", members: [] });

    const plan = planMessagePlacement([leftWall, manifest, post1, post2, group], group, { w: 280, h: 180 });
    expect(plan).toBeDefined();
    expect(plan!.moves).toEqual([]);
    expect(plan!.frame!.x).toBeGreaterThanOrEqual(1000);
    expect(plan!.frame!.y).toBe(1210);
    const nextGroup = groupFrameAround([manifest.frame, post1.frame, post2.frame, plan!.frame!], 24);
    expect(overlaps(nextGroup, leftWall.frame, 20)).toBe(false);
  });

  test("empty Messages group with large padding keeps its one-note hull clear of neighbors", () => {
    const blocker = obj("obj_blocker", "note", { x: 0, y: 0, w: 300, h: 200 }, { title: "Neighbor" });
    const group = obj("obj_messages", "group", { x: 0, y: 0, w: 100, h: 100 }, {
      key: "region/easl/messages",
      title: "Messages",
      padding: 100,
      members: [],
    });

    const plan = planMessagePlacement([blocker, group], group, { w: 280, h: 180 });
    expect(plan?.frame).toBeDefined();
    const hull = groupFrameAround([plan!.frame!], 100);
    expect(overlaps(hull, blocker.frame, 24)).toBe(false);
  });

  test("fractional obstacle edges round outward so relocation never overlaps", () => {
    const blocker = obj("obj_frac", "note", { x: -1000.4, y: -1000.4, w: 2000.8, h: 2000.8 }, { title: "Big" });
    const manifest = obj("obj_manifest", "note", { x: 0, y: 0, w: 280, h: 120 }, { key: "region/easl/messages/manifest" }, 1);
    const group = obj("obj_messages", "group", groupFrameAround([manifest.frame], 24), {
      key: "region/easl/messages",
      title: "Messages",
      padding: 24,
      members: [manifest.id],
    });

    const { groupFrame } = applyPlan([blocker, manifest, group], "obj_messages", { w: 280, h: 180 }, "obj_p1", 2);
    expect(overlaps(groupFrame, blocker.frame, 24)).toBe(false);
  });

  test("moves nested groups via layout.translate and ignores unrecognized shape fills", () => {
    const nestedChild = obj("obj_child", "note", { x: 100, y: 100, w: 200, h: 100 }, { title: "Child" }, 1);
    const nestedGroup = obj("obj_nested", "group", groupFrameAround([nestedChild.frame], 24), {
      title: "Nested",
      padding: 24,
      members: [nestedChild.id],
    }, 1);
    const blocker = obj("obj_blocker", "note", { x: 0, y: 0, w: 500, h: 400 }, { title: "Blocker" });
    const nonBlockingShape = obj("obj_outline", "shape", { x: 520, y: 0, w: 800, h: 800 }, { kind: "rect", fill: "unknown-fill" });
    const messagesGroup = obj("obj_messages", "group", groupFrameAround([nestedGroup.frame], 24), {
      key: "region/easl/messages",
      title: "Messages",
      padding: 24,
      members: [nestedGroup.id],
    });

    const plan = planMessagePlacement([blocker, nonBlockingShape, nestedChild, nestedGroup, messagesGroup], messagesGroup, { w: 280, h: 160 });
    expect(plan).toBeDefined();
    const nestedMove = plan!.moves.find((m) => m.id === "obj_nested");
    expect(nestedMove?.kind).toBe("translate");
    const ops = buildMoveBatchOps(plan!.moves);
    expect(ops.some((op) => op.method === "layout.translate")).toBe(true);
    const nextHull = groupFrameAround([nestedMove!.frame, plan!.frame!], 24);
    expect(overlaps(nextHull, blocker.frame, 0)).toBe(false);
  });

  test("handles inverted frames and low ceilings with distant right obstacles quickly", () => {
    const inverted = obj("obj_inv", "note", { x: 100, y: 200, w: -100, h: -100 }, { key: "region/easl/messages/manifest" }, 1);
    const lowFloor = obj("obj_floor", "note", { x: -500, y: 260, w: 2000, h: 200 }, { title: "Floor" });
    const distantWall = obj("obj_far", "note", { x: 1_000_000_000, y: 0, w: 100, h: 1000 }, { title: "Far" });
    const group = obj("obj_messages", "group", groupFrameAround([inverted.frame], 24), {
      key: "region/easl/messages",
      title: "Messages",
      padding: 24,
      members: [inverted.id],
    });

    expect(groupFrameAround([inverted.frame], 24)).toEqual({ x: -24, y: 44, w: 148, h: 180 });
    const start = performance.now();
    const { groupFrame } = applyPlan([inverted, lowFloor, distantWall, group], "obj_messages", { w: 280, h: 300 }, "obj_p1", 2);
    expect(performance.now() - start).toBeLessThan(200);
    expect(overlaps(groupFrame, lowFloor.frame, 0)).toBe(false);
  });

  test("repairs overlapping siblings even when the group clears external obstacles", () => {
    const p1 = obj("obj_p1", "note", { x: 200, y: 200, w: 280, h: 180 }, { key: "region/easl/messages/post/1" }, 1);
    const p2 = obj("obj_p2", "note", { x: 200, y: 200, w: 280, h: 180 }, { key: "region/easl/messages/post/2" }, 2);
    const group = obj("obj_messages", "group", groupFrameAround([p1.frame, p2.frame], 24), {
      key: "region/easl/messages",
      title: "Messages",
      padding: 24,
      members: [p1.id, p2.id],
    });

    const repair = planMessagePlacement([p1, p2, group], group);
    expect(repair).toBeDefined();
    expect(repair!.moves.length).toBeGreaterThan(0);
    const moved = new Map(repair!.moves.map((m) => [m.id, m.frame]));
    const f1 = moved.get(p1.id) ?? p1.frame;
    const f2 = moved.get(p2.id) ?? p2.frame;
    expect(overlaps(f1, f2, 0)).toBe(false);
  });
});
