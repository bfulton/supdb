#!/usr/bin/env python3
"""The request that makes a bank branch's commit, for GitHub to make and sign.

    python3 scripts/bank_commit.py REPO BRANCH HEAD HEADLINE BODY_FILE > request.json
    python3 scripts/bank_commit.py --self-test

`bank-row` proposes its rows as one commit on a branch of its own, and the
main line takes only commits that carry a signature, every commit of a pull
request (`scripts/signed.sh`, in the `lists` group). A commit the job makes
with git carries none, since a runner holds no key: the first such branch
read for a pull request failed `lists` on that alone. GitHub signs a commit
it makes itself, through `createCommitOnBranch`, so the job stages the rows
and the figures and sends this request: the branch, the commit the branch
stands at (HEAD, which the request names so that a branch that moved is
refused), the message, and what the index holds against HEAD -- every path
added or changed with its bytes, every path removed.

The mutation writes plain files and nothing else. A staged path of another
kind (an executable, a link, a submodule) is refused here, exit 1, since the
commit GitHub made would hold a different tree from the one staged; the job
holds the commit it gets back to the staged tree and to a signature as well.

The self-test stages every kind of change in a scratch repository, builds
the request, makes a tree from the request and the base alone, and holds it
to the staged tree; then holds that comparison to failing on a request with
a removal dropped, and the refusal to a staged executable.
"""
import base64
import json
import os
import subprocess
import sys
import tempfile

MUTATION = (
    "mutation($input: CreateCommitOnBranchInput!) "
    "{ createCommitOnBranch(input: $input) { commit { oid } } }"
)
PLAIN = "100644"


def git(*args, cwd=None, env=None, stdin=None):
    return subprocess.run(
        ["git", *args], cwd=cwd, env=env, input=stdin, check=True, stdout=subprocess.PIPE
    ).stdout


def staged(cwd=None):
    """What the index holds against HEAD: (additions, deletions)."""
    raw = git("diff", "--cached", "--raw", "--no-renames", "--no-abbrev", "-z", "HEAD", cwd=cwd)
    fields = raw.split(b"\0")
    adds, dels = [], []
    for meta, path in zip(fields[0::2], fields[1::2]):
        # `:<old mode> <new mode> <old oid> <new oid> <status>`
        _, new_mode, _, new_oid, status = meta.decode().lstrip(":").split(" ")
        path = path.decode()
        if status == "D":
            dels.append(path)
        elif status in ("A", "M") and new_mode == PLAIN:
            adds.append((path, git("cat-file", "blob", new_oid, cwd=cwd)))
        else:
            raise SystemExit(
                f"bank_commit: {path} is staged as {status} with mode {new_mode}; "
                "the request can only write and remove plain files"
            )
    return adds, dels


def request(repo, branch, head, headline, body, cwd=None):
    adds, dels = staged(cwd)
    if not adds and not dels:
        raise SystemExit("bank_commit: nothing is staged")
    return {
        "query": MUTATION,
        "variables": {
            "input": {
                "branch": {"repositoryNameWithOwner": repo, "branchName": branch},
                "expectedHeadOid": head,
                "message": {"headline": headline, "body": body},
                "fileChanges": {
                    "additions": [
                        {"path": p, "contents": base64.b64encode(b).decode()} for p, b in adds
                    ],
                    "deletions": [{"path": p} for p in dels],
                },
            }
        },
    }


def tree_of(req, base, cwd):
    """The tree the request describes, made from it and `base` alone."""
    changes = req["variables"]["input"]["fileChanges"]
    with tempfile.TemporaryDirectory() as d:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.join(d, "index"))
        git("read-tree", base, cwd=cwd, env=env)
        for a in changes["additions"]:
            oid = git(
                "hash-object", "-w", "--stdin", cwd=cwd, stdin=base64.b64decode(a["contents"])
            )
            info = f"{PLAIN},{oid.decode().strip()},{a['path']}"
            git("update-index", "--add", "--cacheinfo", info, cwd=cwd, env=env)
        for r in changes["deletions"]:
            git("update-index", "--force-remove", "--", r["path"], cwd=cwd, env=env)
        return git("write-tree", cwd=cwd, env=env).decode().strip()


def self_test():
    with tempfile.TemporaryDirectory() as d:
        ident = ["-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false"]

        def put(path, data):
            full = os.path.join(d, path)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "wb") as f:
                f.write(data)

        git("init", "-q", cwd=d)
        put("rows/kept.json", b"{}\n")
        put("rows/changed.json", b"old\n")
        put("figures/gone.svg", b"<svg/>\n")
        put("figures/latest/moved.svg", b"<svg>moved</svg>\n")
        git("add", "-A", cwd=d)
        git(*ident, "commit", "-q", "-m", "base", cwd=d)
        base = git("rev-parse", "HEAD", cwd=d).decode().strip()

        put("rows/changed.json", b"new\n")
        put("rows/added row.json", bytes(range(256)))  # every byte, and a space in the name
        put("figures/latest/empty.svg", b"")
        put("figures/latest/café.svg".encode().decode(), "café\n".encode())
        os.remove(os.path.join(d, "figures/gone.svg"))
        os.rename(os.path.join(d, "figures/latest/moved.svg"), os.path.join(d, "figures/there.svg"))
        git("add", "-A", cwd=d)
        want = git("write-tree", cwd=d).decode().strip()

        req = request("o/r", "b", base, "h", "body", cwd=d)
        req = json.loads(json.dumps(req))  # as it goes over the wire
        changes = req["variables"]["input"]["fileChanges"]
        got = (len(changes["additions"]), len(changes["deletions"]))
        if got != (5, 2):
            raise SystemExit(f"bank_commit self-test: {got} additions and deletions, not (5, 2)")
        if tree_of(req, base, d) != want:
            raise SystemExit("bank_commit self-test: the request's tree is not the staged tree")

        # The comparison is held to failing: a request with a removal dropped.
        changes["deletions"].pop()
        if tree_of(req, base, d) == want:
            raise SystemExit("bank_commit self-test: a request short of a removal made the staged tree")

        # And the refusal: an executable cannot be said in the request.
        put("rows/run.sh", b"#!/bin/sh\n")
        os.chmod(os.path.join(d, "rows/run.sh"), 0o755)
        git("add", "-A", cwd=d)
        try:
            request("o/r", "b", base, "h", "body", cwd=d)
        except SystemExit as e:
            if "plain files" not in str(e):
                raise
        else:
            raise SystemExit("bank_commit self-test: a staged executable was not refused")
    print("bank_commit self-test: ok")


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    if len(argv) != 5:
        raise SystemExit(__doc__.split("\n\n")[1])
    repo, branch, head, headline, body_file = argv
    with open(body_file, encoding="utf-8") as f:
        body = f.read()
    json.dump(request(repo, branch, head, headline, body), sys.stdout)


if __name__ == "__main__":
    main(sys.argv[1:])
