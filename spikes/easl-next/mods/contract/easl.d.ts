export type Color = `#${string}`;

/** layout.json */
export interface Layout {
  composer: "top" | "bottom";
  palette: "floating" | "hidden";
}

/** theme.json */
export interface Theme {
  board: Color;
  surface: Color;
  text: Color;
  muted: Color;
  accent: Color;
  /** Whole pixels, from 4 to 24. */
  composerRadius: number;
}

/** keys.json */
export interface Keys {
  composerSend: "enter" | "ctrl-enter" | "ctrl-shift-enter";
}

export type Tool = "select" | "pen" | "highlighter";
export type Capability = "board.tool.select";
export type Action = { type: "select-tool"; tool: Tool };

/** Completion value of mod.js. Every action requires its capability. */
export interface ModDescription {
  capabilities: Capability[];
  palette: {
    title: string;
    buttons: { label: string; action: Action }[];
  } | null;
}
