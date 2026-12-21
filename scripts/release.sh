#!/usr/bin/env bash
# Bumps the version, puts it on main, and watches the Release workflow that the push starts.
# Called by `pnpm release [patch|minor|major]` (patch when omitted).
#
# Steps:
#   1. Check that the working tree is clean and HEAD == origin/main
#   2. Compute the next version from tauri.conf.json and the bump kind
#   3. Write the version into tauri.conf.json / package.json, commit and push
#   4. Find the run started by that push and watch it
#
# The push starts the release, not this script (the workflow's on: push). If this script
# fails, the build still runs, and pushing the same version again does nothing because the
# workflow sees it as already released.
#
# Needs the gh CLI (authenticated).
set -euo pipefail

cd "$(dirname "$0")/.."

BUMP="${1:-patch}"
case "${BUMP}" in
  patch | minor | major) ;;
  *)
    echo "Usage: pnpm release [patch|minor|major]  (default: patch)" >&2
    exit 1
    ;;
esac

# Check gh and its auth before changing anything. The push alone starts the release, so the
# build runs without gh, but then this script cannot watch it. Stopping early is better than
# ending without knowing whether the build started.
if ! command -v gh >/dev/null 2>&1; then
  echo "Error: gh CLI not found. Install it and run 'gh auth login'." >&2
  exit 1
fi
if ! gh auth status >/dev/null 2>&1; then
  echo "Error: gh is not authenticated. Run 'gh auth login'." >&2
  exit 1
fi

# Bump only from a clean main, so uncommitted local changes do not slip in and the version
# is not bumped on a state that differs from origin/main (the build runs on origin/main).
if [ "$(git branch --show-current)" != "main" ]; then
  echo "Error: not on the 'main' branch. Switch to main first." >&2
  exit 1
fi
if [ -n "$(git status --porcelain)" ]; then
  echo "Error: working tree is not clean. Commit or stash your changes first." >&2
  exit 1
fi
# An explicit refspec makes sure origin/main is updated. `git fetch origin main` also updates
# the remote-tracking ref (opportunistic update, git 1.8.4+), but the explicit form does not
# depend on the remote's fetch config. The leading + forces the update like the default clone
# refspec, so the fetch still succeeds after a force push; the comparison below catches it.
git fetch origin +main:refs/remotes/origin/main
if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
  echo "Error: local HEAD does not match origin/main. Push (or pull) first." >&2
  exit 1
fi

# Read the current version and compute the next one from the bump kind. Only a strict X.Y.Z
# is accepted (Number.isNaN(undefined) is false, so rejecting values like "1.2" or "1.2.3.4"
# needs a regex over the whole string).
CURRENT=$(node -p "require('./src-tauri/tauri.conf.json').version")
VERSION=$(node -e '
  const cur = process.argv[1];
  const bump = process.argv[2];
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(cur)) {
    console.error("Error: current version is not X.Y.Z: " + cur);
    process.exit(1);
  }
  const [maj, min, pat] = cur.split(".").map(Number);
  const next = bump === "major" ? [maj + 1, 0, 0]
    : bump === "minor" ? [maj, min + 1, 0]
    : [maj, min, pat + 1];
  process.stdout.write(next.join("."));
' "${CURRENT}" "${BUMP}")

echo "Bumping version: ${CURRENT} -> ${VERSION} (${BUMP})"

# Update the version in tauri.conf.json / package.json. Both files are read and replaced
# before either is written, so a failure does not leave only one of them updated. The JSON
# is parsed to find the top-level version value, and only that value is replaced (the file
# is not reformatted, and a version key elsewhere is not hit).
node -e '
  const fs = require("fs");
  const version = process.argv[1];
  const files = ["src-tauri/tauri.conf.json", "package.json"];
  const edits = files.map((file) => {
    const text = fs.readFileSync(file, "utf8");
    const old = JSON.parse(text).version;
    if (typeof old !== "string") {
      throw new Error("no top-level string version in " + file);
    }
    const esc = old.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const needle = new RegExp("(\"version\"\\s*:\\s*\")" + esc + "(\")");
    const out = text.replace(needle, "$1" + version + "$2");
    if (out === text) throw new Error("version not replaced in " + file);
    return { file, out };
  });
  for (const e of edits) fs.writeFileSync(e.file, e.out);
' "${VERSION}"

git add src-tauri/tauri.conf.json package.json
git commit -m "chore: release v${VERSION}"
if ! git push origin HEAD:main; then
  echo "Error: push failed. The local release commit remains." >&2
  echo "  Undo it:  git reset --hard origin/main" >&2
  echo "  Or retry: git push origin HEAD:main" >&2
  exit 1
fi

echo "Waiting for the release build of v${VERSION} ..."

# A run started by a push shows up in the API with a delay, so poll for it. Look for the run
# whose head is the bump commit just pushed, filtered on the server with --commit, not for the
# latest run: another push in the meantime does not make us watch someone else's run, and
# unlike taking the last N runs and picking locally, it is not missed when pushes queue up.
# Only this one run has this SHA.
RELEASE_SHA=$(git rev-parse HEAD)

# Without `|| true`, a transient GitHub API error makes set -e kill the whole retry loop
# (X=$(failing-cmd) exits at once under set -e). This loop waits for a run that has not
# appeared yet, so a failure counts as an empty result.
# 60 x 2 seconds = 2 minutes at most. The run list API can lag; a shorter wait gives up too early.
RUN_ID=""
for _ in $(seq 1 60); do
  sleep 2
  RUN_ID=$(gh run list --workflow=release.yml --branch main --commit "${RELEASE_SHA}" \
    --limit 1 --json databaseId --jq '.[0].databaseId // ""' 2>/dev/null || true)
  if [ -n "${RUN_ID}" ]; then
    break
  fi
done
if [ -z "${RUN_ID}" ]; then
  # The run is most likely still going; we only failed to find it to watch.
  echo "Error: could not find the workflow run within 2 minutes." >&2
  echo "  The build may still be running. Check it with:" >&2
  echo "    gh run list --workflow=release.yml" >&2
  exit 1
fi
echo "Watching run ${RUN_ID} ..."
gh run watch "${RUN_ID}" --exit-status

echo "Done: https://github.com/cyberneura/dagscape/releases/tag/v${VERSION}"
