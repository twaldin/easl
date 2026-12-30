#!/usr/bin/env python3
"""Prove what a person does in a changes tile in the real viewer, on private X11 and easld: Stage, Unstage and
Discard by button and by key, on a local board and over SSH, and reading a diff: folding, Viewed, the filter, the
keys, and the code behind a line. A mirror repository says what git must report after every step."""

import argparse
from contextlib import ExitStack, contextmanager
from hashlib import sha256 as digest
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time

sys.dont_write_bytecode = True

import prove_m11_x11 as m11
import prove_m12_x11 as m12
import prove_m13_x11 as m13
import prove_m14_x11 as m14
from prove_x11 import (config_dir, 
    SIGNALS, TILE_HEADER, Window, interrupts, isolate, owned_terminal_board, record, require, rpc, sha256,
    software_display, until,
)

# The heights of a tile's strip and rows, and the widths at the right of its headers.
STRIP, LISTED, FILE, HUNK, LINE = 28, 20, 28, 24, 16
BUTTON, GAP, EDGE, VIEWED = 56, 4, 10, 64
WIDTH = 560
TILE, RAISED, ERROR, ACCENT = (0x17,) * 3, (0x26,) * 3, (0xff, 0x66, 0x5c), (0x5c, 0x9d, 0xff)
ADDED = (0x15, 0x30, 0x1f)
ODD = "it's \"odd\" $HOME.txt"
EDITS = {5: "five", 30: "thirty\nand more", 55: "fifty-five"}
BASE = {"alpha.txt": None, "gone.txt": "was here\n", ODD: "one\r\ntwo\r\n"}
TREE = {"alpha.txt": None, "gone.txt": None, ODD: "one\r\nTWO\r\nno newline", "zed new.txt": "untracked\n"}


def numbered(*picked, extra=()):
    edits = {n: EDITS[n] for n in picked} | dict(extra)
    return "".join(edits.get(n, f"line {n}") + "\n" for n in range(1, 61))


class Repo:
    """The board's repository, and a mirror that plain git brings to the state each step must leave."""

    def __init__(self, box, root):
        self.box, self.root, self.mirror = box, root, root.with_name(root.name + "-mirror")
        self.tree = {**TREE, "alpha.txt": numbered(*EDITS)}
        self.index = {**BASE, "alpha.txt": numbered()}
        for at in (self.root, self.mirror):
            at.mkdir(parents=True)
            self.git(at, "init", "-q", "-b", "main")
            for path, text in self.index.items():
                self.write(at, path, text)
            self.git(at, "add", "-A")
            self.git(at, "commit", "-q", "-m", "base")
        self.head = dict(self.index)
        for path, text in self.tree.items():
            self.write(self.root, path, text)

    def git(self, at, *args, input=None):
        env = dict(self.box.env, GIT_AUTHOR_DATE="2026-01-01T00:00:00Z", GIT_COMMITTER_DATE="2026-01-01T00:00:00Z",
                   GIT_OPTIONAL_LOCKS="0")
        done = subprocess.run(("git", "-c", "user.name=Proof", "-c", "user.email=proof@example.com", *args), cwd=at,
                              env=env, input=input, capture_output=True, timeout=10)
        require(done.returncode == 0, f"git {args}: {done.stderr}")
        return done.stdout

    @staticmethod
    def write(at, path, text):
        if text is None:
            (at / path).unlink(missing_ok=True)
        else:
            (at / path).write_bytes(text.encode())

    def reports(self, at):
        return {name: self.git(at, *args).decode() for name, args in (
            ("status", ("status", "--porcelain", "-uall")), ("cached", ("diff", "--cached")), ("tree", ("diff",)))}

    def expected(self):
        for path in {*self.head, *self.index, *self.tree}:
            self.write(self.mirror, path, self.tree.get(path))
        self.git(self.mirror, "read-tree", "HEAD")
        for path, text in self.index.items():
            if text is None:
                self.git(self.mirror, "update-index", "--force-remove", "--", path)
            else:
                blob = self.git(self.mirror, "hash-object", "-w", "--no-filters", "--stdin", input=text.encode()).decode().strip()
                self.git(self.mirror, "update-index", "--add", "--cacheinfo", f"100644,{blob},{path}")
        return self.reports(self.mirror)

    def check(self, proof, step, *, index=None, tree=None):
        """Waits until git says of the repository what it says of the mirror after this change."""
        self.index.update(index or {})
        self.tree.update(tree or {})
        wanted = self.expected()

        def same():
            seen = self.reports(self.root)
            require(seen == wanted, f"{step}: git reports {seen}, not {wanted}")
            for path, text in self.tree.items():
                held = (self.root / path).read_bytes() if (self.root / path).exists() else None
                require(held == (text and text.encode()), f"{step}: {path} holds {held!r}")
            return dict(status=seen["status"], cached_sha256=digest(seen["cached"].encode()).hexdigest(), same_as_plain_git=True)

        proof.steps[step] = proof.wait(step, same)
        proof.save()

    def files(self, paths):
        """The files of the diff of `paths` in git's order, each with how many lines its hunks show."""
        text = self.git(self.root, "diff", "-M", "-U3", "HEAD", "--", *paths)
        for path in sorted(self.git(self.root, "ls-files", "-z", "--others", "--exclude-standard", "--", *paths).decode().split("\0")[:-1]):
            done = subprocess.run(("git", "diff", "--no-index", "--", "/dev/null", path), cwd=self.root, env=self.box.env,
                                  capture_output=True, timeout=10)
            text += done.stdout
        files = []
        for line in text.decode().split("\n"):
            if line.startswith("diff --git "):
                files.append((next(path for path in paths if path in line.replace("\\", "")), []))
            elif line.startswith("@@ "):
                files[-1][1].append(0)
            elif files and files[-1][1] and line[:1] in ("+", "-", " "):
                files[-1][1][-1] += 1
        return files


