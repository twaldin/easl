## Find the files

This guide and [generated.ts](generated.ts) come from the running Easl Desktop build. The TypeScript file describes the Easl board API, not the Desktop settings below. Leave these two generated files alone. Edit the person's config files instead, and keep keys you are not changing.

Desktop writes this guide in `agent-guide/` inside its config directory on the machine running Desktop, even for an SSH board. The config directory is:

- Linux: `$XDG_CONFIG_HOME/easl-desktop` or `~/.config/easl-desktop`.
- macOS: `~/Library/Application Support/EaslDesktop`.
- Windows: `%APPDATA%\EaslDesktop`.

An absolute `EASL_DESKTOP_CONFIG_DIR` overrides that directory. An empty or relative override disables guide installation. To verify which build wrote the guide, compare the version above with `easl-desktop --version`. The guide does not go in the board's project or on its host. Opening a read-only `--reply` snapshot does not install it.

## Change Desktop settings

Open **Easl ▸ Settings… ▸ settings.json** to find the active `settings.json`. Merge the keys you need rather than replacing the file. For example, these settings keep the Prompt visible, show the full footer, and place the Work panel on the left:

```json
{
  "promptBar": "always",
  "footer": "full",
  "workPanel": { "side": "left" }
}
```

Use `"auto"` for the default Prompt behavior, `"slim"` for the default footer, or `"right"` for the default Work panel side. `workPanel` can also set `open`, a `width` from 280 to 800, and the section lists `order`, `hidden`, and `folded`. Desktop saves changes you make to the panel there too.

Set `"tileBar": true` to show the tile navigation strip at the bottom of the board. Leave it off unless the user wants it. `tileKeyRepeat` is how fast a held Previous Tile, Next Tile, or Zoom to Preset key goes on: `"slow"`, `"medium"`, `"fast"`, or `"off"`.

Set `"promptAppearance": { "maxWidth": 640, "corners": 6, "edge": "top" }` to change the Prompt without changing the board's cards. It opens at the bottom by default. Width ranges from 320 to 1200, and corners from 0 to 32. The default maximum width is 760; omit `corners` to follow the theme.

Desktop follows `settings.json` while it runs. Check the footer for a settings error, and check the Prompt and footer on the board. Open the Work panel with H on the board to check its side and section order.

## Add a named theme

Put a JSON file such as `themes/charcoal.json` beside `settings.json`:

```json
{
  "background": "#0b0b0b",
  "accent": "#ff7a33",
  "contrast": 50,
  "corners": 8
}
```

`contrast` ranges from 0 to 100 and `corners` from 0 to 16. Select **charcoal** in **Settings… ▸ Theme**, or set `"theme": "charcoal"` in `settings.json`. Check the preview in Settings and the colors on the board. For an unnamed theme, set `"theme": "custom"` and put the same fields under `custom` in `settings.json`.

## Add a Work feed

On the board's host, edit `~/.config/easl/work.json`. For an SSH board, that file is on the remote host. It is not in the Desktop config directory or the project. For example, to call your own `my-work` command:

```json
{"feeds": [{"run": ["my-work", "--json"], "every": 30}]}
```

Use only commands you trust. Desktop runs them in the host user's home with the login shell's `PATH`, only while the Work panel is open. `every` is in seconds and has a minimum of 10. Each command has 20 seconds to print its JSON. For example:

```json
{"version": 1, "sections": [{"id": "todo", "title": "To do", "items": [{"id": "todo:1", "title": "Renew the certificate"}]}]}
```

Run your command on that host first to check its output. Then open the Work panel on the board with H and check that the section and row appear. When you add feeds, they supply pull requests too, in place of the built-in `gh` query.

## Change a keyboard shortcut

In **Settings… ▸ Keyboard Shortcuts**, choose an action and record a chord. Use **Clear** to remove it, **Reset** to restore that action's default, or **Swap** when the editor offers to exchange conflicting bindings. Check the new chord in the action's menu and try it with the board focused.

Desktop saves bindings in `shortcuts.json` inside an overridden `EASL_DESKTOP_CONFIG_DIR`. By default it uses `shortcuts.json` in the neighboring `easl` directory, such as `$XDG_CONFIG_HOME/easl/shortcuts.json` or `~/.config/easl/shortcuts.json` on Linux. Use the editor to choose valid chords and avoid conflicts.
