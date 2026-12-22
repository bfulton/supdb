#!/usr/bin/env python3
"""The rows CI measured for the changes since merged, taken into the series.

    python3 scripts/hosted_rows.py                 # the merged requests' rows
    python3 scripts/hosted_rows.py RUN [RUN ...]   # the rows of these runs
    python3 scripts/hosted_rows.py --self-test
        [--repo OWNER/NAME] [--runs runs]

`main.yml` runs on main after each merge, and each leg of its `perf-record` job
publishes the row it took as the artifact `perf-record-<runner>`. Its rows
belong in `runs/quick/`, and nothing puts them
there: the next request's first commit does, with this script and the
figures redrawn (`sh scripts/figures.sh`).

With no run named, the requests merged into main are read newest first, each
for the last green run of `main.yml` at its merge, or, where it merged before
that workflow was, of `ci` at its head commit (`quick-row-<runner>`), and the reading
stops at
the first request the series already holds a row of: that one and every one
before it were read when their rows were taken. A run named is read whatever
its request.

A row that was read and is not to be history is named in `runs/left-out.txt`,
one a line with why, so that it is decided once: this script takes no row
named there, and counts its request as read.

A row is taken as the file the run wrote, under the name its own time and
commit give it, and only if:

  the run ended green, and was started on a branch or by a tag: a run on a
    pull request measures a merge commit nothing keeps;
  the artifact holds no `partial`, which a run of some arms leaves beside
    its row (`scripts/check.sh perf_full`): that row is a look;
  the row is of the quick scale and of the run's head commit, and none of
    its passes was killed;
  `runs/quick/` holds no file of that name, or holds these bytes already;
  `runs/left-out.txt` does not name it.

Anything else under a row's name is refused, exit 1, with nothing more
written: a row of another commit, a file of the row's name with other bytes.
What the series is to make of a row is read before it is committed
(`bench gate FILE --runs runs`; `CLAUDE.md`, "A red gate reads its own
control first"): a row from a disturbed machine is not history.

GitHub is read through `gh api`, as the caller's own account.
"""

import argparse
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import zipfile

REPO = "bfulton/supdb"
# The second is the name under `ci`, before `main.yml`.
ARTIFACTS = ("perf-record-", "quick-row-")
ROW = re.compile(r"quick/(\d{8}T\d{6}Z-[0-9a-f]{7}\.json)")
# A quick row is under a megabyte; a member far past that is no row.
LARGEST = 64 << 20
# The requests read for one that the series holds a row of.
REQUESTS = 30
# The rows read and left out of the series, under the runs directory.
LEFT_OUT = "left-out.txt"


class Refused(Exception):
    """A row that may not go into the series as it stands."""


class Hub:
    """GitHub, through `gh api`."""

    def __init__(self, repo):
        self.repo = repo

    def _gh(self, path):
        p = subprocess.run(
            ["gh", "api", f"repos/{self.repo}/{path}"], capture_output=True
        )
        if p.returncode != 0:
            raise Refused(
                f"`gh api repos/{self.repo}/{path}` failed: "
                f"{p.stderr.decode(errors='replace').strip()}"
            )
        return p.stdout

    def json(self, path):
        return json.loads(self._gh(path))

    def blob(self, path):
        return self._gh(path)


def merged(hub):
    """The requests merged into main, newest first."""
    pulls = hub.json(
        f"pulls?state=closed&base=main&sort=updated&direction=desc&per_page={REQUESTS}"
    )
    done = [p for p in pulls if p.get("merged_at")]
    return sorted(done, key=lambda p: p["merged_at"], reverse=True)


def green_run(hub, sha, workflow):
    """The last green run of a workflow at a commit that a branch or a tag started."""
    runs = hub.json(
        f"actions/workflows/{workflow}/runs?head_sha={sha}&status=success&per_page=50"
    )["workflow_runs"]
    ours = [
        r
        for r in runs
        if r["head_sha"] == sha
        and r["conclusion"] == "success"
        and r["event"] != "pull_request"
    ]
    return max(ours, key=lambda r: r["run_started_at"], default=None)