class Tile:
    def __init__(self, proof, repo, x, *paths):
        self.proof, self.repo, self.paths = proof, repo, paths
        self.id = proof.create("changes", (x, 0, WIDTH, 640), base="HEAD", title="Changes", paths=list(paths))

    def header(self, path, hunk=None):
        """The middle of a file's header, or of its hunk's counted from 1, below the tile's strip, and whether it is
        a file's."""
        files = self.repo.files(self.paths)
        top = LISTED * len(files) if len(files) > 1 else 0
        for name, hunks in files:
            if name == path and hunk is None:
                return top + FILE / 2, True
            top += FILE
            # A deleted file shows its name alone.
            if name == "gone.txt":
                continue
            for n, lines in enumerate(hunks, 1):
                if name == path and n == hunk:
                    return top + HUNK / 2, False
                top += HUNK + LINE * lines
        raise AssertionError(f"no header for {path} {hunk}")

    def line(self, path, hunk, line):
        """The middle of a line of a hunk, counted from 1."""
        return self.header(path, hunk)[0] + HUNK / 2 + (line - .5) * LINE, False

    def spot(self, row, slot=None):
        """The middle of a header, or of its Discard (0) or Stage (1) button."""
        x, y, w, h = self.proof.rect(self.id)
        scale = w / WIDTH
        top = y + 1 + (TILE_HEADER + STRIP) * scale
        at = top + row[0] * scale
        require(top < at < y + h, f"row {row} is outside the tile")
        left = EDGE + (VIEWED if row[1] else 0) + BUTTON / 2 + (slot or 0) * (BUTTON + GAP)
        return x + (w / 3 if slot is None else w - 1 - left * scale), at

    def viewed_box(self, path):
        x, _, w, _ = self.proof.rect(self.id)
        return x + w - 1 - (EDGE + VIEWED - 12) * w / WIDTH, self.spot(self.header(path))[1]

    def number(self, row):
        return self.proof.rect(self.id)[0] + 24, self.spot(row)[1]

    def button(self, im, row, slot):
        x, y = self.spot(row, slot)
        # Over its label.
        return im.getpixel((round(x), round(y - 7)))[:3]

    def offers(self, row, *, stage=True, discard=True, asked=False):
        def check(im):
            seen = [self.button(im, row, slot) for slot in (0, 1)]
            require((seen[0] == (ERROR if asked else RAISED)) == discard, f"Discard on row {row}: {seen}")
            require((seen[1] == RAISED) == stage, f"Stage on row {row}: {seen}")
            return dict(row=row, colors=seen)
        return check

    def hover(self, row, name, slot=None, check=lambda im: {}, **offers):
        self.proof.move(tuple(map(round, self.spot(row))))
        return self.proof.shot(name, lambda im: {**self.offers(row, **offers)(im), **check(im)})

    def click(self, row, slot=None):
        # A hand reaches a button after the frame that shows it, and a header takes no click until git
        # has been read again.
        self.proof.move(tuple(map(round, self.spot(row))))
        self.proof.wait(f"a button on row {row}", lambda: require(
            self.button(self.proof.window.capture(), row, slot or 0) in (RAISED, ERROR), "it does not show"))
        self.proof.click(*self.spot(row, slot))
        # Off the button, still on its row.
        self.proof.move(tuple(map(round, self.spot(row))))

    def current(self, row):
        def check(im):
            x, y = self.proof.rect(self.id)[0], self.spot(row)[1]
            # Past the outline of the selected tile, which has the same color.
            bar = im.getpixel((round(x + 2), round(y)))[:3]
            require(bar == ACCENT, f"row {row} is not the current one: {bar}")
            return dict(current=row)
        return check

    def surface(self, row, color):
        """What is behind the end of a line."""
        def check(im):
            x, y, w, _ = self.proof.rect(self.id)
            seen = im.getpixel((round(x + w - 12), round(self.spot(row)[1])))[:3]
            require(seen == color, f"row {row} is on {seen}, not {color}")
            return dict(row=row, surface=seen)
        return check

    def says(self, row, *texts):
        def check(im):
            x, y, w, _ = self.proof.rect(self.id)
            _, at = self.spot(row)
            crop = tuple(map(round, (x + 8, at - 9, x + w - 2, at + 9)))
            for text in texts:
                m11.words(im, crop, text)
            return dict(texts=texts)
        return check

    def unstaged(self, row):
        """The row no longer says that it is staged, which it does until the tile was read again."""
        def check(im):
            x, y, w, _ = self.proof.rect(self.id)
            _, at = self.spot(row)
            lines = list(m11.m10.text_lines(im, tuple(map(round, (x + 8, at - 9, x + w - 2, at + 9)))))
            text = " ".join(line for line, _ in lines).lower()
            require("stage" in text and "staged" not in text and "unstage" not in text, f"row {row} says {lines}")
            return dict(unstaged=row)
        return check

    def viewed(self):
        return self.proof.objects()[self.id]["props"].get("viewed")


