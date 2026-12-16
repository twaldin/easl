import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { expect, test } from "bun:test";
import { CanvasClient, defaultSocket } from "./index";

test("the default socket is the app's on macOS and easld's elsewhere", () => {
  expect(defaultSocket("darwin", {}, "/Users/tim")).toBe("/Users/tim/Library/Application Support/Easl/easl.sock");
  expect(defaultSocket("darwin", { XDG_STATE_HOME: "/srv/state" }, "/Users/tim")).toBe("/Users/tim/Library/Application Support/Easl/easl.sock");
  expect(defaultSocket("linux", {}, "/home/tim")).toBe("/home/tim/.local/state/easl/easl.sock");
  expect(defaultSocket("linux", { XDG_STATE_HOME: "/srv/state" }, "/home/tim")).toBe("/srv/state/easl/easl.sock");
  expect(defaultSocket("linux", { EASL_HOME: "/srv/easl", XDG_STATE_HOME: "/srv/state" }, "/home/tim")).toBe("/srv/easl/easl.sock");
  expect(defaultSocket("linux", { EASL_HOME: "", XDG_STATE_HOME: "" }, "/home/tim")).toBe("/home/tim/.local/state/easl/easl.sock");
});

test("image.preview sends only an explicit board", async () => {
  const dir = mkdtempSync("/tmp/easl-ts-");
  const socketPath = join(dir, "easl.sock");
  const requests: unknown[] = [];
  const server = createServer((socket) => {
    createInterface({ input: socket }).on("line", (line) => {
      const { id, method, params } = JSON.parse(line);
      requests.push({ method, params });
      socket.write(JSON.stringify({ id, ok: true, result: { kind: "original" } }) + "\n");
    });
  });
  const client = new CanvasClient({ socketPath, board: "brd_default", timeoutMs: 1000 });
  try {
    await once(server.listen(socketPath), "listening");
    const params = { id: "obj_image", maxPixels: 128 };
    await client.api.image.preview(params);
    await client.api.image.preview({ ...params, board: "brd_explicit" });
    expect(requests).toEqual([
      { method: "image.preview", params },
      { method: "image.preview", params: { ...params, board: "brd_explicit" } },
    ]);
  } finally {
    client.close();
    if (server.listening) await once(server.close(), "close");
    rmSync(dir, { recursive: true, force: true });
  }
});
