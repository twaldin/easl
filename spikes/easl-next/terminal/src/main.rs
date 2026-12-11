mod engine;
mod transport;

use anyhow::{Context as _, Result, bail};
use engine::{BG, CELL_H, CELL_W, Engine, Frame, GridSize};
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, FocusHandle, KeyDownEvent, Pixels, Render,
    ScrollEvent, TextAlign, TextRun, Window, WindowBounds, WindowOptions, canvas, div, fill, font,
    point, prelude::*, px, rgb, size,
};
use std::{
    ffi::OsString,
    time::{Duration, Instant},
};
use transport::{Attachment, Output};

const BIG: GridSize = GridSize { cols: 72, rows: 24 };
const SMALL: GridSize = GridSize { cols: 60, rows: 18 };
const CLIP_X: f32 = 100.;
const CLIP_Y: f32 = 90.;
const CLIP_W: f32 = 580.;
const CLIP_H: f32 = 370.;
const PASTE: &str = "paste 界 e\u{301}";

struct Pending {
    marker: String,
    start: Instant,
    parse: Duration,
    last_read: Option<Instant>,
}

struct Tile {
    name: String,
    engine: Engine,
    link: Attachment,
    focus: FocusHandle,
    size: GridSize,
    zoom: u32,
    batch: u32,
    pending: Option<Pending>,
    dump: bool,
    detaching: bool,
}

impl Tile {
    fn input(&mut self, key: &KeyDownEvent, cx: &mut Context<Self>) -> Result<()> {
        let k = &key.keystroke;
        match k.key.as_str() {
            "f1" | "f2" | "f3" => {
                self.zoom = match k.key.as_str() {
                    "f1" => 100,
                    "f2" => 50,
                    _ => 10,
                };
                self.dump = true;
                cx.notify();
            }
            "f4" => {
                let size = if self.size.cols == BIG.cols {
                    SMALL
                } else {
                    BIG
                };
                self.engine.resize(size)?;
                self.link.resize(size)?;
                self.size = size;
                cx.notify();
            }
            "f8" => cx.write_to_clipboard(ClipboardItem::new_string(PASTE.into())),
            "f9" => {
                self.dump = true;
                cx.notify();
            }
            "f12" => {
                self.detaching = true;
                self.link.write(b"\x1c")?;
            }
            "v" if (k.modifiers.control && k.modifiers.shift) || k.modifiers.platform => {
                let frame = self.engine.frame()?;
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    if frame.bracketed {
                        self.link.write(
                            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).as_bytes(),
                        )?;
                    } else {
                        self.link.write(text.as_bytes())?;
                    }
                }
            }
            "enter" => self.link.write(b"\r")?,
            "backspace" => self.link.write(b"\x7f")?,
            "tab" => self.link.write(b"\t")?,
            _ if !k.modifiers.control && !k.modifiers.platform && !self.detaching => {
                if let Some(text) = &k.key_char {
                    if text == "b" {
                        self.batch += 1;
                        self.pending = Some(Pending {
                            marker: format!("FRAME:{:04}", self.batch),
                            start: Instant::now(),
                            parse: Duration::ZERO,
                            last_read: None,
                        });
                    }
                    self.link.write(text.as_bytes())?;
                }
            }
            _ => return Ok(()),
        }
        cx.stop_propagation();
        Ok(())
    }

    fn advance(&mut self, output: Output) -> Result<()> {
        let now = Instant::now();
        let replies = self.engine.feed(&output.bytes);
        if let Some(pending) = &mut self.pending {
            pending.parse += now.elapsed();
            pending.last_read = Some(output.at);
        }
        for reply in replies {
            self.link.write(&reply)?;
        }
        Ok(())
    }
}