def notice(proof, text):
    """The footer says it for some seconds only, so it is looked at before git and before the tile, which is read again.
    Reading takes the longest, so each picture is read once, and all that it said is told if `text` never came."""
    said = {}

    def check(im):
        crop = m13.footer(proof.window)
        shown = im.crop(crop).tobytes()
        if shown not in said:
            said[shown] = list(m11.m10.text_lines(im, crop))
        try:
            return dict(text=text, bounds=m11.words(im, crop, text, lines=said[shown]))
        except AssertionError as error:
            raise AssertionError(f"{error}, of all that it said: {[line for lines in said.values() for line, _ in lines]}")
    return check


def unchanged_objects(proof, before):
    require(proof.objects().keys() == before, "a key meant for the tile changed the board")


def prove_keys(proof, repo, tile):
    board = proof.objects().keys()
    first, second, third = (tile.header("alpha.txt", n) for n in (1, 2, 3))
    tile.hover(first, "hover")
    tile.click(first)
    proof.shot("current-hunk", lambda im: {**tile.offers(first)(im), **tile.current(first)(im)})
    proof.press("s")
    proof.shot("said-staged", notice(proof, "Staged."))
    repo.check(proof, "key_stage", index={"alpha.txt": numbered(5)})
    proof.shot("staged", lambda im: {**tile.offers(first)(im), **tile.says(first, "staged", "Unstage")(im)})
    proof.press("s")
    proof.shot("already-staged", notice(proof, "Already staged."))
    repo.check(proof, "key_stage_twice")
    proof.press("u")
    proof.shot("said-unstaged", notice(proof, "Unstaged."))
    repo.check(proof, "key_unstage", index={"alpha.txt": numbered()})
    proof.shot("unstaged", tile.unstaged(first))
    proof.press("j")
    proof.shot("next-hunk", tile.offers(second))
    proof.press("s")
    repo.check(proof, "key_stage_second", index={"alpha.txt": numbered(30)})
    proof.shot("second-staged", tile.says(second, "staged", "Unstage"))

    proof.press("j")
    proof.press("r")
    proof.shot("discard-asked", tile.offers(third, asked=True))
    proof.press("r", "r")
    proof.shot("r-only-asks", tile.offers(third, asked=True))
    repo.check(proof, "r_never_discards")
    proof.press("k")
    proof.shot("question-dropped", lambda im: {**tile.offers(second)(im), **tile.offers(third, stage=False, discard=False)(im)})
    proof.press("ctrl+BackSpace")
    proof.quiet()
    repo.check(proof, "confirm_without_question")
    unchanged_objects(proof, board)
    proof.press("j")
    proof.press("r")
    proof.shot("asked-again", tile.offers(third, asked=True))
    proof.press("ctrl+BackSpace")
    proof.shot("said-discarded", notice(proof, "Discarded."))
    repo.check(proof, "key_discard", tree={"alpha.txt": numbered(5, 30)})
    # The hunk before it is current now, and the tile did not scroll.
    proof.shot("discarded", tile.offers(second))
    proof.press("ctrl+z")
    proof.shot("undone", notice(proof, "Undone."))
    repo.check(proof, "undo_discard", tree={"alpha.txt": numbered(*EDITS)})
    proof.press("ctrl+shift+z")
    repo.check(proof, "redo_discard", tree={"alpha.txt": numbered(5, 30)})
    proof.press("ctrl+z")
    repo.check(proof, "undo_again", tree={"alpha.txt": numbered(*EDITS)})
    proof.press("ctrl+z")
    repo.check(proof, "undo_stage", index={"alpha.txt": numbered()})
    unchanged_objects(proof, board)


