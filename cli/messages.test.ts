import { describe, expect, test } from "bun:test";
import type { CanvasObject, Frame } from "../clients/ts/src/index";
import { groupFrameAround, planMessagePlacement } from "./messages";

function obj(
  id: string,
  type: CanvasObject["type"],
  frame: Frame,
  props: Record<string, unknown> = {},
  createdAt = 1,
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
  return a.x < b.x + b.w + gap && a.x + a.w + gap > b.x && a.y < b.y + b.h + gap && a.y + a.h + gap > b.y;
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
  const groupFrame = groupFrameAround(memberFrames, 24);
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
    // Reproduce the overlapping posts that drifted into Home Wi-Fi and spanned across Yours + Live KPIs.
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
    // Must land inside the empty space under manifest (x=1000, y=1210), never drifting left of 1000.
    expect(plan!.frame!.x).toBeGreaterThanOrEqual(1000);
    expect(plan!.frame!.y).toBe(1210);
    const nextGroup = groupFrameAround([manifest.frame, post1.frame, post2.frame, plan!.frame!], 24);
    expect(overlaps(nextGroup, leftWall.frame, 20)).toBe(false);
  });
});
