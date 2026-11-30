#!/usr/bin/env python3
"""auto-tag: tag the default branch by rule, only when the lab's candidate gate is green for that exact commit.

Rule: since the last stable tag, any breaking commit -> no tag, an issue asks for the owner; else any
feat -> minor; else any fix -> patch; else nothing. The manifest version and the CHANGELOG must already
name the computed version, otherwise no tag and an issue says what is missing.
The gate arrives as the commit status `lab-candidate-gate` (state success) on the commit.
Env: GH_TOKEN (read, issues), APP_ID + APP_KEY (optional: the App that creates the tag so release.yml starts; default GH_TOKEN), REPO, DRY_RUN=1,
MAJOR_VERSION (workflow_dispatch of a major release: the version to tag, e.g. 1.0.0)."""  # noqa: EXE001
import base64
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

STABLE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
GATE = "lab-candidate-gate"


def parse(commits):
    """commits: list of (subject, body) -> 'breaking' | 'minor' | 'patch' | None"""
    kinds = set()
    for subj, body in commits:
        m = re.match(r"^(\w+)(\([^)]*\))?(!)?:\s", subj)
        if (m and m.group(3)) or re.search(r"^BREAKING[ -]CHANGE:", body, re.MULTILINE):
            return "breaking"
        if m and m.group(1) == "feat":
            kinds.add("minor")
        elif m and m.group(1) == "fix":
            kinds.add("patch")
    return "minor" if "minor" in kinds else "patch" if "patch" in kinds else None


def bump(last, kind):
    a, b, c = last
    return {"minor": (a, b + 1, 0), "patch": (a, b, c + 1), "major": (a + 1, 0, 0)}[kind]


def last_stable(tags):
    v = [tuple(int(x) for x in m.groups()) for t in tags if (m := STABLE.match(t))]
    return max(v) if v else None


def manifest_version(read):
    """read(path) -> text or None. Cargo.toml [package]/[workspace.package], else pyproject.toml [project]."""
    for path, sections in (("Cargo.toml", ("package", "workspace.package")), ("pyproject.toml", ("project",))):
        txt = read(path)
        if not txt:
            continue
        sec = None
        for line in txt.splitlines():
            s = re.match(r"^\[([^\]]+)\]\s*$", line)
            if s:
                sec = s.group(1)
            elif sec in sections:
                m = re.match(r'^version\s*=\s*"([^"]+)"', line)
                if m:
                    return m.group(1)
    return None


def changelog_names(text, version):
    return bool(text) and re.search(rf"^#{{1,3}}\s*\[?v?{re.escape(version)}\]?(\s|$)", text, re.MULTILINE) is not None


def decide(commits, tags, manifest, changelog, gate_ok, tip_tagged, forced_major=None):
    """-> (action, detail): action in tag | wait | none | issue-major | issue-prep"""
    if tip_tagged:
        return "none", "tip already tagged"
    last = last_stable(tags)
    if last is None:
        return "none", "no stable tag yet: the first tag is made by hand"
    if forced_major:
        want = tuple(int(x) for x in forced_major.split("."))
        if want != bump(last, "major"):
            return "none", "major version %s is not the next major after v%d.%d.%d" % (forced_major, *last)  # noqa: UP031
        version = forced_major
    else:
        kind = parse(commits)
        if kind == "breaking":
            return "issue-major", "breaking change since v%d.%d.%d" % last  # noqa: UP031
        if kind is None:
            return "none", "no feat or fix commit since v%d.%d.%d" % last  # noqa: UP031
        version = "%d.%d.%d" % bump(last, kind)  # noqa: UP031
    if manifest != version or not changelog_names(changelog, version):
        return "issue-prep", "next version is {}; manifest says {}; changelog {}".format(
            version, manifest, "names it" if changelog_names(changelog, version) else "does not name it")
    if not gate_ok:
        return "wait", f"lab candidate gate not green for this commit yet (next version {version})"
    return "tag", version