def prove_buttons(proof, repo, tile, others):
    third, odd = tile.header("alpha.txt", 3), others.header(ODD, 1)
    tile.hover(third, "hover-third")
    tile.click(third, 1)
    repo.check(proof, "button_stage", index={"alpha.txt": numbered(55)})
    proof.shot("button-staged", tile.says(third, "staged", "Unstage"))
    tile.click(third, 1)
    repo.check(proof, "button_unstage", index={"alpha.txt": numbered()})

    others.hover(odd, "hover-odd")
    others.click(odd, 0)
    proof.shot("button-asks", others.offers(odd, asked=True))
    repo.check(proof, "first_click_asks")
    tile.click(third)
    proof.shot("click-elsewhere-drops", tile.offers(third))
    others.click(odd, 0)
    proof.shot("button-asks-again", others.offers(odd, asked=True))
    others.click(odd, 0)
    repo.check(proof, "button_discard", tree={ODD: BASE[ODD]})
    proof.press("ctrl+z")
    repo.check(proof, "undo_button_discard", tree={ODD: TREE[ODD]})

    # Files: the edited one, the deleted one, and the untracked one.
    for name, tile, path, wanted in (("edited", tile, "alpha.txt", numbered()),
                                     ("deleted", others, "gone.txt", BASE["gone.txt"]),
                                     ("untracked", others, "zed new.txt", None)):
        row = tile.header(path)
        tile.hover(row, f"hover-{name}-file")
        tile.click(row, 1)
        before = repo.index.get(path)
        repo.check(proof, f"stage_{name}_file", index={path: repo.tree[path]})
        proof.shot(f"staged-{name}-file", tile.says(row, "Unstage"))
        tile.click(row, 1)
        repo.check(proof, f"unstage_{name}_file", index={path: before})
        proof.shot(f"unstaged-{name}-file", tile.says(row, "Stage"))
        tile.click(row, 0)
        proof.shot(f"discard-{name}-file-asked", tile.offers(row, asked=True))
        tile.click(row, 0)
        held = repo.tree[path]
        repo.check(proof, f"discard_{name}_file", tree={path: wanted})
        proof.press("ctrl+z")
        proof.shot(f"undone-{name}-file", notice(proof, "Undone."))
        repo.check(proof, f"undo_discard_{name}_file", tree={path: held})


def prove_quick(proof, repo, others):
    """A click on Stage in a second file while git still does the first."""
    odd, new = others.header(ODD), others.header("zed new.txt")
    with held(proof, "update-index", lambda: others.click(odd, 1)):
        others.click(new, 1)
        proof.shot("one-stages-one-waits", lambda im: {**others.says(odd, "Staging")(im), **others.says(new, "Staging")(im)})
        repo.check(proof, "nothing_staged_yet")
    repo.check(proof, "both_staged", index={path: repo.tree[path] for path in (ODD, "zed new.txt")})
    proof.shot("both-say-staged", lambda im: {**others.says(others.header(ODD, 1), "staged")(im),
                                             **others.says(others.header("zed new.txt", 1), "staged", "Unstage")(im)})
    proof.press("ctrl+z", "ctrl+z")
    proof.shot("both-undone", notice(proof, "Undone."))
    repo.check(proof, "undo_both", index={ODD: BASE[ODD], "zed new.txt": None})


