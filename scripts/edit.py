"""Replace the one occurrence of a text in a module: the red inputs' edits.

    python3 scripts/edit.py FILE OLD NEW

FILE is the module's own file (`src/db.rs`); the text is looked for in it
and in every file under the directory of its name (`src/db/`), where the
module's parts are. Exit 0 with the file that held the text rewritten, 1
where it is not in them exactly once, with nothing written.
"""
import sys
from pathlib import Path


def replace(path, old, new):
    path = Path(path)
    files = [path] + sorted(path.with_suffix("").rglob("*.rs"))
    held = [(f, f.read_text().count(old)) for f in files]
    n = sum(c for _, c in held)
    if n != 1:
        sys.exit(f"{path}: {n} occurrences of the text to replace")
    f = next(f for f, c in held if c)
    f.write_text(f.read_text().replace(old, new))


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    replace(*sys.argv[1:])
