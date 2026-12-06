# Customize the easl mods spike

This guide and `easl.d.ts` ship with the app and are replaced at each start. Their header names the installed version. Work in the directory containing this guide. Read `easl.d.ts` for the file shapes and allowed values. There is no server or real board data.

1. Edit `layout.json` to dock the composer at the top or bottom and show or hide the floating palette.
2. Edit `theme.json` to set the board, surface, text, muted, and accent colors. The composer uses the surface and accent. Set its corner radius in the theme.
3. Edit `keys.json` to set the composer's send chord. The chord works only while the composer has focus. The Send button always works. Only the listed chords are accepted; typing cannot invoke a mod action.
4. Edit `mod.js` to describe the floating drawing palette. The script's completion value must match `ModDescription`. Return an object from an immediately invoked function or end with a parenthesized object. For example:

   ```js
   ({
     capabilities: ["board.tool.select"],
     palette: {
       title: "Drawing tools",
       buttons: [{ label: "Pen", action: { type: "select-tool", tool: "pen" } }],
     },
   })
   ```

5. After all edits, atomically replace `publish` with a new token. Use 1 to 64 ASCII letters, digits, underscores, or hyphens. For example, run `printf '%s\n' ink-tools-1 > publish.next && mv publish.next publish`. Use a new token even after a rejected publish. Do not start the next edit until the window shows that your token was applied or rejected. Use one writer at a time.

The app watches `publish`. Other edits are drafts until you publish. It checks all four files before changing any UI. A rejection leaves the prior UI and its saved copy in place, including on restart. Click **Reset chrome** in the app header to restore stock chrome, even with a broken key file or mod. Reset does not erase your drafts. Publish again with a new token to apply repaired drafts.

`mod.js` runs once per publish in a fresh QuickJS runtime. It does not receive the board, file, network, execution, or clipboard APIs. It cannot register callbacks, timers, or key bindings. The host applies a declared action only after a user clicks its native button. Only `board.tool.select` is allowed. The script runs with a 50 ms deadline, an 8 MiB heap limit, and a 256 KiB stack limit. Each draft and the mod result have a 16 KiB limit. This spike is not a security sandbox. Do not install third-party mods.

Text fields accept 1 to 32 non-control characters. Colors use `#RRGGBB`. The palette accepts 1 to 6 buttons when present. A floating layout requires a palette. Unknown fields and values are rejected. Do not edit host-owned `.active.json`.