def prove_lines(proof, repo, tile):
    """The second hunk takes `line 30` away and adds `thirty` and `and more`."""
    second = tile.header("alpha.txt", 2)
    tile.click(second)
    proof.press("shift+Down", "shift+Down")
    proof.shot("two-lines", tile.says(second, "2 lines"))
    proof.press("s")
    repo.check(proof, "stage_two_lines", index={"alpha.txt": numbered(extra=[(30, "thirty")])})
    proof.shot("two-lines-staged", tile.says(second, "partly staged"))
    proof.press("shift+Up")
    proof.shot("last-line", tile.says(second, "1 line"))
    proof.press("r")
    proof.shot("discard-line-asked", tile.offers(second, asked=True))
    tile.click(second, 0)
    repo.check(proof, "discard_one_line", tree={"alpha.txt": numbered(5, 55, extra=[(30, "thirty")])})
    proof.press("ctrl+z")
    repo.check(proof, "undo_discard_one_line", tree={"alpha.txt": numbered(*EDITS)})
    proof.press("ctrl+z")
    repo.check(proof, "undo_stage_two_lines", index={"alpha.txt": numbered()})


def prove_base(proof, tile):
    def compares(base):
        return proof.wait(f"the tile compares with {base}", lambda: require(
            proof.objects()[tile.id]["props"]["base"] == base, proof.objects()[tile.id]["props"]))

    tile.click(tile.header(ODD, 1))
    proof.press("b")
    proof.shot("base-menu")
    proof.press("Down", "Down", "Return")
    compares("merge-base")
    proof.press("ctrl+z")
    compares("HEAD")
    proof.press("b", "Up", "Return")
    proof.shot("base-field", lambda im: m11.reading(im, (372, 70, 780, 110), "Compare With"))
    proof.press("m", "a", "i", "n", "Return")
    compares("main")
    proof.shot("base-main")
    proof.press("ctrl+z")
    compares("HEAD")


def prove_reading(proof, repo, tile):
    """In a tile of three files: `gone.txt` with one line, the odd one, and an untracked one with one line."""
    new = "zed new.txt"
    odd, last, added = tile.header(ODD, 1), tile.header(new, 1), tile.line(new, 1, 1)
    tile.click(odd)
    proof.press("bracketright")
    proof.shot("next-file", lambda im: {**tile.current(last)(im), **tile.surface(added, ADDED)(im)})
    proof.press("v")
    mark = proof.wait("the board has the mark", lambda: (require(list(tile.viewed() or {}) == [new], tile.viewed()), tile.viewed())[1])
    require(re.fullmatch("[0-9a-f]{16}", mark[new]), f"the Mac app cannot read this mark: {mark}")
    proof.shot("viewed-folds", tile.surface(added, TILE))
    # A file that changes opens again, by itself.
    repo.write(repo.root, new, "untracked, and edited\n")
    proof.shot("edited-opens", tile.surface(added, ADDED))
    require(tile.viewed() == mark, "only the user marks a file")
    repo.write(repo.root, new, repo.tree[new])
    proof.shot("back-folds", tile.surface(added, TILE))
    proof.click(*tile.viewed_box(new))
    # The box's tip has a shadow, which would lie on the line.
    proof.move(tuple(map(round, tile.spot(last))))
    proof.wait("the mark is gone", lambda: require(tile.viewed() is None, tile.viewed()))
    proof.shot("unmarked-opens", tile.surface(added, ADDED))

    proof.press("Left")
    proof.shot("folded-by-key", tile.surface(added, TILE))
    proof.press("Right")
    proof.shot("unfolded-by-key", tile.surface(added, ADDED))

    # With `zed` in the filter the list has one file, and its lines come right after.
    alone = LISTED + FILE + HUNK + LINE / 2, False
    before = proof.objects().keys()
    proof.press("slash", "z", "e", "d")
    proof.shot("filtered", tile.surface(alone, ADDED))
    unchanged_objects(proof, before)
    proof.press("Escape")
    proof.shot("unfiltered", tile.surface(added, ADDED))

    # The number of a line opens the code there.
    line = tile.line(ODD, 1, 4)
    proof.click(*tile.number(line))

    def opened():
        code = [object for id, object in proof.objects().items() if id not in before]
        require([object["type"] for object in code] == ["code"], f"no code tile: {code}")
        require(code[0]["props"]["path"] == os.path.realpath(repo.root / ODD), code[0]["props"])
        require(code[0]["props"]["range"]["start"] == 3, code[0]["props"])
        return code[0]["id"]

    proof.call("object.delete", id=proof.wait("a number opens its line", opened))
    proof.press("Escape")
    proof.home()


