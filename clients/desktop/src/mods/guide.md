# Mods of easl EASL_VERSION

easl writes this guide and `easl.d.ts` at each start. They tell what this version does.

A mod is one JavaScript file here, `NAME.js`, that adds native panels to easl. Read `easl.d.ts` for all that it can say. For colors, fonts and themes change `../settings.json` and `../themes/` instead.

```js
/** @type {import("./easl").Mod} */
export default {
  api: 1,
  permissions: [{ command: "selectTool" }, { command: "drawTool" }],
  state: { open: true },
  view: ({ open }) => [{
    place: "float",
    items: [
      { type: "button", label: open ? "Fold" : "Tools", press: { set: { open: !open } } },
      {
        type: "row",
        items: open ? [
          { type: "button", label: "Select", icon: true, press: { command: "selectTool" } },
          { type: "button", label: "Draw", icon: true, press: { command: "drawTool" } },
        ] : [],
      },
    ],
  }],
};
```

- **The code describes, and the user acts.** `view` returns data. A button's `press` happens only when the user presses it. A mod gets no keys and no text that is typed.
- **Live agents.** Put `{ type: "agents" }` in `items` to show agent names and states as they change on this window's current board. Use `prefix` to match the start of each name, and `limit` (1–24, default 8) to set the number of rows. Clicking a row, or choosing it with F6, visits and focuses that agent's terminal on the current board without extra permissions. Easl draws and handles the rows itself without running `view` again or passing board data to the mod.
- **The code reaches nothing.** There is no `fetch`, `require`, `import`, `process`, timer or file. Each run has 2 seconds and 32 MB, and starts anew: keep what must last in `state`. The state is gone when easl quits or the file changes.
- **Permissions are the user's to give.** List exactly what the buttons do. An edit that adds permission waits, and the version before it stays. When the new version is accepted, permissions it no longer lists are removed. Settings shows what is allowed even when a mod is off.
- **A broken file changes nothing.** The last good version stays, also after a restart. easl shows the user what is wrong.
- **The user can turn a mod off.** Your file and its last good version stay. Editing a readable draft can bring back a mod turned off individually. After **Reset desktop configuration**, use **Turn on** in Settings to bring it back. Revoking access removes the accepted copy and its permissions.

Write the whole file at once, such as to `NAME.js.new` and then `mv`. Leave `.kept.json` alone: it holds what the user allowed.
