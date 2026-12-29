#!/bin/bash
set -euo pipefail

outdir=$1
name=$2
top=$(cd "$(dirname "$0")/.." && pwd)

fail() {
  echo "$1" >&2
  exit 1
}

case $name in
  dsh-tauri) conflicts=dsh-tauri-beta ;;
  dsh-tauri-beta) conflicts=dsh-tauri ;;
  *) fail "SRPM_PACKAGE_INVALID: '$name' (expected dsh-tauri or dsh-tauri-beta)" ;;
esac

command -v git >/dev/null 2>&1 || dnf -y install git-core
command -v rpmbuild >/dev/null 2>&1 || dnf -y install rpm-build

repo() {
  git -c safe.directory='*' -C "$top" "$@"
}

field() {
  value=$(sed -n "$2" "$top/$1" | head -n 1)
  [ -n "$value" ] || fail "SRPM_FIELD_MISSING: $3 not found in $1"
  printf '%s' "$value"
}

raw=$(field package.json 's/^  "version": "\([^"]*\)",$/\1/p' version)

release=
for tag in $(repo tag --points-at HEAD); do
  if [ "$tag" = "v$raw" ]; then
    n=1
  else
    n=${tag#"copr/$raw-"}
    case $n in "$tag" | '' | *[!0-9]*) continue ;; esac
  fi
  [ -n "$release" ] && [ "$release" -ge "$n" ] || release=$n
done
[ -n "$release" ] || fail "SRPM_NOT_RELEASE: HEAD has no v$raw or copr/$raw-<N> tag"

case $raw in
  *-*) [ "$name" = dsh-tauri-beta ] || fail "SRPM_PRERELEASE_SKIPPED: $raw is a prerelease, only dsh-tauri-beta builds it" ;;
esac

version=$(printf '%s' "$raw" | tr '-' '~')
appname=$(field apps/desktop/src-tauri/tauri.conf.json 's/^  "productName": "\([^"]*\)",$/\1/p' productName)
binname=$(awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^name = "[^"]+"$/{sub(/^name = "/,"");sub(/"$/,"");print;exit}' "$top/apps/desktop/src-tauri/Cargo.toml")
[ -n "$binname" ] || fail "SRPM_FIELD_MISSING: package name not found in apps/desktop/src-tauri/Cargo.toml"
summary=$(field apps/desktop/src-tauri/Cargo.toml 's/^description = "\([^"]*\)"$/\1/p' description)
description=$summary
scheme=$(field apps/desktop/src-tauri/tauri.conf.json '/"schemes": \[/,/\]/{s/^[[:space:]]*"\([a-z][a-z0-9+.-]*\)"[,]\{0,1\}$/\1/p;}' 'deep-link scheme')
node_version=$(field packages/builtin-plugin-remote/src/host/utils/assets.ts "s/^export const NODE_VERSION = '\(v[0-9.]*\)'$/\1/p" NODE_VERSION)
packager=$(repo log -1 --format='%an <%ae>')

work=$(mktemp -d "${TMPDIR:-/tmp}/dsh-copr.XXXXXX")
prefix="$name-$version"

modules="crates/tauri-plugin-notifications"
repo submodule update --init -- $modules
repo ls-files -z --cached --others --exclude-standard -- . \
  ':(exclude)archive' ':(exclude)source' ':(exclude)crates' ':(exclude).temp*' > "$work/files"
for module in $modules; do
  git -c safe.directory='*' -C "$top/$module" ls-files -z --cached -- . ':(exclude)source' \
    | while IFS= read -r -d '' file; do printf '%s\0' "$module/$file"; done >> "$work/files"
done
tar -C "$top" --null --no-recursion -T "$work/files" \
  --transform "flags=r;s|^|$prefix/|" -czf "$work/$prefix.tar.gz"

escape_sed() {
  printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'
}

sed -e "s|@NAME@|$(escape_sed "$name")|" \
    -e "s|@CONFLICTS@|$(escape_sed "$conflicts")|" \
    -e "s|@VERSION@|$(escape_sed "$version")|" \
    -e "s|@RELEASE@|$(escape_sed "$release")|" \
    -e "s|@APPNAME@|$(escape_sed "$appname")|" \
    -e "s|@BINNAME@|$(escape_sed "$binname")|" \
    -e "s|@SUMMARY@|$(escape_sed "$summary")|" \
    -e "s|@DESCRIPTION@|$(escape_sed "$description")|" \
    -e "s|@SCHEME@|$(escape_sed "$scheme")|" \
    -e "s|@NODE_VERSION@|$(escape_sed "$node_version")|" \
    -e "s|@PACKAGER@|$(escape_sed "$packager")|" \
    -e "s|@DATE@|$(escape_sed "$(LC_ALL=C date '+%a %b %d %Y')")|" \
    "$top/.copr/dsh-tauri.spec.in" > "$work/$name.spec"
! grep -n '@[A-Z_]*@' "$work/$name.spec" || fail "SRPM_TEMPLATE_UNFILLED: placeholders left in spec"

mkdir -p "$outdir"
rpmbuild -bs \
  --define "_sourcedir $work" \
  --define "_srcrpmdir $outdir" \
  "$work/$name.spec"