@contextmanager
def held(proof, command, begin=lambda: None):
    """Has the viewer's git wait with `command`, which `begin` may bring about, until what follows is done."""
    hold, waits = (proof.box.scratch / f"{word}-{command}" for word in ("hold", "waits"))
    waits.unlink(missing_ok=True)
    hold.touch()
    try:
        begin()
        proof.wait(f"git waits with {command}", lambda: require(waits.exists(), "not yet"))
        yield
    finally:
        hold.unlink()


def prove_stale(proof, repo, tile, label):
    first = tile.header("alpha.txt", 1)
    tile.click(first)
    proof.shot(f"{label}-before-stale", lambda im: {**tile.offers(first)(im), **tile.current(first)(im)})
    changed = numbered(*EDITS, extra=[(12, "an agent's line")])
    # The viewer does not see that the file changed until git refuses, and then reads it again itself.
    with held(proof, "for-each-ref"):
        repo.write(repo.root, "alpha.txt", changed)
        proof.press("s")
        proof.shot(f"{label}-stale-asked", tile.says(first, "Staging"))
    proof.shot(f"{label}-stale-refused", notice(proof, "File changed. Reloaded."))
    repo.check(proof, f"{label}_stale", tree={"alpha.txt": changed})
    # The tile read the file again: the same key now stages what shows.
    proof.shot(f"{label}-reloaded", tile.offers(first))
    proof.press("s")
    both = numbered(5, extra=[(12, "an agent's line")])
    repo.check(proof, f"{label}_stage_after_reload", index={"alpha.txt": both})
    proof.press("ctrl+z")
    proof.shot(f"{label}-said-undone", notice(proof, "Undone."))
    repo.check(proof, f"{label}_undo_after_reload", index={"alpha.txt": numbered()})
    proof.shot(f"{label}-undone-after-reload", tile.unstaged(first))

    # Staging is undone after the file has gone on.
    tile.click(first)
    proof.press("s")
    proof.shot(f"{label}-staged-before-edit", notice(proof, "Staged."))
    repo.check(proof, f"{label}_stage_before_edit", index={"alpha.txt": both})
    edited = changed + "edited on\n"
    repo.write(repo.root, "alpha.txt", edited)
    proof.press("ctrl+z")
    proof.shot(f"{label}-undone-after-edit", notice(proof, "Undone."))
    repo.check(proof, f"{label}_undo_stage_after_edit", index={"alpha.txt": numbered()}, tree={"alpha.txt": edited})

    # The undo of a discard over newer work is refused, then gone past, and still there for later, after the
    # undo of an older stage in the same file.
    tile.click(tile.header("alpha.txt", 2), 1)
    proof.shot(f"{label}-staged-older", notice(proof, "Staged."))
    repo.check(proof, f"{label}_stage_older", index={"alpha.txt": numbered(30)})
    tile.click(first)
    proof.press("r")
    proof.shot(f"{label}-asked-before-newer", tile.offers(first, asked=True))
    proof.press("ctrl+BackSpace")
    proof.shot(f"{label}-discarded-before-newer", notice(proof, "Discarded."))
    left = numbered(30, 55) + "edited on\n"
    repo.check(proof, f"{label}_discard_before_newer", tree={"alpha.txt": left})
    newer = left + "newer\n"
    repo.write(repo.root, "alpha.txt", newer)
    proof.press("ctrl+z")
    proof.shot(f"{label}-undo-refused", notice(proof, "File changed."))
    repo.check(proof, f"{label}_undo_refused", tree={"alpha.txt": newer})
    proof.press("ctrl+z")
    proof.shot(f"{label}-undo-went-past", notice(proof, "Undone."))
    repo.check(proof, f"{label}_undo_goes_past", index={"alpha.txt": numbered()})
    repo.write(repo.root, "alpha.txt", left)
    proof.press("ctrl+z")
    repo.check(proof, f"{label}_undo_tried_later", tree={"alpha.txt": edited})


