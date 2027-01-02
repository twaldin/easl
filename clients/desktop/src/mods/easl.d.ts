// Mods of easl EASL_VERSION. easl writes this file at each start: change NAME.js, not this.

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type State = { [key: string]: Json };

/** What mods/NAME.js exports as its default. */
export interface Mod<S extends State = any> {
  /** The version of this contract. */
  api: 1;
  /** All that the buttons do outside the mod. The user allows the list once; more asks them again. */
  permissions?: Permission[];
  /** What `view` starts with. */
  state?: S;
  /**
   * What the mod shows. It runs when the file changes and when a button changes the state, never on a
   * timer. It gets plain data and gives plain data back: no promises, and no functions inside.
   */
  view(state: S): Panel[];
}

/** One thing a mod may do. A `run` is for exactly that program and those arguments. */
export type Permission = { command: Command } | { call: Method } | { run: [string, ...string[]] };

/** At most 8 to a mod, with 400 items together. */
export interface Panel {
  /** `float` is over the board and can be dragged, and `prompt` is on top of the prompt box. The rest dock at an edge. */
  place: "float" | "left" | "right" | "top" | "bottom" | "prompt";
  title?: string;
  /** Takes the place of a part of easl while this shows: `tools` is the drawing toolbar. */
  instead?: "tools";
  /** From top to bottom. */
  items: Item[];
}

/** Colors, fonts, corners and spacing are those of the user's theme. */
export type Item =
  | { type: "text"; text: string; tone?: "normal" | "muted" | "accent" }
  | {
      type: "button";
      label: string;
      /** Shows the icon of its command, if it has one, and the label as its tip. */
      icon?: boolean;
      /** Draws it as on. A drawing tool in use is on by itself. */
      on?: boolean;
      press: Press;
    }
  | { type: "row"; items: Item[] }
  | { type: "column"; items: Item[] }
  | { type: "rule" }
  /**
   * Live names and states on this window's current board. Not passed to the mod's JavaScript.
   * Clicking a row, or choosing it with F6, visits and focuses its terminal on this board.
   */
  | { type: "agents"; prefix?: string; limit?: number };

/** What a button does when the user presses it. All but `set` need their permission in the list. */
export type Press =
  /** Does one of easl's commands, as its menu does. */
  | { command: Command }
  /** Calls the API of the board that is open. `into` puts the result in the state under that key. */
  | { call: { method: Method; params?: { [key: string]: Json }; into?: string } }
  /** Runs a program on the board's computer. `into` puts what it prints in the state under that key. */
  | { run: { command: [string, ...string[]]; into?: string } }
  /** Changes keys of the state. */
  | { set: State };

/** As in shortcuts.json. */
export type Command = "COMMANDS";

/** `easl help METHOD` tells the parameters. Board-scoped calls use the active board. Agent methods can address agents elsewhere on its host. */
export type Method = "METHODS";
