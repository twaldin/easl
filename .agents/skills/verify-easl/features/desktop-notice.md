# Easl Desktop notice

A strip under every board window's titlebar says that Easl Desktop exists, until it is closed or the app is installed.

## Sub-features

- `notice-download` opens the download in the browser and leaves the keyboard where it was.
- `notice-close` removes the strip from every window and tab, also after a restart.
- `notice-installed` hides it while `sh.easl.desktop` is installed.
- `notice-menu` is easl › **Get Easl Desktop…**, or **Open Easl Desktop** once it is installed.

## Driving it with dev.sh

Preconditions: a fresh `EASL_DEV_HOME` and `EASL_DEV_EXTERNAL_OPEN=log`. The strip is above the content, so its replay coordinates have a negative `y`: `contentTop` in `input state` includes it, and a fresh AX tree gives its buttons' screen frames.

- Type half a line in a terminal, click **Download**, type the rest, and press Return. Require `Easl Desktop: https://…` in `app.log` and the whole line in the terminal.
- With two tabs, click the close button. Require it gone from both, the window's frame unchanged, and `"desktopNoticeClosed":true` in `ui-settings.json`. Restart and require it still gone.
- Install the app under `~/Applications`, since LaunchServices ignores apps under `/tmp`. Bring easl forward and require the strip gone and the menu item renamed. Remove the app afterwards.
- Capture light, dark and full screen. `view.snapshot` must never show the strip.