def prove_ssh(proof, repo, tile, others, calls):
    runs = lambda: len(re.findall(r" easl [0-9a-f]{32} (?:stage|unstage|discard|undo) ", calls.read_text()))
    first, new = tile.header("alpha.txt", 1), others.header("zed new.txt")
    before = runs()
    tile.hover(first, "ssh-hover")
    tile.click(first)
    proof.press("s")
    repo.check(proof, "ssh_stage", index={"alpha.txt": numbered(5)})
    proof.shot("ssh-staged", tile.says(first, "staged", "Unstage"))
    proof.press("u")
    repo.check(proof, "ssh_unstage", index={"alpha.txt": numbered()})
    proof.shot("ssh-unstaged", tile.says(first, "Stage"))
    proof.press("r")
    proof.shot("ssh-asked", tile.offers(first, asked=True))
    proof.press("ctrl+BackSpace")
    proof.shot("ssh-discarded", notice(proof, "Discarded."))
    repo.check(proof, "ssh_discard", tree={"alpha.txt": numbered(30, 55)})
    proof.press("ctrl+z")
    proof.shot("ssh-undone", notice(proof, "Undone."))
    repo.check(proof, "ssh_undo", tree={"alpha.txt": numbered(*EDITS)})
    others.hover(new, "ssh-hover-file")
    others.click(new, 1)
    repo.check(proof, "ssh_stage_untracked", index={"zed new.txt": TREE["zed new.txt"]})
    proof.shot("ssh-staged-untracked", others.says(new, "Unstage"))
    others.click(new, 1)
    repo.check(proof, "ssh_unstage_untracked", index={"zed new.txt": None})
    require(runs() - before == 6, f"expected 6 actions over ssh, counted {runs() - before}")
    prove_stale(proof, repo, tile, "ssh")