def left_out(runs):
    """{file name: why} for the rows read and left out of the series."""
    path = os.path.join(runs, LEFT_OUT)
    out = {}
    if not os.path.exists(path):
        return out
    with open(path) as f:
        for n, line in enumerate(f, 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            name, _, why = line.partition(" ")
            if not ROW.fullmatch(f"quick/{name}") or not why.strip():
                raise Refused(f"{path} line {n}: not a row's file name and why: {line}")
            out[name] = why.strip()
    return out


def held(runs, sha):
    """Whether the series holds a quick row of the commit, or left one out."""
    if any(name.endswith(f"-{sha[:7]}.json") for name in left_out(runs)):
        return True
    d = os.path.join(runs, "quick")
    if not os.path.isdir(d):
        return False
    for name in sorted(os.listdir(d)):
        if name.endswith(f"-{sha[:7]}.json"):
            with open(os.path.join(d, name)) as f:
                if json.load(f).get("sha") == sha:
                    return True
    return False


def rows_of(hub, run):
    """(artifact, file name, bytes, row) for each row a green run published."""
    if run["conclusion"] != "success":
        raise Refused(
            f"run {run['id']} ended {run['conclusion']}: a row is taken from a green run"
        )
    if run["event"] == "pull_request":
        raise Refused(
            f"run {run['id']} ran on a pull request: its rows are of a merge commit nothing keeps"
        )
    sha = run["head_sha"]
    out, notes = [], []
    arts = hub.json(f"actions/runs/{run['id']}/artifacts?per_page=100")["artifacts"]
    for a in sorted(arts, key=lambda a: a["name"]):
        name = a["name"]
        if not name.startswith(ARTIFACTS):
            continue
        if a.get("expired"):
            notes.append(f"{name}: expired, and its row with it")
            continue
        z = zipfile.ZipFile(io.BytesIO(hub.blob(f"actions/artifacts/{a['id']}/zip")))
        members = {i.filename: i for i in z.infolist()}
        if "partial" in members:
            notes.append(f"{name}: a run of some arms, so a look and not a row")
            continue
        found = 0
        for member, info in sorted(members.items()):
            m = ROW.fullmatch(member)
            if not m:
                continue
            found += 1
            if info.file_size > LARGEST:
                raise Refused(f"{name}: {member} is {info.file_size} bytes, no row")
            data = z.read(member)
            row = json.loads(data)
            want = f"{row.get('utc')}-{str(row.get('sha'))[:7]}.json"
            if m.group(1) != want:
                raise Refused(f"{name}: {member} says it is {want}")
            if row.get("sha") != sha:
                raise Refused(
                    f"{name}: {member} is a row of {row.get('sha')}, and the run's head is {sha}"
                )
            if row.get("scale") != "quick":
                raise Refused(f"{name}: {member} is of scale {row.get('scale')}")
            if row.get("killed"):
                raise Refused(f"{name}: {member} holds a kill, and is no row of the series")
            out.append((name, m.group(1), data, row))
        if found == 0:
            notes.append(f"{name}: no row in it")
    return out, notes


def take(runs, rows):
    """Write the rows the series lacks; the names written and those it held."""
    d = os.path.join(runs, "quick")
    new, had = [], []
    # Every refusal before the first write.
    for _, name, data, _ in rows:
        path = os.path.join(d, name)
        if os.path.exists(path):
            with open(path, "rb") as f:
                if f.read() != data:
                    raise Refused(
                        f"{path} is in the series with other bytes than the run's row"
                    )
            had.append(name)
        elif name in new:
            raise Refused(f"two rows of one run are named {name}")
        else:
            new.append(name)
    os.makedirs(d, exist_ok=True)
    for _, name, data, _ in rows:
        if name in new:
            with open(os.path.join(d, name), "wb") as f:
                f.write(data)
    return new, had


def describe(artifact, name, row):
    m = row.get("machine", {})
    return (
        f"  {name}  {re.sub('^(' + '|'.join(ARTIFACTS) + ')', '', artifact)}: {m.get('arch')}, "
        f"{m.get('cpu_model')}, {m.get('cpus')} cores"
    )


def bank(hub, runs, named, say=print):
    """The whole of it. Returns the names written."""
    picked = []
    if named:
        for rid in named:
            picked.append((f"run {rid}", hub.json(f"actions/runs/{rid}")))
    else:
        none = []
        for p in merged(hub):
            sha = p["head"]["sha"]
            tag = f"#{p['number']} ({sha[:7]})"
            merge = p.get("merge_commit_sha")
            if held(runs, sha) or (merge and held(runs, merge)):
                say(f"{tag}: its rows are in the series; nothing merged before it is read")
                break
            run = merge and green_run(hub, merge, "main.yml")
            run = run or green_run(hub, sha, "ci.yml")
            if run is None:
                none.append(f"#{p['number']}")
                continue
            picked.append((f"{tag}, run {run['id']}", run))
        if none:
            say(
                "no green run of main.yml at the merge, or of ci at the head, of: "
                + ", ".join(none)
            )
    rows = []
    out = left_out(runs)
    for tag, run in picked:
        got, notes = rows_of(hub, run)
        say(f"{tag}: {len(got)} row{'' if len(got) == 1 else 's'}")
        for a, name, _, row in got:
            say(describe(a, name, row))
            if name in out:
                say(f"    left out ({LEFT_OUT}): {out[name]}")
        for n in notes:
            say(f"  {n}")
        rows.extend(r for r in got if r[1] not in out)
    new, had = take(runs, rows)
    for name in had:
        say(f"  {name}: in the series already")
    if new:
        say(f"{len(new)} row{'' if len(new) == 1 else 's'} written under {runs}/quick/.")
        say("Read each against the series, redraw the figures, and commit both:")
        for name in new:
            say(f'  "$(sh scripts/target.sh)/release/bench" gate runs/quick/{name} --runs runs')
        say("  sh scripts/figures.sh")
        say(f"A row that is not to be history is removed and named in runs/{LEFT_OUT}, with why.")
    else:
        say("no row the series lacks")
    return new


# ---- the self-test ----


class Fake:
    """GitHub as a table of answers, and a record of what was asked."""

    def __init__(self, pulls, runs, artifacts, zips):
        self.pulls, self.runs, self.artifacts, self.zips = pulls, runs, artifacts, zips
        self.asked = []

    def json(self, path):
        self.asked.append(path)
        if path.startswith("pulls?"):
            return self.pulls
        m = re.fullmatch(r"actions/workflows/(?:ci|main)\.yml/runs\?head_sha=(\w+)&.*", path)
        if m:
            return {"workflow_runs": [r for r in self.runs if r["head_sha"] == m.group(1)]}
        m = re.fullmatch(r"actions/runs/(\d+)/artifacts\?.*", path)
        if m:
            return {"artifacts": self.artifacts.get(int(m.group(1)), [])}
        m = re.fullmatch(r"actions/runs/(\d+)", path)
        if m:
            return next(r for r in self.runs if r["id"] == int(m.group(1)))
        raise AssertionError(path)

    def blob(self, path):
        self.asked.append(path)
        m = re.fullmatch(r"actions/artifacts/(\d+)/zip", path)
        return self.zips[int(m.group(1))]


def _row(utc, sha, **more):
    return dict(
        {
            "utc": utc,
            "sha": sha,
            "scale": "quick",
            "machine": {"arch": "x86_64", "cpu_model": "a cpu", "cpus": 4},
        },
        **more,
    )


def _zip(members):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w") as z:
        for name, data in members.items():
            z.writestr(name, data)
    return b.getvalue()


def _row_zip(row, name=None, **others):
    name = name or f"quick/{row['utc']}-{row['sha'][:7]}.json"
    members = {name: json.dumps(row), "figures/a.svg": "<svg/>"}
    members.update(others)
    return _zip(members)


def _run(rid, sha, event="workflow_dispatch", conclusion="success", at="2026-01-02T00:00:00Z"):
    return {
        "id": rid,
        "head_sha": sha,
        "event": event,
        "conclusion": conclusion,
        "run_started_at": at,
    }


def _pull(number, sha, merged_at):
    return {"number": number, "merged_at": merged_at, "head": {"sha": sha}}


def self_test():
    a, b, c, d = "a" * 40, "b" * 40, "c" * 40, "d" * 40
    x86 = _row("20260102T000000Z", a)
    arm = _row("20260102T000100Z", a)
    mac = _row("20260102T000200Z", a)
    old = _row("20260101T000000Z", b)

    def world():
        pulls = [
            # Closed and never merged: no request of main's.
            _pull(9, d, None),
            _pull(8, a, "2026-01-03T00:00:00Z"),
            _pull(7, b, "2026-01-02T00:00:00Z"),
            _pull(6, c, "2026-01-01T00:00:00Z"),
        ]
        runs = [
            # The run a pull request started at the same head: not taken.
            _run(79, a, event="pull_request", at="2026-01-02T09:00:00Z"),
            # A red run after the green one: not taken.
            _run(81, a, conclusion="failure", at="2026-01-02T08:00:00Z"),
            _run(80, a, at="2026-01-02T01:00:00Z"),
            # An earlier green run at the same head: the last one is the
            # measurement.
            _run(78, a, at="2026-01-01T12:00:00Z"),
            _run(70, b),
            _run(60, c),
        ]
        artifacts = {
            80: [
                {"id": 1, "name": "perf-record-ubuntu-24.04"},
                {"id": 2, "name": "perf-record-ubuntu-24.04-arm"},
                {"id": 3, "name": "perf-record-macos-latest"},
                {"id": 4, "name": "something-else"},
            ],
            79: [{"id": 5, "name": "perf-record-ubuntu-24.04"}],
            78: [{"id": 7, "name": "quick-row-ubuntu-24.04"}],
            60: [{"id": 6, "name": "perf-record-ubuntu-24.04"}],
        }
        zips = {
            1: _row_zip(x86),
            2: _row_zip(arm),
            3: _row_zip(mac),
            4: _zip({"quick/20260102T000300Z-aaaaaaa.json": "{}"}),
            5: _row_zip(_row("20260102T090000Z", d)),
            6: _row_zip(_row("20260101T000000Z", c)),
            7: _row_zip(_row("20260101T120000Z", a)),
        }
        return Fake(pulls, runs, artifacts, zips)

    def series(root, rows):
        d_ = os.path.join(root, "quick")
        os.makedirs(d_)
        for r in rows:
            with open(os.path.join(d_, f"{r['utc']}-{r['sha'][:7]}.json"), "w") as f:
                json.dump(r, f)
        return root

    def names(root):
        return sorted(os.listdir(os.path.join(root, "quick")))

    def refused(hub, root, named, word):
        before = names(root)
        try:
            bank(hub, root, named, say=lambda _: None)
        except Refused as e:
            assert word in str(e), (word, str(e))
            assert names(root) == before, "a refusal wrote nothing"
            return
        raise AssertionError(f"not refused: {word}")

    with tempfile.TemporaryDirectory() as t:
        # The merged requests: #8's three rows, and the reading stops at #7,
        # whose row the series holds, so #6 is never asked about.
        root = series(os.path.join(t, "one"), [old])
        hub = world()
        said = []
        new = bank(hub, root, [], say=said.append)
        assert sorted(new) == [
            "20260102T000000Z-aaaaaaa.json",
            "20260102T000100Z-aaaaaaa.json",
            "20260102T000200Z-aaaaaaa.json",
        ], new
        assert names(root) == ["20260101T000000Z-bbbbbbb.json"] + sorted(new)
        with open(os.path.join(root, "quick", "20260102T000000Z-aaaaaaa.json"), "rb") as f:
            assert f.read() == json.dumps(x86).encode(), "the row is the run's bytes"
        assert not any("=" + c in p or "/60" in p for p in hub.asked), hub.asked
        assert not any("artifacts/5/" in p or "artifacts/4/" in p for p in hub.asked)
        assert any("#7" in s and "in the series" in s for s in said), said
        # Asked again, nothing is new, and nothing is asked of #8's run.
        hub = world()
        assert bank(hub, root, [], say=lambda _: None) == []
        assert not any(p.startswith("actions/") for p in hub.asked), hub.asked

        # A request with no green run a branch started is passed over, and
        # the one before it read.
        root = series(os.path.join(t, "two"), [])
        hub = world()
        hub.runs = [r for r in hub.runs if r["id"] not in (80, 78, 70)]
        said = []
        assert bank(hub, root, [], say=said.append) == ["20260101T000000Z-ccccccc.json"]
        assert any("#8" in s and "no green run" in s for s in said), said

        # A run of `main.yml` at the request's merge is the measurement, before
        # any of `ci` at its head.
        root = series(os.path.join(t, "full"), [old])
        hub = world()
        m = "f" * 40
        hub.pulls[1]["merge_commit_sha"] = m
        hub.runs.append(_run(90, m))
        hub.artifacts[90] = [{"id": 9, "name": "perf-record-ubuntu-24.04"}]
        hub.zips[9] = _row_zip(_row("20260104T000000Z", m))
        assert bank(hub, root, [], say=lambda _: None) == ["20260104T000000Z-fffffff.json"]
        assert bank(hub, root, [], say=lambda _: None) == []

        # A run named: its rows whatever its request; the row the series
        # holds is left as it is.
        root = series(os.path.join(t, "three"), [x86])
        assert sorted(bank(world(), root, ["80"], say=lambda _: None)) == [
            "20260102T000100Z-aaaaaaa.json",
            "20260102T000200Z-aaaaaaa.json",
        ]

        # A run of some arms is a look; an expired artifact holds nothing.
        root = series(os.path.join(t, "four"), [])
        hub = world()
        hub.zips[2] = _row_zip(arm, partial="supdb,lmdb\n")
        hub.artifacts[80][2]["expired"] = True
        said = []
        assert bank(hub, root, ["80"], say=said.append) == ["20260102T000000Z-aaaaaaa.json"]
        assert any("a look" in s for s in said) and any("expired" in s for s in said), said

        # A row left out is decided once: it is not taken again, the other
        # rows of its run are, and a request whose only trace in the series
        # is a row left out is still one that was read.
        root = series(os.path.join(t, "seven"), [])
        with open(os.path.join(root, LEFT_OUT), "w") as f:
            f.write("# why a row is not history\n\n")
            f.write("20260102T000100Z-aaaaaaa.json  its floors dipped and its comparators stood\n")
        said = []
        assert sorted(bank(world(), root, ["80"], say=said.append)) == [
            "20260102T000000Z-aaaaaaa.json",
            "20260102T000200Z-aaaaaaa.json",
        ]
        assert any("left out" in s and "its floors dipped" in s for s in said), said
        root = series(os.path.join(t, "eight"), [])
        with open(os.path.join(root, LEFT_OUT), "w") as f:
            f.write("20260102T000100Z-aaaaaaa.json a disturbed machine\n")
        hub = world()
        assert bank(hub, root, [], say=lambda _: None) == []
        assert not any(p.startswith("actions/") for p in hub.asked), hub.asked
        for bad in ["20260102T000100Z-aaaaaaa.json\n", "the arm row was slow\n"]:
            root = series(os.path.join(t, f"nine{len(bad)}"), [])
            with open(os.path.join(root, LEFT_OUT), "w") as f:
                f.write(bad)
            refused(world(), root, ["80"], "not a row's file name and why")

        # The refusals, each with nothing written.
        root = series(os.path.join(t, "five"), [])
        refused(world(), root, ["81"], "ended failure")
        refused(world(), root, ["79"], "ran on a pull request")
        hub = world()
        hub.zips[3] = _row_zip(_row("20260102T000200Z", "ae" + "a" * 38))
        refused(hub, root, ["80"], "is a row of ae")
        hub = world()
        hub.zips[3] = _row_zip(mac, name="quick/20260102T999999Z-aaaaaaa.json")
        refused(hub, root, ["80"], "says it is 20260102T000200Z-aaaaaaa.json")
        hub = world()
        hub.zips[3] = _row_zip(dict(mac, scale="full"))
        refused(hub, root, ["80"], "is of scale full")
        hub = world()
        hub.zips[3] = _row_zip(dict(mac, killed=[{"arm": "supdb"}]))
        refused(hub, root, ["80"], "holds a kill")
        hub = world()
        hub.zips[3] = _row_zip(x86)
        refused(hub, root, ["80"], "two rows of one run")
        root = series(os.path.join(t, "six"), [dict(mac, rustc="another")])
        refused(world(), root, ["80"], "with other bytes")
        assert names(root) == ["20260102T000200Z-aaaaaaa.json"]
    print("hosted_rows: self-test passed")


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("run", nargs="*", help="a run of main.yml, by its number")
    ap.add_argument("--repo", default=REPO)
    ap.add_argument("--runs", default=os.path.join(here, "..", "runs"))
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return 0
    for r in args.run:
        if not r.isdigit():
            ap.error(f"a run is named by its number: {r}")
    try:
        bank(Hub(args.repo), os.path.normpath(args.runs), args.run)
    except Refused as e:
        print(f"hosted_rows: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