# ---- plumbing -------------------------------------------------------------
def api(method, path, token, body=None):
    req = urllib.request.Request("https://api.github.com" + path, method=method,
                                 data=None if body is None else json.dumps(body).encode(),
                                 headers={"Authorization": "Bearer " + token, "Accept": "application/vnd.github+json", "User-Agent": "auto-tag"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else {})
    except urllib.error.HTTPError as e:
        return e.code, {"message": e.read().decode()[:200]}


def git(*a):
    return subprocess.run(["git", *a], capture_output=True, text=True, check=True).stdout


def b64u(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def app_token(app_id, pem, repo):
    now = int(time.time())
    msg = b64u(json.dumps({"alg": "RS256", "typ": "JWT"}).encode()) + "." + b64u(json.dumps({"iat": now - 30, "exp": now + 300, "iss": str(app_id)}).encode())
    with tempfile.NamedTemporaryFile("w", prefix=".k", delete=True) as kf:
        os.chmod(kf.name, 0o600); kf.write(pem); kf.flush()
        sig = subprocess.run(["openssl", "dgst", "-sha256", "-sign", kf.name], input=msg.encode(), capture_output=True, check=True).stdout
    jwt = msg + "." + b64u(sig)
    st, inst = api("GET", f"/repos/{repo}/installation", jwt)  # noqa: RUF059
    _st, tok = api("POST", "/app/installations/%d/access_tokens" % inst["id"], jwt, {"repositories": [repo.split("/")[1]]})  # noqa: UP031
    return tok["token"]


def issue_once(repo, token, title, body):
    st, found = api("GET", f"/repos/{repo}/issues?state=open&per_page=100&labels=release-rule", token)
    if st == 200 and any(i["title"] == title for i in found):
        return
    api("POST", f"/repos/{repo}/issues", token, {"title": title, "body": body + "\n\n🤖 AI agent (Claude Code) · pipeline setup", "labels": ["release-rule"]})


def main():
    repo, token = os.environ["REPO"], os.environ["GH_TOKEN"]
    dry = os.environ.get("DRY_RUN") == "1"
    tip = git("rev-parse", "HEAD").strip()
    git("fetch", "--tags", "--force", "-q")
    tags = git("tag", "--list", "v*").split()
    tip_tagged = any(STABLE.match(t) for t in git("tag", "--points-at", tip).split())
    last = last_stable(tags)
    rng = ("v%d.%d.%d..%s" % (*last, tip)) if last else tip  # noqa: UP031
    raw = git("log", "--no-merges", "--format=%x1e%s%x1f%b", rng).split("\x1e")[1:] if last else []
    commits = [tuple((c.split("\x1f") + [""])[:2]) for c in raw]
    def read(p):
        try: return git("show", f"{tip}:{p}")
        except subprocess.CalledProcessError: return None
    st, statuses = api("GET", f"/repos/{repo}/commits/{tip}/statuses?per_page=100", token)
    gate_ok = False
    for s in (statuses if st == 200 else []):  # newest first
        if s["context"] == GATE:
            gate_ok = s["state"] == "success"; break
    action, detail = decide(commits, tags, manifest_version(read), read("CHANGELOG.md"), gate_ok, tip_tagged, os.environ.get("MAJOR_VERSION") or None)
    print(action, detail)
    if action == "issue-major":
        issue_once(repo, token, "Major release needs the owner's click", f"{detail}. Run the workflow auto-tag with the major version when ready.")
    elif action == "issue-prep":
        issue_once(repo, token, "Release preparation needed: " + detail.split(";")[0], detail)
    elif action == "tag" and not dry:
        # a tag made with the workflow token would not start release.yml: use the App's token when its key is present
        tt = app_token(os.environ["APP_ID"], os.environ["APP_KEY"], repo) if os.environ.get("APP_KEY") else token
        v = "v" + detail
        st, obj = api("POST", f"/repos/{repo}/git/tags", tt, {"tag": v, "message": f"Release {detail}\n\nTagged by rule: candidate gate green for {tip[:12]}.", "object": tip, "type": "commit",
                                                                "tagger": {"name": "dsd-toolbox-release-bot", "email": "noreply@github.com", "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}})
        if st != 201:
            sys.exit("tag object refused: {} {}".format(st, obj.get("message")))
        st, ref = api("POST", f"/repos/{repo}/git/refs", tt, {"ref": "refs/tags/" + v, "sha": obj["sha"]})
        if st != 201:
            sys.exit("tag ref refused: {} {}".format(st, ref.get("message")))
        print("tagged", v)


if __name__ == "__main__":
    main()