def journey(box, viewer, easld, receipt, save, *, zmx):
    receipt["executables"] = {key: sha256(path) for key, path in (("viewer", viewer), ("easld", easld), ("zmx", zmx))}
    for key in ("PATH", "LD_LIBRARY_PATH", "TESSDATA_PREFIX", "EASL_CAPTURE_VIEWER_LIB_DIR"):
        if key in os.environ:
            box.env[key] = os.environ[key]
    for key in ("CACHE", "CONFIG", "STATE"):
        box.env[f"XDG_{key}_HOME"] = str(box.home / f"xdg-{key.lower()}")
    os.environ.clear()
    os.environ.update(box.env)
    config, bin_dir = box.home / "desktop-config", box.home / ".local/bin"
    config_dir(config)
    bin_dir.mkdir(parents=True)
    (bin_dir / "zmx").symlink_to(zmx)
    with owned_terminal_board(box, easld, receipt["private_terminal"], save, zmx=zmx) as host, ExitStack() as stack:
        _, endpoint, board, namespace, _ = host
        display, env = software_display(box, stack, screen=(1280, 910))
        # Only a look at whether files changed lists the refs, and only a Stage or Unstage updates the index.
        shims = box.scratch / "shims"
        shims.mkdir()
        (shims / "git").write_text(f"""#!/bin/sh
at={shlex.quote(str(box.scratch))}
for word in for-each-ref update-index; do
  case " $* " in *" $word "*) while [ -e "$at/hold-$word" ]; do : > "$at/waits-$word"; sleep .05; done;; esac
done
exec {shlex.quote(shutil.which("git", path=env["PATH"]))} "$@"
""")
        (shims / "git").chmod(0o700)
        env = dict(env, PATH=f"{shims}{os.pathsep}{bin_dir}{os.pathsep}{env['PATH']}", ZMX_DIR=str(namespace), EASL_DESKTOP_CONFIG_DIR=str(config))
        proof = m12.Replay(box, endpoint, board, None, receipt, save)
        proof.steps = receipt["steps"]

        @contextmanager
        def launch(name, *link, env=env):
            with box.child(name, viewer, *link, "--board", proof.board, "--no-recent", env=env) as (proc, proof.log):
                proof.window = Window(box, display, proc)
                until("live board ready", proc, lambda: require("board.get loaded " in proof.log.read_text(), "board not loaded"))
                proof.resize_for_drawing()
                # Room for the tiles above the Prompt at 100%, where OCR reads their small text.
                proof.taller(30)
                proof.home()
                yield
                proof.window.quit()

        def review(name):
            repo = Repo(box, box.scratch / name)
            proof.board = rpc(endpoint, "board.open", root=str(repo.root))["board"]
            return repo, Tile(proof, repo, 0, "alpha.txt"), Tile(proof, repo, 584, *(path for path in TREE if path != "alpha.txt"))

        repo, tile, others = review("local")
        with launch("changes-local", "--socket", endpoint):
            prove_keys(proof, repo, tile)
            prove_buttons(proof, repo, tile, others)
            prove_quick(proof, repo, others)
            prove_lines(proof, repo, tile)
            prove_base(proof, others)
            prove_reading(proof, repo, others)
            prove_stale(proof, repo, tile, "local")
            proof.press("Escape", "Escape")
            proof.move((6, 125))
            proof.home()
            # The last notice ends by itself, which draws once.
            time.sleep(5)
            receipt["cases"]["idle"] = m14.idle(proof)

        remote, calls = box.scratch / "remote", box.scratch / "ssh-calls"
        (remote / ".local/state/easl").mkdir(parents=True)
        (remote / ".local/state/easl/easl.sock").symlink_to(endpoint)
        ssh_bin = box.scratch / "ssh-bin"
        ssh_bin.mkdir()
        (ssh_bin / "ssh").write_text(m14.FAKE_SSH.format(calls=shlex.quote(str(calls)), home=shlex.quote(str(remote))))
        (ssh_bin / "ssh").chmod(0o700)
        repo, tile, others = review("over-ssh")
        with launch("changes-ssh", "--ssh", m14.TARGET, env=dict(env, PATH=f"{ssh_bin}{os.pathsep}{env['PATH']}")):
            prove_ssh(proof, repo, tile, others, calls)

        # A diff near the preview's limit. The viewer's git takes a second for each diff of it, so an input that
        # waited for git would take as long.
        repo, _, _ = review("large")
        Tile(proof, repo, 1168)
        for n in range(12):
            repo.write(repo.root, f"big{n:02}.txt", "".join(f"new line {i} of {n}\n" for i in range(3000)))
        slow, diffs = box.scratch / "slow-bin", box.scratch / "slow-diffs"
        slow.mkdir()
        diffs.touch()
        (slow / "git").write_text(f"""#!/bin/sh
case " $* " in *" diff "*) echo began >> {shlex.quote(str(diffs))}; sleep 1; echo ended >> {shlex.quote(str(diffs))};; esac
exec {shlex.quote(shutil.which("git", path=env["PATH"]))} "$@"
""")
        (slow / "git").chmod(0o700)
        with launch("changes-large", "--socket", endpoint, env=dict(env, PATH=f"{slow}{os.pathsep}{env['PATH']}")):
            proof.wait("git reads the diff", lambda: require("began" in diffs.read_text(), "no diff yet"))
            before = diffs.read_text().count("ended")
            receipt["cases"]["latency_large_diff"] = case = m14.latency(proof, "large diff", inputs=40)
            case["diffs_ended_meanwhile"] = diffs.read_text().count("ended") - before
            require(case["diffs_ended_meanwhile"], f"git was not reading during the inputs: {case}")
            # Whole times say as much about a busy host, so the receipt has them and the main thread's own is held to.
            require(case["main_thread_ran_max_ms"] < m14.STALL_MS, f"the main thread was busy too long: {case}")
            require(case["max_ms"] < 1000, f"an input waited as long as git: {case}")
        shutil.copyfile(calls, box.out / "ssh-calls.txt")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("viewer", "easld", "zmx", "out", "scratch-parent"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.set_defaults(terminal=False, terminal_regressions=False, notes_only=False, changes_only=False,
                        browser_only=False)
    args = parser.parse_args()
    for name in ("viewer", "easld", "zmx", "out", "scratch_parent"):
        if not getattr(args, name).is_absolute():
            parser.error(f"--{name.replace('_', '-')} must be absolute")
    for signum in SIGNALS:
        signal.signal(signum, interrupts.handle)
    try:
        isolate()
        record(args, lambda *call: journey(*call, zmx=args.zmx.resolve(strict=True)),
               "changes tile actions on private X11", dict(ok=False, frames={}, cases={}, steps={}, private_terminal={}),
               "receipt.json")
    finally:
        interrupts.commit()


if __name__ == "__main__":
    main()
