#!/usr/bin/env bash
# Publishes a new DevSticky release from master:
#   1. asks for a commit message (if there are uncommitted changes), version and notes
#   2. runs the tests, then commits your changes
#   3. updates the version in Cargo.toml, Cargo.lock and the AppStream metainfo, and commits
#   4. tags vX.Y.Z and pushes master and the tag together
#   5. follows the GitHub Actions build until the release is published
#
# Nothing is changed before you confirm the plan.
#
#   ./scripts/release.sh                 do a release
#   ./scripts/release.sh --dry-run       ask and show the plan, change nothing
#   ./scripts/release.sh --skip-tests    don't run the tests locally (GitHub still does)
#   ./scripts/release.sh --no-watch      don't follow the build after pushing
#   ./scripts/release.sh --watch v0.5.0  only follow the build of a pushed tag
#
# Following the build needs no login for a public repository. With GITHUB_TOKEN set
# (or `gh` signed in) it refreshes more often and also works for a private one.
set -euo pipefail
cd "$(dirname "$0")/.."

BRANCH=master
METAINFO=data/io.github.technophilix.DevSticky.metainfo.xml
VERSION_FILES=(Cargo.toml Cargo.lock "$METAINFO")

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }
die() { printf '\033[31mError:\033[0m %s\n' "$*" >&2; exit 1; }
usage() { sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p;}' "$0"; }

ask() { # ask <variable> <prompt>
  local reply
  IFS= read -r -p "$2" reply || die "no input; nothing more was done"
  printf -v "$1" '%s' "$reply"
}
confirm() {
  local answer
  ask answer "$1 [y/N] "
  [[ $answer == [yY] || $answer == [yY][eE][sS] ]]
}

