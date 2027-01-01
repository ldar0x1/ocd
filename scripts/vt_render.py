"""Minimal VT screen renderer: replays a `script` capture and prints the final screen.

`render(raw, cols, rows)` renders a whole capture; `Screen(cols, rows)` renders incrementally (`feed()` new
output as it arrives, `text()` for the current screen), which keeps polling a long-running TUI cheap. `style(row, col)`
is the (foreground, background, attributes) the cell was written with.
"""
import re
import sys
import unicodedata

CSI = re.compile(r"\x1b\[([?>=]?)([0-9;:]*)([ -/]*)([@-~])")
# A complete escape sequence starting at an ESC (used to hold back a sequence split across feeds).
COMPLETE = re.compile(r"\x1b(\[[?>=]?[0-9;:]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[^\[\]])")


# (foreground, background, sorted attribute codes) of an unstyled cell.
PLAIN = (None, None, ())


def apply_sgr(style, nums):
    """The style after one `m` sequence: colours as `(r, g, b)` or a palette index, attributes by their SGR code."""
    fg, bg, attrs = style
    attrs = set(attrs)
    i = 0
    nums = nums or [0]
    while i < len(nums):
        n = nums[i]
        if n == 0:
            fg, bg, attrs = None, None, set()
        elif n in (38, 48):
            if nums[i + 1:i + 2] == [2]:
                color, i = tuple(nums[i + 2:i + 5]), i + 4
            else:
                color, i = (nums[i + 2] if len(nums) > i + 2 else None), i + 2
            fg, bg = (color, bg) if n == 38 else (fg, color)
        elif n == 39:
            fg = None
        elif n == 49:
            bg = None
        elif 30 <= n <= 37 or 90 <= n <= 97:
            fg = n - 30 if n < 90 else n - 82
        elif 40 <= n <= 47 or 100 <= n <= 107:
            bg = n - 40 if n < 100 else n - 92
        elif 1 <= n <= 9:
            attrs.add(n)
        elif n == 22:
            attrs -= {1, 2}
        elif 23 <= n <= 29:
            attrs.discard(n - 20)
        i += 1
    return (fg, bg, tuple(sorted(attrs)))


def width(ch):
    if unicodedata.combining(ch):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in "WF" else 1


class Screen:
    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.screen = [[" "] * cols for _ in range(rows)]
        self.styles = [[PLAIN] * cols for _ in range(rows)]
        self.sgr = PLAIN
        self.r = self.c = 0
        self.pending = ""

    def style(self, row, col):
        return self.styles[row][col]

    def feed(self, raw, final=False):
        """Apply `raw`; an escape sequence cut off at the end waits for the next feed unless `final`."""
        raw = self.pending + raw
        self.pending = ""
        if not final:
            esc = raw.rfind("\x1b")
            if esc != -1 and not COMPLETE.match(raw, esc):
                raw, self.pending = raw[:esc], raw[esc:]
        self._apply(raw)
        return self

    def _apply(self, raw):
        cols, rows = self.cols, self.rows
        screen, r, c = self.screen, self.r, self.c
        i = 0
        n = len(raw)
        while i < n:
            ch = raw[i]
            if ch == "\x1b":
                m = CSI.match(raw, i)
                if m:
                    priv, params, _, final = m.groups()
                    nums = [int(p) if p.isdigit() else 0 for p in params.replace(":", ";").split(";")] if params else []
                    a = nums[0] if nums else 0
                    if final == "m" and not priv:
                        self.sgr = apply_sgr(self.sgr, nums)
                    elif final == "H" or final == "f":
                        r = max(0, min(rows - 1, (nums[0] if nums and nums[0] else 1) - 1))
                        c = max(0, min(cols - 1, (nums[1] if len(nums) > 1 and nums[1] else 1) - 1))
                    elif final == "A": r = max(0, r - (a or 1))
                    elif final == "B": r = min(rows - 1, r + (a or 1))
                    elif final == "C": c = min(cols - 1, c + (a or 1))
                    elif final == "D": c = max(0, c - (a or 1))
                    elif final == "G": c = max(0, min(cols - 1, (a or 1) - 1))
                    elif final == "d": r = max(0, min(rows - 1, (a or 1) - 1))
                    elif final == "K":
                        if a == 0: screen[r][c:] = [" "] * (cols - c)
                        elif a == 1: screen[r][: c + 1] = [" "] * (c + 1)
                        else: screen[r] = [" "] * cols
                    elif final == "J":
                        if a == 2 or a == 3: screen[:] = [[" "] * cols for _ in range(rows)]
                        elif a == 0:
                            screen[r][c:] = [" "] * (cols - c)
                            for k in range(r + 1, rows): screen[k] = [" "] * cols
                    elif final == "X": screen[r][c:c + (a or 1)] = [" "] * min(a or 1, cols - c)
                    elif final in "hl" and priv == "?" and 1049 in nums:
                        screen[:] = [[" "] * cols for _ in range(rows)]
                    i = m.end()
                    continue
                if raw.startswith("\x1b]", i):
                    end = raw.find("\x07", i)
                    st = raw.find("\x1b\\", i)
                    ends = [e for e in (end, st) if e != -1]
                    i = (min(ends) + (1 if min(ends) == end else 2)) if ends else n
                    continue
                i += 2
                continue
            if ch == "\r": c = 0
            elif ch == "\n":
                if r == rows - 1:  # scroll up (inline UIs such as `ocd mini` print into scrollback)
                    screen.pop(0)
                    screen.append([" "] * cols)
                else:
                    r += 1
            elif ch == "\b": c = max(0, c - 1)
            elif ch >= " ":
                w = width(ch)
                if w and c < cols:
                    screen[r][c] = ch
                    self.styles[r][c] = self.sgr
                    if w == 2 and c + 1 < cols: screen[r][c + 1] = ""
                    c = min(cols - 1, c + w) if c + w < cols else cols - 1
            i += 1
        self.r, self.c = r, c

    def text(self):
        return "\n".join("".join(row).rstrip() for row in self.screen)


def render(raw, cols, rows):
    return Screen(cols, rows).feed(raw, final=True).text()


if __name__ == "__main__":
    data = open(sys.argv[1], "rb").read().decode("utf-8", "replace")
    start = data.find("\n") + 1  # skip "Script started" header
    end = data.rfind("Script done")
    print(render(data[start:end if end > 0 else len(data)], int(sys.argv[2]), int(sys.argv[3])))
