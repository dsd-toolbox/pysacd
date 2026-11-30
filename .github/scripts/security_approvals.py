#!/usr/bin/env python3
"""security-approvals: commit status for a pull request.

Green at once when the PR touches no path listed in .github/security-paths (read from the base
branch). Otherwise green only when at least two distinct accounts from .github/security-reviewers
(base branch) have an APPROVED review as their latest review, made on the exact head commit.
Reads the PR's file list and reviews through the API; runs no code from the PR."""  # noqa: EXE001
import json
import os
import re
import urllib.request


def read_lines(path):
    try:
        with open(path) as f:
            return [l.split("#", 1)[0].strip() for l in f if l.split("#", 1)[0].strip()]
    except FileNotFoundError:
        return []


def to_regex(pat):
    """gitignore-like: 'dir/' = everything below; no slash = any basename; ** crosses directories."""
    anchored = "/" in pat.rstrip("/")
    dir_only = pat.endswith("/")
    pat = pat.strip("/")
    out, i = "", 0
    while i < len(pat):
        c = pat[i]
        if pat.startswith("**/", i):
            out += "(?:.*/)?"; i += 3; continue
        if pat.startswith("**", i):
            out += ".*"; i += 2; continue
        if c == "*":
            out += "[^/]*"
        elif c == "?":
            out += "[^/]"
        else:
            out += re.escape(c)
        i += 1
    prefix = "" if anchored else "(?:.*/)?"
    return re.compile("^" + prefix + out + ("/.*" if dir_only else "(?:/.*)?") + "$")


def touches(paths, patterns):
    rx = [to_regex(p) for p in patterns]
    return sorted({p for p in paths if any(r.match(p) for r in rx)})


def evaluate(files, reviews, head, author, patterns, reviewers, need=2):
    """-> (state, description). files: paths (incl. old names); reviews: API review objects."""
    hit = touches(files, patterns)
    if not hit:
        return "success", "no security path touched"
    latest = {}
    for r in sorted(reviews, key=lambda r: r.get("submitted_at") or ""):
        if r.get("state") in ("APPROVED", "CHANGES_REQUESTED", "DISMISSED"):
            latest[(r.get("user") or {}).get("login", "")] = r
    ok = {u for u, r in latest.items()
          if r["state"] == "APPROVED" and r.get("commit_id") == head
          and u in reviewers and u != author}
    blocking = sorted(u for u, r in latest.items() if r["state"] == "CHANGES_REQUESTED")
    if blocking:
        return "failure", "changes requested by " + ", ".join(blocking)
    if len(ok) >= need:
        return "success", "%d approvals on this commit (%s)" % (len(ok), ", ".join(sorted(ok)))  # noqa: UP031
    return "failure", "security paths touched (%s%s): %d of %d approvals on this commit" % (  # noqa: UP031
        ", ".join(hit[:3]), " ..." if len(hit) > 3 else "", len(ok), need)


def api(method, path, token, body=None):
    req = urllib.request.Request("https://api.github.com" + path, method=method,
                                 data=None if body is None else json.dumps(body).encode(),
                                 headers={"Authorization": "Bearer " + token, "Accept": "application/vnd.github+json",
                                          "User-Agent": "security-approvals"})
    with urllib.request.urlopen(req, timeout=30) as r:
        raw = r.read()
        return json.loads(raw) if raw else {}


def pages(path, token):
    out, n = [], 1
    while True:
        chunk = api("GET", "%s%sper_page=100&page=%d" % (path, "&" if "?" in path else "?", n), token)  # noqa: UP031
        out += chunk
        if len(chunk) < 100:
            return out
        n += 1


def main():
    token, repo = os.environ["GH_TOKEN"], os.environ["GITHUB_REPOSITORY"]
    ev = json.load(open(os.environ["GITHUB_EVENT_PATH"]))  # noqa: SIM115
    pr = ev["pull_request"]
    num, head, author = pr["number"], pr["head"]["sha"], pr["user"]["login"]
    state, desc = "failure", "check could not run"
    try:
        files = []
        for f in pages("/repos/%s/pulls/%d/files" % (repo, num), token):  # noqa: UP031
            files += [f["filename"]] + ([f["previous_filename"]] if f.get("previous_filename") else [])
        patterns = read_lines(".github/security-paths")
        reviewers = set(read_lines(".github/security-reviewers"))
        reviews = pages("/repos/%s/pulls/%d/reviews" % (repo, num), token)  # noqa: UP031
        state, desc = evaluate(files, reviews, head, author, patterns, reviewers)
    except Exception as e:  # fail closed  # noqa: BLE001
        desc = "check could not run: " + type(e).__name__
    url = "{}/{}/actions/runs/{}".format(os.environ.get("GITHUB_SERVER_URL", "https://github.com"), repo, os.environ.get("GITHUB_RUN_ID", ""))
    api("POST", f"/repos/{repo}/statuses/{head}", token,
        {"state": state, "context": "security-approvals", "description": desc[:140], "target_url": url})
    print(state, desc)


if __name__ == "__main__":
    main()