DRY_RUN=0 SKIP_TESTS=0 WATCH=1 WATCH_ONLY=
while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) DRY_RUN=1 ;;
    --skip-tests) SKIP_TESTS=1 ;;
    --no-watch) WATCH=0 ;;
    --watch) [ $# -ge 2 ] || die "--watch needs a tag, e.g. --watch v0.5.0"; WATCH_ONLY=$2; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done

# owner/name, from git@github.com:owner/name.git or https://github.com/owner/name.git
REPO=$(git remote get-url origin | sed -nE 's#^.*github\.com[:/]+([^/]+/[^/]+)$#\1#p')
REPO=${REPO%.git}
[ -n "$REPO" ] || die "the 'origin' remote is not a GitHub repository"

# ---------------------------------------------------------------- GitHub Actions

TOKEN=${GITHUB_TOKEN:-}
if [ -z "$TOKEN" ] && command -v gh >/dev/null 2>&1; then
  TOKEN=$(gh auth token 2>/dev/null || true)
fi

api() { # api <path below the repository>
  local url="https://api.github.com/repos/$REPO/$1"
  if [ -n "$TOKEN" ]; then
    # The token goes through stdin, so it never shows up in the process list.
    printf 'header = "Authorization: Bearer %s"\n' "$TOKEN" | curl -fsS -m 20 -K - "$url"
  else
    curl -fsS -m 20 "$url"
  fi
}

watch_build() { # watch_build <tag>
  local tag=$1 run='' id='' url='' jobs='' lines='' shown='' conclusion='' failures=0 pause=10
  # Without a token GitHub allows 60 requests an hour.
  [ -n "$TOKEN" ] || pause=75
  command -v jq >/dev/null 2>&1 || die "following the build needs jq. See https://github.com/$REPO/actions"

  say "Waiting for GitHub to start the build of $tag"
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    run=$(api "actions/runs?event=push&branch=$tag&per_page=1" || true)
    id=$(jq -r '.workflow_runs[0].id // empty' <<<"$run" 2>/dev/null || true)
    [ -z "$id" ] || break
    sleep 8
  done
  [ -n "$id" ] || die "no build found for $tag. See https://github.com/$REPO/actions"
  url=$(jq -r '.workflow_runs[0].html_url' <<<"$run")
  echo "    $url"
  echo "    Ctrl+C stops watching; the build goes on. Resume with: $0 --watch $tag"

  while :; do
    if jobs=$(api "actions/runs/$id/jobs?per_page=100"); then
      failures=0
      # One line per job; print only what changed since the last look.
      lines=$(jq -r '.jobs[] | "\(.name): \(.conclusion // .status)"' <<<"$jobs")
      while IFS= read -r line; do
        if [ -n "$line" ] && ! grep -qxF -- "$line" <<<"$shown"; then
          printf '    %s  %s\n' "$(date +%H:%M:%S)" "$line"
        fi
      done <<<"$lines"
      shown=$lines
      # The run itself is asked only once every job is done, to save requests.
      if jq -e '(.jobs | length) > 0 and all(.jobs[]; .status == "completed")' <<<"$jobs" >/dev/null; then
        conclusion=$(api "actions/runs/$id" | jq -r 'select(.status == "completed") | .conclusion' || true)
        [ -z "$conclusion" ] || break
      fi
    else
      failures=$((failures + 1))
      [ "$failures" -lt 5 ] || die "can't reach GitHub. The build may still be running: $url"
    fi
    sleep "$pause"
  done

  if [ "$conclusion" = success ]; then
    say "Released: https://github.com/$REPO/releases/tag/$tag"
    return 0
  fi
  jq -r '.jobs[] | select(.conclusion == "failure") | .name as $job | .html_url as $url
         | .steps[]? | select(.conclusion == "failure") | "    \($job): step \"\(.name)\" failed\n    \($url)"' <<<"$jobs"
  die "the build of $tag ended with: $conclusion. Details: $url"
}

if [ -n "$WATCH_ONLY" ]; then
  watch_build "$WATCH_ONLY"
  exit 0
fi

# ------------------------------------------------------------------------ Checks

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  . "$HOME/.cargo/env"
fi
command -v cargo >/dev/null 2>&1 || die "cargo not found. Install Rust from https://rustup.rs"
if [ "$WATCH" = 1 ]; then
  command -v jq >/dev/null 2>&1 || die "jq not found. Install it, or use --no-watch"
  command -v curl >/dev/null 2>&1 || die "curl not found. Install it, or use --no-watch"
fi

[ "$(git branch --show-current)" = "$BRANCH" ] || die "releases are made from $BRANCH; switch to it first"
say "Checking $REPO"
git fetch --quiet --tags origin "$BRANCH" || die "couldn't fetch from origin"
git merge-base --is-ancestor FETCH_HEAD HEAD || die "origin/$BRANCH has commits you don't have; run: git pull"

CURRENT=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
[[ $CURRENT =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "unexpected version in Cargo.toml: '$CURRENT'"
MAJOR=${BASH_REMATCH[1]} MINOR=${BASH_REMATCH[2]} PATCH=${BASH_REMATCH[3]}

# --------------------------------------------------------------------- Questions

CHANGES=$(git status --porcelain --untracked-files=all)
MESSAGE=
if [ -n "$CHANGES" ]; then
  say "Uncommitted changes (all of them will be committed)"
  git status --short --untracked-files=all
  if grep -qiE '(\.env|\.pem|\.key|\.p12|credentials[^/]*|secrets?\.(json|ya?ml|toml|txt))"?$' <<<"$CHANGES"; then
    printf '\033[33mWarning:\033[0m some of these files look like they hold secrets.\n'
    confirm "Commit them anyway?" || die "stopped; nothing was changed"
  fi
  while [[ -z ${MESSAGE//[[:space:]]/} ]]; do ask MESSAGE "Commit message: "; done
else
  say "No uncommitted changes; releasing what is already committed"
fi

say "Current version: $CURRENT"
echo "    1) patch  $MAJOR.$MINOR.$((PATCH + 1))   (bug fixes)"
echo "    2) minor  $MAJOR.$((MINOR + 1)).0   (new features)"
echo "    3) major  $((MAJOR + 1)).0.0"
echo "    or type a version such as $MAJOR.$MINOR.$((PATCH + 2))"
ask CHOICE "New version [1]: "
case ${CHOICE:-1} in
  1|patch) VERSION=$MAJOR.$MINOR.$((PATCH + 1)) ;;
  2|minor) VERSION=$MAJOR.$((MINOR + 1)).0 ;;
  3|major) VERSION=$((MAJOR + 1)).0.0 ;;
  *) VERSION=${CHOICE#v} ;;
esac
NUM='(0|[1-9][0-9]*)'
[[ $VERSION =~ ^$NUM\.$NUM\.$NUM$ ]] || die "'$VERSION' is not a version like 1.2.3"
A=${BASH_REMATCH[1]} B=${BASH_REMATCH[2]} C=${BASH_REMATCH[3]}
if ! ((A > MAJOR || (A == MAJOR && (B > MINOR || (B == MINOR && C > PATCH))))); then
  die "$VERSION is not newer than $CURRENT"
fi
TAG=v$VERSION
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then die "tag $TAG already exists"; fi

say "What's new in $VERSION? One item per line, empty line to finish (optional)"
NOTES=
while :; do
  ask ITEM "  - "
  [[ -n ${ITEM//[[:space:]]/} ]] || break
  NOTES+=$ITEM$'\n'
done

say "Plan"
[ "$SKIP_TESTS" = 1 ] || echo "    run the tests"
[ -z "$CHANGES" ] || echo "    commit all changes: $MESSAGE"
echo "    change the version $CURRENT -> $VERSION in ${VERSION_FILES[*]}, and commit"
echo "    tag $TAG"
echo "    push $BRANCH and $TAG to $REPO, which publishes the release"
UNPUSHED=$(git log --format='      %h %s' FETCH_HEAD..HEAD)
[ -z "$UNPUSHED" ] || printf '    these commits are not pushed yet and go along:\n%s\n' "$UNPUSHED"
if [ "$DRY_RUN" = 1 ]; then
  say "Dry run: nothing was changed"
  exit 0
fi
confirm "Go ahead?" || die "stopped; nothing was changed"

# ----------------------------------------------------------------------- Release

if [ "$SKIP_TESTS" = 0 ]; then
  say "Running the tests"
  cargo test --locked || die "the tests failed; nothing was committed"
fi

if [ -n "$CHANGES" ]; then
  say "Committing your changes"
  git add -A
  git commit -m "$MESSAGE"
fi

replace_file() { # replace_file <file>: new content on stdin, keeps the file's permissions
  local tmp
  tmp=$(mktemp)
  cat >"$tmp"
  [ -s "$tmp" ] || die "updating $1 failed"
  cat "$tmp" >"$1"
  rm -f "$tmp"
}
xml_escape() { sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'; }

release_entry() {
  if [ -z "$NOTES" ]; then
    printf '    <release version="%s" date="%s"/>\n' "$VERSION" "$(date +%F)"
    return
  fi
  printf '    <release version="%s" date="%s">\n      <description>\n        <ul>\n' "$VERSION" "$(date +%F)"
  printf '%s' "$NOTES" | xml_escape | sed -e 's#^#          <li>#' -e 's#$#</li>#'
  printf '        </ul>\n      </description>\n    </release>\n'
}

say "Changing the version to $VERSION"
# The version files are committed at this point, so a failure can restore them.
trap 'git restore --staged --worktree -- "${VERSION_FILES[@]}"; echo "The version change was undone." >&2' EXIT
awk -v v="$VERSION" '!done && /^version = "/ { $0 = "version = \"" v "\""; done = 1 } { print }' \
  Cargo.toml | replace_file Cargo.toml
awk -v v="$VERSION" '
  mine && /^version = "/ { $0 = "version = \"" v "\"" }
  { mine = ($0 == "name = \"devsticky\""); print }' Cargo.lock | replace_file Cargo.lock
ENTRY=$(mktemp)
release_entry >"$ENTRY"
sed "/<releases>/r $ENTRY" "$METAINFO" | replace_file "$METAINFO"
rm -f "$ENTRY"
for f in "${VERSION_FILES[@]}"; do
  grep -qF "\"$VERSION\"" "$f" || die "the version in $f was not updated"
done
cargo tree --locked --quiet >/dev/null || die "Cargo.lock doesn't match Cargo.toml"

git add -- "${VERSION_FILES[@]}"
if [ -n "$NOTES" ]; then
  git commit -m "Bump version to $VERSION" -m "$(printf '%s' "$NOTES" | sed 's/^/- /')"
else
  git commit -m "Bump version to $VERSION"
fi
trap - EXIT

say "Tagging $TAG and pushing"
git tag -a "$TAG" -m "DevSticky $VERSION"
if ! git push --atomic origin "$BRANCH" "refs/tags/$TAG"; then
  die "the push failed. The commits and the tag are ready on this computer; to finish:
  git push --atomic origin $BRANCH refs/tags/$TAG && $0 --watch $TAG"
fi

if [ "$WATCH" = 1 ]; then
  watch_build "$TAG"
else
  say "Pushed. Follow the build at https://github.com/$REPO/actions"
fi