impl Render for Tile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let start = Instant::now();
        let frame = self.engine.frame().expect("VT snapshot");
        let snapshot_us = start.elapsed().as_micros();
        let matched = self
            .pending
            .as_ref()
            .is_some_and(|p| frame.runs.iter().any(|run| run.text.starts_with(&p.marker)));
        let sample = if matched { self.pending.take() } else { None };
        let dump = std::mem::take(&mut self.dump);
        let zoom = self.zoom;
        let grid = self.size;
        let name = self.name.clone();
        div().size_full().relative().bg(rgb(0x101820)).text_color(rgb(0xd2e4ed))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|tile, key, _, cx| {
                if let Err(err) = tile.input(key, cx) { eprintln!("FAULT input: {err:#}"); cx.quit(); }
            }))
            .on_scroll(cx.listener(|tile, wheel: &ScrollEvent, _, cx| {
                if clip().contains(&wheel.position) {
                    let dy = wheel.delta.pixel_delta(px(f32::from(CELL_H))).y.signum();
                    if dy != 0. {
                        tile.engine.scroll(if dy > 0. { -3 } else { 3 });
                        tile.dump = true;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .child(canvas(|_, _, _| (), move |_, _, window, cx| {
                let paint_start = Instant::now();
                draw(&frame, grid, zoom, window, cx);
                let end = Instant::now();
                if let Some(pending) = sample {
                    let read = pending.last_read.expect("sample requires PTY bytes");
                    println!("SAMPLE {} {zoom} {} {snapshot_us} {} {} {} {}", pending.marker,
                        pending.parse.as_micros(), (end - paint_start).as_micros(),
                        (read - pending.start).as_micros(), (end - read).as_micros(), (end - pending.start).as_micros());
                }
                if dump {
                    println!("DUMP {zoom} {}x{} alt={} paste={}", grid.cols, grid.rows, frame.alt, frame.bracketed);
                    for run in frame.runs {
                        println!("CELL {} {} {:06x} {}", run.row, run.col, run.fg, run.text);
                    }
                    println!("END");
                }
            }).absolute().size_full())
            .child(div().absolute().left(px(100.)).top(px(35.)).text_size(px(23.)).child(format!("Terminal / {name}")))
            .child(div().absolute().left(px(100.)).top(px(492.)).text_size(px(14.)).child(format!(
                "{zoom}% camera   ·   {} × {} PTY   ·   F1/F2/F3 zoom   F4 resize   F12 detach", grid.cols, grid.rows)))
    }
}

fn clip() -> Bounds<Pixels> {
    Bounds::new(point(px(CLIP_X), px(CLIP_Y)), size(px(CLIP_W), px(CLIP_H)))
}

fn draw(frame: &Frame, grid: GridSize, zoom: u32, window: &mut Window, cx: &mut App) {
    let clip = clip();
    let scale = zoom as f32 / 100.;
    let w = px(f32::from(CELL_W) * scale);
    let h = px(f32::from(CELL_H) * scale);
    let origin = point(clip.origin.x - w * 1.5, clip.origin.y + px(14.));
    window.paint_quad(fill(clip, rgb(0x233643)));
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        window.paint_quad(fill(
            Bounds::new(
                origin,
                size(w * f32::from(grid.cols), h * f32::from(grid.rows)),
            ),
            rgb(BG),
        ));
        let font = font("DejaVu Sans Mono");
        for run in &frame.runs {
            let start = point(origin.x + w * run.col as f32, origin.y + h * run.row as f32);
            if start.x >= clip.origin.x + clip.size.width
                || start.y >= clip.origin.y + clip.size.height
            {
                continue;
            }
            let style = TextRun {
                len: run.text.len(),
                font: font.clone(),
                color: rgb(run.fg).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                run.text.clone().into(),
                px(16. * scale),
                &[style],
                run.text.is_ascii().then_some(w),
            );
            shaped
                .paint(start, h, TextAlign::Left, None, window, cx)
                .expect("terminal glyph paint");
        }
        if let Some((row, col)) = frame.cursor {
            let p = point(
                origin.x + w * col as f32,
                origin.y + h * (row + 1) as f32 - px(2. * scale),
            );
            window.paint_quad(fill(Bounds::new(p, size(w, px(2. * scale))), rgb(0x75ddad)));
        }
    });
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let name = args.next().and_then(|arg| arg.into_string().ok()).context(
        "usage: easl-terminal-spike alacritty|ghostty [--small] <attach executable> [args...]",
    )?;
    let mut argv: Vec<OsString> = args.collect();
    let grid = if argv.first().is_some_and(|arg| arg == "--small") {
        argv.remove(0);
        SMALL
    } else {
        BIG
    };
    if argv.is_empty() {
        bail!("pass an explicit attach command");
    }
    let engine = Engine::new(&name, grid)?;
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(820.), px(550.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Easl terminal spike");
                let (link, recv) = Attachment::open(argv, grid).expect("spawn PTY attachment");
                cx.new(|cx: &mut Context<Tile>| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    cx.spawn_in(window, async move |view, cx| {
                        while let Ok(first) = recv.recv().await {
                            let alive = cx.update(|_, cx| {
                                view.update(cx, |tile, cx| {
                                    let result = tile.advance(first).and_then(|()| {
                                        for _ in 0..31 {
                                            let Ok(output) = recv.try_recv() else { break };
                                            tile.advance(output)?;
                                        }
                                        Ok(())
                                    });
                                    if let Err(err) = result {
                                        eprintln!("FAULT stream: {err:#}");
                                        cx.quit();
                                    }
                                    cx.notify();
                                })
                            });
                            if !matches!(alive, Ok(Ok(()))) {
                                return;
                            }
                        }
                        let _ = cx.update(|_, cx| {
                            view.update(cx, |tile, cx| {
                                println!(
                                    "PTY_CLOSED requested={} status={:?}",
                                    tile.detaching,
                                    tile.link.exit_status()
                                );
                                if !tile.detaching {
                                    eprintln!("FAULT unexpected PTY EOF");
                                }
                                cx.quit();
                            })
                        });
                    })
                    .detach();
                    Tile {
                        name,
                        engine,
                        link,
                        focus,
                        size: grid,
                        zoom: 100,
                        batch: 0,
                        pending: None,
                        dump: true,
                        detaching: false,
                    }
                })
            },
        )
        .expect("open GPUI X11/desktop window");
        cx.activate(true);
    });
    Ok(())
}
